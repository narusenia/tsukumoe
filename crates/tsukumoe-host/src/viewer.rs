// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use std::fs;
use std::path::Path;

use tsukumoe_core::tmod::{AlignedBuf, PlaybackData, Tmod};
use tsukumoe_format::{Project, read_model};
use tsukumoe_gpu::{Renderer, Texture};
use tsukumoe_runtime::{BlinkConfig, BreathConfig, Priority, Runtime, StandardRole};

/// Used when the model draws nothing at its default pose.
const FALLBACK_VIEW: [f32; 4] = [-1.0, -1.0, 1.0, 1.0];
/// Space around the model, as a fraction of its size.
const MARGIN: f32 = 0.05;
const MIN_ZOOM: f32 = 0.25;
const MAX_ZOOM: f32 = 8.0;

#[derive(Debug, Clone, PartialEq)]
pub struct ParamInfo {
    pub name: String,
    pub min: f32,
    pub max: f32,
    pub default: f32,
}

/// Loaded model source: either a `.tproj` directory/zip or a compiled `.tmod` file.
pub enum LoadedSource {
    Project(Project),
    Tmod(Vec<u8>),
}

/// Opens a project (directory or `.tproj` zip) OR a compiled `.tmod` binary.
pub fn open_source(path: &Path) -> Result<LoadedSource, String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    if path.is_dir() {
        return Project::read_dir(path)
            .map(LoadedSource::Project)
            .map_err(|e| err(&e));
    }
    let bytes = fs::read(path).map_err(|e| err(&e))?;
    let is_tmod = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("tmod"))
        || bytes.starts_with(b"TMOD");
    if is_tmod {
        Ok(LoadedSource::Tmod(bytes))
    } else {
        Project::read_zip(&bytes)
            .map(LoadedSource::Project)
            .map_err(|e| err(&e))
    }
}

/// Opens a project from a directory or, if it is not one, a zip archive.
pub fn open_project(path: &Path) -> Result<Project, String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    if path.is_dir() {
        Project::read_dir(path).map_err(|e| err(&e))
    } else {
        let bytes = fs::read(path).map_err(|e| err(&e))?;
        Project::read_zip(&bytes).map_err(|e| err(&e))
    }
}

/// The bounding box `[x0, y0, x1, y1]` of `x, y` pairs, or `None` when empty.
pub fn bounds(positions: &[f32]) -> Option<[f32; 4]> {
    let points = positions.as_chunks::<2>().0;
    let (first, rest) = points.split_first()?;
    let init = [first[0], first[1], first[0], first[1]];
    Some(rest.iter().fold(init, |b, p| {
        [
            b[0].min(p[0]),
            b[1].min(p[1]),
            b[2].max(p[0]),
            b[3].max(p[1]),
        ]
    }))
}

/// Grows `bounds` by a margin and widens one side so the view has the aspect
/// ratio of a `width` x `height` target, keeping the center.
pub fn fit_view(bounds: [f32; 4], width: u32, height: u32) -> [f32; 4] {
    let aspect = width.max(1) as f32 / height.max(1) as f32;
    let cx = (bounds[0] + bounds[2]) / 2.0;
    let cy = (bounds[1] + bounds[3]) / 2.0;
    // A degenerate box (one point, or a line) still gets a visible size.
    let w = ((bounds[2] - bounds[0]) * (1.0 + 2.0 * MARGIN)).max(1e-3);
    let h = ((bounds[3] - bounds[1]) * (1.0 + 2.0 * MARGIN)).max(1e-3);
    let (w, h) = if w / h < aspect {
        (h * aspect, h)
    } else {
        (w, w / aspect)
    };
    [cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0]
}

/// The model and its playback runtime, without any GPU state.
pub struct Scene {
    runtime: Runtime<'static>,
    params: Vec<ParamInfo>,
    values: Vec<f32>,
    motion_names: Vec<String>,
    expression_names: Vec<String>,
    bounds: [f32; 4],
    pub zoom: f32,
    pub pan: [f32; 2],
    auto_blink: bool,
    auto_breath: bool,
}

impl Scene {
    fn from_runtime(runtime: Runtime<'static>) -> Self {
        let model = runtime.model();
        let params: Vec<ParamInfo> = model
            .parameters
            .iter()
            .enumerate()
            .map(|(i, p)| ParamInfo {
                name: model.parameter_name(i).to_owned(),
                min: p.min,
                max: p.max,
                default: p.default,
            })
            .collect();
        let values = params.iter().map(|p| p.default).collect();
        let pb = runtime.playback();
        let motion_names = (0..pb.motions.len())
            .map(|i| pb.motion_name(i).to_owned())
            .collect();
        let expression_names = (0..pb.expressions.len())
            .map(|i| pb.expression_name(i).to_owned())
            .collect();
        let bounds = bounds(runtime.draw_list().positions()).unwrap_or(FALLBACK_VIEW);
        Self {
            runtime,
            params,
            values,
            motion_names,
            expression_names,
            bounds,
            zoom: 1.0,
            pan: [0.0, 0.0],
            auto_blink: false,
            auto_breath: false,
        }
    }

    pub fn new(project: &Project) -> Result<Self, String> {
        let model = read_model(project).map_err(|e| e.to_string())?;
        let compiled = model.compile().map_err(|e| format!("{e:?}"))?;
        let playback = PlaybackData::from_model(&model).map_err(|e| e.to_string())?;
        let runtime = Runtime::new(compiled, playback).map_err(|e| e.to_string())?;
        Ok(Self::from_runtime(runtime))
    }

    pub fn from_tmod(bytes: &[u8]) -> Result<(Self, Vec<Texture>), String> {
        let buf = AlignedBuf::from_bytes(bytes);
        let tmod = Tmod::parse(&buf).map_err(|e| e.to_string())?;
        let textures = (0..tmod.texture_count())
            .map(|i| {
                let png = tmod
                    .texture(i)
                    .ok_or_else(|| format!("texture {i} missing in .tmod"))?;
                Texture::from_png(png).map_err(|e| format!("texture {i}: {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let runtime = Runtime::new(tmod.model.into_owned(), tmod.playback.into_owned())
            .map_err(|e| e.to_string())?;
        Ok((Self::from_runtime(runtime), textures))
    }

    pub fn parameters(&self) -> &[ParamInfo] {
        &self.params
    }

    pub fn standard_parameter(&self, role: StandardRole) -> Option<usize> {
        self.runtime.standard_parameter(role)
    }

    pub fn motion_names(&self) -> &[String] {
        &self.motion_names
    }

    pub fn expression_names(&self) -> &[String] {
        &self.expression_names
    }

    pub fn play_motion(&mut self, name: &str) -> Result<bool, String> {
        self.runtime
            .play_motion(name, 0, Priority::Normal)
            .map_err(|e| e.to_string())
    }

    pub fn stop_all_motions(&mut self) {
        self.runtime.stop_all_motions();
    }

    pub fn is_any_motion_playing(&self) -> bool {
        self.runtime.is_playing(0)
    }

    pub fn toggle_expression(&mut self, name: &str) -> Result<(), String> {
        if self.runtime.is_expression_active(name) {
            self.runtime
                .stop_expression(name)
                .map_err(|e| e.to_string())
        } else {
            self.runtime
                .play_expression(name)
                .map_err(|e| e.to_string())
        }
    }

    pub fn is_expression_active(&self, name: &str) -> bool {
        self.runtime.is_expression_active(name)
    }

    pub fn auto_blink(&self) -> bool {
        self.auto_blink
    }

    pub fn auto_breath(&self) -> bool {
        self.auto_breath
    }

    pub fn set_auto_blink(&mut self, enabled: bool) -> bool {
        if !enabled {
            let _ = self.runtime.set_blink(None);
            self.auto_blink = false;
            return true;
        }
        let find_eye = |role: StandardRole, fallback: &str| {
            self.standard_parameter(role)
                .map(|i| self.params[i].name.clone())
                .or_else(|| {
                    self.params
                        .iter()
                        .find(|p| p.name == fallback)
                        .map(|p| p.name.clone())
                })
        };
        let (Some(l), Some(r)) = (
            find_eye(StandardRole::EyeLOpen, "ParamEyeLOpen"),
            find_eye(StandardRole::EyeROpen, "ParamEyeROpen"),
        ) else {
            self.auto_blink = false;
            return false;
        };
        let cfg = BlinkConfig::new(l, r);
        if self.runtime.set_blink(Some(&cfg)).is_ok() {
            self.auto_blink = true;
            true
        } else {
            self.auto_blink = false;
            false
        }
    }

    pub fn set_auto_breath(&mut self, enabled: bool) -> bool {
        if !enabled {
            let _ = self.runtime.set_breath(None);
            self.auto_breath = false;
            return true;
        }
        let Some(name) = self
            .params
            .iter()
            .find(|p| p.name == "ParamBreath")
            .map(|p| p.name.clone())
        else {
            self.auto_breath = false;
            return false;
        };
        let cfg = BreathConfig {
            parameter: name,
            cycle: 3.2,
            amplitude: 0.5,
            offset: 0.5,
        };
        if self.runtime.set_breath(Some(&cfg)).is_ok() {
            self.auto_breath = true;
            true
        } else {
            self.auto_breath = false;
            false
        }
    }

    pub fn has_active_playback(&self) -> bool {
        self.auto_blink
            || self.auto_breath
            || self.is_any_motion_playing()
            || self
                .expression_names
                .iter()
                .any(|n| self.runtime.is_expression_active(n))
    }

    pub fn reset_physics(&mut self) {
        self.runtime.reset_physics();
    }

    pub fn value(&self, index: usize) -> f32 {
        self.values[index]
    }

    /// Sets a parameter, safely clamped to its range.
    pub fn set_parameter(&mut self, index: usize, value: f32) {
        let Some(p) = self.params.get(index) else {
            return;
        };
        let (lo, hi) = (p.min.min(p.max), p.min.max(p.max));
        let value = if value.is_finite() {
            value.clamp(lo, hi)
        } else {
            p.default
        };
        self.values[index] = value;
        self.runtime.set_parameter(index, value);
    }

    /// Releases a parameter back to motions, expressions and automatic motion.
    pub fn clear_parameter(&mut self, index: usize) {
        self.runtime.clear_parameter(index);
    }

    pub fn reset(&mut self) {
        self.runtime.stop_all_motions();
        self.runtime.stop_all_expressions();
        for i in 0..self.params.len() {
            self.values[i] = self.params[i].default;
            self.runtime.clear_parameter(i);
        }
    }

    pub fn reset_camera(&mut self) {
        self.zoom = 1.0;
        self.pan = [0.0, 0.0];
    }

    pub fn adjust_zoom(&mut self, factor: f32) {
        if factor.is_finite() && factor > 0.0 {
            self.zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        }
    }

    /// Pans the camera by normalized screen fraction `(dx, dy)` (right/up positive).
    pub fn pan_by_screen_fraction(&mut self, dx: f32, dy: f32, size: (u32, u32)) {
        let base = fit_view(self.bounds, size.0, size.1);
        let w = (base[2] - base[0]) / self.zoom;
        let h = (base[3] - base[1]) / self.zoom;
        self.pan[0] -= dx * w;
        self.pan[1] -= dy * h;
    }

    pub fn view(&self, size: (u32, u32)) -> [f32; 4] {
        let base = fit_view(self.bounds, size.0, size.1);
        let cx = (base[0] + base[2]) * 0.5 + self.pan[0];
        let cy = (base[1] + base[3]) * 0.5 + self.pan[1];
        let half_w = (base[2] - base[0]) * 0.5 / self.zoom;
        let half_h = (base[3] - base[1]) * 0.5 / self.zoom;
        [cx - half_w, cy - half_h, cx + half_w, cy + half_h]
    }

    /// Moves the first two parameters by fractions of their ranges: `dx` the
    /// first, `dy` the second. Returns whether either moved.
    pub fn drive(&mut self, dx: f32, dy: f32) -> bool {
        let mut moved = false;
        for (index, fraction) in [(0, dx), (1, dy)] {
            let Some(p) = self.params.get(index) else {
                continue;
            };
            let before = self.values[index];
            self.set_parameter(index, before + fraction * (p.max - p.min));
            moved |= self.values[index] != before;
        }
        moved
    }

    /// The bounding box of the default pose.
    pub fn bounds(&self) -> [f32; 4] {
        self.bounds
    }

    pub fn advance(&mut self, dt: f32) {
        self.runtime.update(dt);
        let evaluated = self.runtime.parameter_values();
        for (dst, &src) in self.values.iter_mut().zip(evaluated) {
            *dst = src;
        }
    }
}

/// A [`Scene`] and the renderer that draws it.
pub struct Viewer {
    pub scene: Scene,
    renderer: Renderer,
}

impl Viewer {
    /// Loads a project or `.tmod` source into a renderer on `device`.
    pub fn from_source(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        source: &LoadedSource,
    ) -> Result<Self, String> {
        match source {
            LoadedSource::Project(project) => Self::new(device, queue, project),
            LoadedSource::Tmod(bytes) => {
                let (scene, textures) = Scene::from_tmod(bytes)?;
                let mut renderer = Renderer::new(device);
                renderer
                    .set_textures_owned(device, queue, textures)
                    .map_err(|e| e.to_string())?;
                Ok(Self { scene, renderer })
            }
        }
    }

    /// Loads the project's textures (`textures/*.png`, in path order) into a
    /// renderer on `device`.
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
    ) -> Result<Self, String> {
        let scene = Scene::new(project)?;
        let textures = project
            .files
            .iter()
            .filter(|(path, _)| path.starts_with("textures/") && path.ends_with(".png"))
            .map(|(path, bytes)| Texture::from_png(bytes).map_err(|e| format!("{path}: {e}")))
            .collect::<Result<Vec<_>, _>>()?;
        let mut renderer = Renderer::new(device);
        renderer
            .set_textures_owned(device, queue, textures)
            .map_err(|e| e.to_string())?;
        Ok(Self { scene, renderer })
    }

    /// Advances the model by `dt` seconds and draws it, fitted to `size`, into
    /// `target`: an `Rgba8Unorm` render attachment of that size.
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: &wgpu::TextureView,
        size: (u32, u32),
        dt: f32,
    ) -> Result<(), String> {
        self.scene.advance(dt);
        self.draw(device, queue, target, size)
    }

    /// [`Viewer::render`] without advancing: draws the current pose again,
    /// into a second target of another size.
    pub fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: &wgpu::TextureView,
        size: (u32, u32),
    ) -> Result<(), String> {
        let view = self.scene.view(size);
        let list = self.scene.runtime.draw_list();
        self.renderer
            .render_to_view(device, queue, &list, view, target, size)
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Project {
        let dir =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tsukumoe-format/tests/fixtures/minimal");
        open_project(&dir).unwrap()
    }

    #[test]
    fn parameter_table_comes_from_the_model() {
        let scene = Scene::new(&fixture()).unwrap();
        let names: Vec<_> = scene.parameters().iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["ParamAngle", "ParamEyeOpen"]);
        let eye = &scene.parameters()[1];
        assert_eq!((eye.min, eye.max, eye.default), (0.0, 1.0, 1.0));
        assert_eq!(scene.value(1), 1.0);
    }

    #[test]
    fn values_are_clamped_and_reset_restores_defaults() {
        let mut scene = Scene::new(&fixture()).unwrap();
        scene.set_parameter(0, 100.0);
        scene.set_parameter(1, 0.25);
        assert_eq!((scene.value(0), scene.value(1)), (30.0, 0.25));
        scene.reset();
        assert_eq!((scene.value(0), scene.value(1)), (0.0, 1.0));
    }

    #[test]
    fn drive_moves_the_first_two_parameters_by_fractions_of_their_ranges() {
        let mut scene = Scene::new(&fixture()).unwrap();
        // ParamAngle is -30..30 from 0; ParamEyeOpen is 0..1 from 1.
        assert!(scene.drive(0.25, -0.25));
        assert_eq!((scene.value(0), scene.value(1)), (15.0, 0.75));
        assert!(scene.drive(10.0, 0.0), "clamped at the maximum");
        assert_eq!(scene.value(0), 30.0);
        assert!(!scene.drive(1.0, 0.0), "already at the maximum");
        assert!(!scene.drive(0.0, 0.0));
    }

    #[test]
    fn a_model_with_nothing_to_draw_gets_the_fallback_view() {
        assert_eq!(Scene::new(&fixture()).unwrap().bounds(), FALLBACK_VIEW);
        assert_eq!(bounds(&[]), None);
    }

    #[test]
    fn bounds_cover_all_points() {
        assert_eq!(
            bounds(&[1.0, 5.0, -2.0, 3.0, 4.0, -1.0]),
            Some([-2.0, -1.0, 4.0, 5.0])
        );
    }

    #[test]
    fn fit_view_keeps_the_target_aspect_and_the_center() {
        let b = [0.0, 0.0, 2.0, 1.0];
        for (w, h) in [(200, 100), (100, 200), (100, 100)] {
            let v = fit_view(b, w, h);
            let aspect = (v[2] - v[0]) / (v[3] - v[1]);
            assert!((aspect - w as f32 / h as f32).abs() < 1e-4, "{w}x{h}");
            assert!(((v[0] + v[2]) / 2.0 - 1.0).abs() < 1e-5);
            assert!(((v[1] + v[3]) / 2.0 - 0.5).abs() < 1e-5);
            // The whole model stays inside the view.
            assert!(
                v[0] <= 0.0 && v[2] >= 2.0 && v[1] <= 0.0 && v[3] >= 1.0,
                "{w}x{h}"
            );
        }
    }

    #[test]
    fn fit_view_survives_a_single_point_and_a_zero_size() {
        let v = fit_view([3.0, 3.0, 3.0, 3.0], 0, 0);
        assert!(v[2] > v[0] && v[3] > v[1]);
    }

    #[test]
    fn a_missing_project_is_an_error() {
        assert!(open_project(Path::new("/no/such/project")).is_err());
    }
}
