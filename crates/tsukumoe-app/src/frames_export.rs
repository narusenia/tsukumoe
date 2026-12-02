// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Writing a motion out as a PNG sequence, and as a video when `ffmpeg` is on
//! the path (M5-09a). Each frame is rendered by the headless renderer, the way
//! `tsukumoe render` does; the camera is the box that holds every frame, so the
//! picture does not jump.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use tsukumoe_core::eval::Frame;
use tsukumoe_core::model::Model;
use tsukumoe_core::playback::{Curve, CurveTarget, Motion};
use tsukumoe_format::Project;
use tsukumoe_gpu::{Headless, Texture};

/// The longer side of the pictures, in pixels.
pub const LONG_SIDE: u32 = 1024;

/// Configurable options for rendering a motion's frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportConfig {
    /// Target length of the longer image side in pixels (clamped to `64..=8192`).
    pub long_side: u32,
    /// Optional solid RGBA8 background color composited behind the model (`None` = transparent).
    pub background: Option<[u8; 4]>,
}

impl Default for ExportConfig {
    fn default() -> Self {
        Self {
            long_side: LONG_SIDE,
            background: None,
        }
    }
}

/// How many frames a motion has at its own rate: one per tick, and the last
/// tick too when the motion does not loop.
pub fn frame_count(motion: &Motion) -> usize {
    let ticks = (motion.duration * motion.fps).floor() as usize;
    if motion.looped {
        ticks.max(1)
    } else {
        ticks + 1
    }
}

/// The file name of frame `index` (from 0): `Idle_0001.png`.
pub fn frame_name(motion: &str, index: usize) -> String {
    format!("{}_{:04}.png", safe(motion), index + 1)
}

fn safe(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The size that keeps the aspect of `view` with `long_side` on its longer side.
fn size_of(view: [f32; 4], long_side: u32) -> (u32, u32) {
    let (w, h) = (view[2] - view[0], view[3] - view[1]);
    let scale = long_side.clamp(64, 8192) as f32 / w.max(h);
    (
        ((w * scale).round() as u32).max(1),
        ((h * scale).round() as u32).max(1),
    )
}

/// Composites premultiplied/straight RGBA foreground pixels over an opaque/translucent background.
pub fn composite_background(rgba: &mut [u8], bg: [u8; 4]) {
    let bg_r = f32::from(bg[0]);
    let bg_g = f32::from(bg[1]);
    let bg_b = f32::from(bg[2]);
    let bg_a = f32::from(bg[3]) / 255.0;
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = f32::from(px[3]) / 255.0;
        let out_a = a + bg_a * (1.0 - a);
        if out_a <= 0.0 {
            px.copy_from_slice(&[0, 0, 0, 0]);
        } else {
            let blend = |fg: u8, b: f32| {
                ((f32::from(fg) * a + b * bg_a * (1.0 - a)) / out_a)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            px[0] = blend(px[0], bg_r);
            px[1] = blend(px[1], bg_g);
            px[2] = blend(px[2], bg_b);
            px[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
}

enum CompiledTarget {
    Parameter(usize),
    PartOpacity(usize),
}

/// Owned, `Send`-safe snapshot of everything needed to render a motion off the UI thread.
pub struct Prepared {
    compiled: tsukumoe_core::compiled::CompiledModel<'static>,
    curves: Vec<(CompiledTarget, Curve)>,
    motion: Motion,
    texture_files: Vec<(String, Vec<u8>)>,
}

/// Compiles `model` and gathers the motion curves and PNG bytes so rendering can
/// run on a background thread without borrowing `Model` or `Project`.
pub fn prepare(model: &Model, project: &Project, motion: &Motion) -> Result<Prepared, String> {
    let compiled = model.compile().map_err(|e| e.to_string())?;
    let part_names = model.part_order_names();
    let curves = motion
        .curves
        .iter()
        .filter_map(|c| match c.target {
            CurveTarget::Parameter(id) => {
                let index = compiled.parameter_index(model.parameters().name(id)?)?;
                Some((CompiledTarget::Parameter(index), c.clone()))
            }
            CurveTarget::PartOpacity(id) => {
                let name = model.parts().name(id)?;
                let index = part_names.iter().position(|n| n == name)?;
                Some((CompiledTarget::PartOpacity(index), c.clone()))
            }
        })
        .collect();
    let texture_files = project
        .files
        .iter()
        .filter(|(path, _)| path.starts_with("textures/") && path.ends_with(".png"))
        .map(|(path, bytes)| (path.clone(), bytes.clone()))
        .collect();
    Ok(Prepared {
        compiled,
        curves,
        motion: motion.clone(),
        texture_files,
    })
}

impl Prepared {
    /// Renders every frame of the prepared motion with default settings.
    pub fn render_cancellable(
        &self,
        cancel: Option<&AtomicBool>,
        done: Option<&AtomicUsize>,
        on_frame: impl FnMut(usize, Vec<u8>) -> Result<(), String>,
    ) -> Result<usize, String> {
        self.render_with_config(ExportConfig::default(), cancel, done, on_frame)
    }

    /// Renders every frame of the prepared motion using `config`, checking `cancel`
    /// and updating `done`.
    pub fn render_with_config(
        &self,
        config: ExportConfig,
        cancel: Option<&AtomicBool>,
        done: Option<&AtomicUsize>,
        mut on_frame: impl FnMut(usize, Vec<u8>) -> Result<(), String>,
    ) -> Result<usize, String> {
        let compiled = &self.compiled;
        let curves = &self.curves;
        let motion = &self.motion;
        let count = frame_count(motion);
        let dt = 1.0 / motion.fps;
        // The same run twice: the first finds the box, the second draws.
        let run = |each: &mut dyn FnMut(usize, &mut Frame)| {
            let mut frame = Frame::new(compiled);
            for k in 0..count {
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    return;
                }
                let t = k as f32 * dt;
                for (target, curve) in curves {
                    let v = curve.value_at(t);
                    match *target {
                        CompiledTarget::Parameter(index) => frame.set_parameter(index, v),
                        CompiledTarget::PartOpacity(index) => {
                            frame.set_part_opacity(index, v.clamp(0.0, 1.0));
                        }
                    }
                }
                frame.advance(compiled, dt);
                each(k, &mut frame);
            }
        };
        let mut view = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        run(&mut |_, frame| {
            for p in frame.draw_list(compiled).positions().as_chunks::<2>().0 {
                view = [
                    view[0].min(p[0]),
                    view[1].min(p[1]),
                    view[2].max(p[0]),
                    view[3].max(p[1]),
                ];
            }
        });
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err("cancelled".into());
        }
        if !(view[2] > view[0] && view[3] > view[1]) {
            return Err("the model has nothing to draw".into());
        }
        let (width, height) = size_of(view, config.long_side);
        let textures = self
            .texture_files
            .iter()
            .map(|(path, bytes)| Texture::from_png(bytes).map_err(|e| format!("{path}: {e}")))
            .collect::<Result<Vec<_>, _>>()?;
        let mut gpu = Headless::new().map_err(|e| e.to_string())?;
        gpu.set_textures(&textures).map_err(|e| e.to_string())?;
        let mut failure = None;
        let mut written = 0usize;
        run(&mut |k, frame| {
            if failure.is_some() {
                return;
            }
            let list = frame.draw_list(compiled);
            failure = gpu
                .render(&list, view, width, height)
                .map_err(|e| e.to_string())
                .and_then(|mut image| {
                    if let Some(bg) = config.background {
                        composite_background(&mut image.rgba, bg);
                    }
                    on_frame(k, image.to_png())
                })
                .err();
            if failure.is_none() {
                written += 1;
                if let Some(d) = done {
                    d.store(written, Ordering::Relaxed);
                }
            }
        });
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err("cancelled".into());
        }
        failure.map_or(Ok(written), Err)
    }
}

/// Renders every frame of `motion` and passes each PNG to `on_frame`.
pub fn render(
    model: &Model,
    project: &Project,
    motion: &Motion,
    on_frame: impl FnMut(usize, Vec<u8>) -> Result<(), String>,
) -> Result<usize, String> {
    prepare(model, project, motion)?.render_cancellable(None, None, on_frame)
}

/// Whether `ffmpeg` runs.
pub fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The arguments that turn `<dir>/<motion>_%04d.png` into `<motion>.mp4`.
fn ffmpeg_args(dir: &Path, motion: &str, fps: f32) -> Vec<String> {
    let name = safe(motion);
    let pattern = dir.join(format!("{name}_%04d.png"));
    vec![
        "-y".into(),
        "-framerate".into(),
        fps.to_string(),
        "-i".into(),
        pattern.display().to_string(),
        // H.264 wants even sides.
        "-vf".into(),
        "pad=ceil(iw/2)*2:ceil(ih/2)*2".into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        dir.join(format!("{name}.mp4")).display().to_string(),
    ]
}

/// Encodes the written frames into `<dir>/<motion>.mp4`.
pub fn encode(dir: &Path, motion: &str, fps: f32) -> Result<PathBuf, String> {
    let output = Command::new("ffmpeg")
        .args(ffmpeg_args(dir, motion, fps))
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("ffmpeg: {e}"))?;
    if !output.status.success() {
        let log = String::from_utf8_lossy(&output.stderr);
        let last = log.lines().last().unwrap_or("ffmpeg failed");
        return Err(format!("ffmpeg: {last}"));
    }
    Ok(dir.join(format!("{}.mp4", safe(motion))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn motion(duration: f32, fps: f32, looped: bool) -> Motion {
        Motion {
            duration,
            fps,
            looped,
            fade_in: 0.0,
            fade_out: 0.0,
            curves: Vec::new(),
        }
    }

    #[test]
    fn a_motion_that_does_not_loop_has_its_last_tick_too() {
        assert_eq!(frame_count(&motion(2.0, 30.0, false)), 61);
        assert_eq!(frame_count(&motion(2.0, 30.0, true)), 60);
        assert_eq!(frame_count(&motion(0.0, 30.0, true)), 1);
        assert_eq!(frame_count(&motion(0.0, 30.0, false)), 1);
    }

    #[test]
    fn frames_are_numbered_from_one_and_names_are_safe() {
        assert_eq!(frame_name("Idle", 0), "Idle_0001.png");
        assert_eq!(frame_name("a/b c", 11), "a_b_c_0012.png");
    }

    #[test]
    fn the_long_side_is_fixed_and_the_aspect_kept() {
        assert_eq!(
            size_of([0.0, 0.0, 2.0, 1.0], LONG_SIDE),
            (LONG_SIDE, LONG_SIDE / 2)
        );
        assert_eq!(
            size_of([0.0, 0.0, 1.0, 4.0], LONG_SIDE),
            (LONG_SIDE / 4, LONG_SIDE)
        );
        assert_eq!(size_of([0.0, 0.0, 2.0, 1.0], 512), (512, 256));
        let mut px = [255, 0, 0, 128];
        composite_background(&mut px, [0, 0, 255, 255]);
        assert_eq!(px[3], 255);
        assert!(px[0] > 100 && px[2] > 100);
    }

    #[test]
    fn ffmpeg_reads_the_numbered_frames_and_writes_beside_them() {
        let args = ffmpeg_args(Path::new("/out"), "Idle", 30.0);
        assert!(args.contains(&"/out/Idle_%04d.png".to_owned()));
        assert_eq!(args.last().unwrap(), "/out/Idle.mp4");
        assert!(args.windows(2).any(|w| w == ["-framerate", "30"]));
    }

    #[test]
    fn every_frame_of_a_motion_is_rendered_as_a_png() {
        use tsukumoe_cli::generate::{Table, project};
        use tsukumoe_core::command::{Command, MotionTarget};

        let table = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../assets/reference-model/parts.json"
        );
        let table: Table = serde_json::from_slice(&std::fs::read(table).unwrap()).unwrap();
        let (project, mut model) = project(&table).unwrap();
        let param = model.parameters().iter().next().unwrap().1.to_owned();
        for c in [
            Command::AddMotion {
                name: "Wave".into(),
                duration: 0.2,
                fps: 10.0,
                looped: false,
            },
            Command::AddMotionCurve {
                motion: "Wave".into(),
                target: MotionTarget::Parameter { name: param },
            },
        ] {
            model.apply(c).unwrap();
        }
        let wave = model
            .motions()
            .get(model.motions().find("Wave").unwrap())
            .unwrap()
            .clone();
        let mut frames = Vec::new();
        let count = render(&model, &project, &wave, |k, png| {
            frames.push((k, png));
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 3);
        assert_eq!(
            frames.iter().map(|f| f.0).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        assert!(frames.iter().all(|f| f.1.starts_with(b"\x89PNG")));
        // With ffmpeg at hand the frames become a video.
        if ffmpeg_available() {
            let dir = std::env::temp_dir().join(format!("tsukumoe-frames-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            for (k, png) in &frames {
                std::fs::write(dir.join(frame_name("Wave", *k)), png).unwrap();
            }
            let video = encode(&dir, "Wave", wave.fps).unwrap();
            assert!(std::fs::metadata(&video).unwrap().len() > 0);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
