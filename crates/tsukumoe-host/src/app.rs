// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The window: a parameter list on the left, the model on the right.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Vec2};
use tsukumoe_tracking::VmcReceiver;
#[cfg(any(
    all(feature = "syphon", target_os = "macos"),
    all(feature = "spout", windows)
))]
use tsukumoe_ui::section_header;
use tsukumoe_ui::{
    Arg, Density, Language, Mode, NamedTheme, Preferences, Theme, Tone, Variant, badge, button,
    checkbox, hint, label, panel, select, slider, switch, text_input, tr, tr_args,
};

use crate::live::{Live, Status};
use crate::options::Options;
use crate::output::Output;
#[cfg(any(
    all(feature = "syphon", target_os = "macos"),
    all(feature = "spout", windows)
))]
use crate::output::SinkStatus;
#[cfg(all(feature = "spout", windows))]
use crate::output::SpoutSink;
#[cfg(all(feature = "syphon", target_os = "macos"))]
use crate::output::SyphonSink;
use crate::settings::{self, HostSettings};
use crate::viewer::{Viewer, open_source};

/// Pointer travel, in points, that moves a parameter across its whole range.
const DRAG_POINTS: f32 = 400.0;
/// How long to keep drawing after a change, so physics can settle. Drawing
/// stops after that: the host redraws only while something moves.
const SETTLE: Duration = Duration::from_secs(3);
const SIDEBAR_WIDTH: f32 = 300.0;
const READOUT_WIDTH: f32 = 40.0;
/// Smoothing time constants, in seconds, and the blendshape gain.
const SMOOTHING: std::ops::RangeInclusive<f32> = 0.0..=0.3;
const SENSITIVITY: std::ops::RangeInclusive<f32> = 0.5..=2.0;

struct Target {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    id: egui::TextureId,
    size: (u32, u32),
}

struct Host {
    name: String,
    viewer: Viewer,
    target: Option<Target>,
    last_frame: Instant,
    /// Draw until this time.
    active_until: Instant,
    render_error: Option<String>,
    tracking_error: Option<String>,
    settings_error: Option<String>,
    prefs: Preferences,
    themes: Vec<NamedTheme>,
    /// Where preferences are saved; `None` when the environment has no home.
    config: Option<PathBuf>,
    live: Live,
    mapping: Option<Vec<tsukumoe_tracking::Rule>>,
    started: Instant,
    port: String,
    vmc_bind_override: Option<String>,
    vmc_bind_lan: bool,
    window: WindowMode,
    /// What the window currently is, to send commands only on a change.
    applied: WindowMode,
    show_panel: bool,
    output: Output,
    /// Why the output stopped; the next frame must not clear it.
    output_error: Option<String>,
    /// The Syphon server name; editable while the output is off.
    #[cfg(all(feature = "syphon", target_os = "macos"))]
    syphon_name: String,
    /// The Spout sender name; editable while the output is off.
    #[cfg(all(feature = "spout", windows))]
    spout_name: String,
}

/// The window's look. Each flag acts independently so chroma-key opaque
/// borderless or always-on-top windows work too.
#[derive(Clone, Copy, PartialEq)]
struct WindowMode {
    transparent: bool,
    borderless: bool,
    on_top: bool,
}

impl Host {
    fn wake(&mut self) {
        self.active_until = Instant::now() + SETTLE;
    }

    fn save_host_settings(&mut self) {
        let Some(dir) = &self.config else {
            return;
        };
        let port = self
            .port
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|&p| p != 0)
            .unwrap_or(tsukumoe_tracking::DEFAULT_PORT);
        let hs = HostSettings {
            vmc_port: port,
            vmc_bind_lan: self.vmc_bind_lan,
            smoothing: self.live.smoothing(),
            sensitivity: self.live.sensitivity(),
            transparent: self.window.transparent,
            borderless: self.window.borderless,
            on_top: self.window.on_top,
            auto_blink: self.viewer.scene.auto_blink(),
            auto_breath: self.viewer.scene.auto_breath(),
            #[cfg(all(feature = "syphon", target_os = "macos"))]
            syphon_name: self.syphon_name.clone(),
            #[cfg(not(all(feature = "syphon", target_os = "macos")))]
            syphon_name: "Tsukumoe".to_owned(),
            #[cfg(all(feature = "spout", windows))]
            spout_name: self.spout_name.clone(),
            #[cfg(not(all(feature = "spout", windows)))]
            spout_name: "Tsukumoe".to_owned(),
        };
        self.settings_error = settings::write_host_settings(dir, &hs).err();
    }

    fn load_model_path(
        &mut self,
        ctx: &egui::Context,
        frame: &eframe::Frame,
        path: &std::path::Path,
    ) {
        let rs = frame
            .wgpu_render_state()
            .expect("the wgpu renderer is selected");
        let source = match open_source(path) {
            Ok(s) => s,
            Err(e) => {
                self.render_error = Some(e);
                return;
            }
        };
        let mut viewer = match Viewer::from_source(&rs.device, &rs.queue, &source) {
            Ok(v) => v,
            Err(e) => {
                self.render_error = Some(e);
                return;
            }
        };
        let blink = self.viewer.scene.auto_blink();
        let breath = self.viewer.scene.auto_breath();
        viewer.scene.set_auto_blink(blink);
        viewer.scene.set_auto_breath(breath);
        let was_tracking = self.live.enabled();
        let smoothing = self.live.smoothing();
        let sensitivity = self.live.sensitivity();
        let mut live = Live::new(&viewer.scene, self.mapping.clone());
        live.set_smoothing(smoothing);
        live.set_sensitivity(sensitivity);
        self.live.detach();
        self.viewer = viewer;
        self.live = live;
        self.name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
            "Tsukumoe - {}",
            self.name
        )));
        self.render_error = None;
        if was_tracking {
            let _ = self.set_tracking(ctx, true);
        }
        self.wake();
    }

    /// The theme, density and language selectors; a change applies at once and
    /// is saved.
    fn appearance(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let text = |key: &str| tr(&ctx, key);
        let modes = [
            ("mode:dark", text("theme-dark")),
            ("mode:light", text("theme-light")),
            ("mode:system", text("theme-system")),
        ];
        let mut options: Vec<(String, &str)> = modes
            .iter()
            .map(|(key, name)| ((*key).to_owned(), name.as_str()))
            .collect();
        options.extend(
            self.themes
                .iter()
                .map(|t| (format!("theme:{}", t.name), t.name.as_str())),
        );
        let named = self
            .prefs
            .theme
            .as_ref()
            .filter(|name| self.themes.iter().any(|t| &t.name == *name));
        let mut choice = match (named, self.prefs.mode) {
            (Some(name), _) => format!("theme:{name}"),
            (None, Mode::Dark) => "mode:dark".to_owned(),
            (None, Mode::Light) => "mode:light".to_owned(),
            (None, Mode::System) => "mode:system".to_owned(),
        };
        let densities = [
            (Density::Compact, text("density-compact")),
            (Density::Regular, text("density-regular")),
        ];
        let density_options: Vec<(Density, &str)> =
            densities.iter().map(|(d, n)| (*d, n.as_str())).collect();
        let auto = text("language-auto");
        let mut language_options = vec![(None, auto.as_str())];
        language_options.extend(Language::ALL.map(|l| (Some(l), l.native_name())));
        let mut density = self.prefs.density;
        let mut language = self.prefs.language;
        let (theme_changed, density_changed, language_changed) = ui
            .horizontal_wrapped(|ui| {
                let theme = select(ui, "theme", &text("host-theme"), &mut choice, &options);
                let dens = select(
                    ui,
                    "density",
                    &text("host-density"),
                    &mut density,
                    &density_options,
                );
                let lang = select(
                    ui,
                    "language",
                    &text("host-language"),
                    &mut language,
                    &language_options,
                );
                (theme.changed(), dens.changed(), lang.changed())
            })
            .inner;
        if theme_changed {
            match choice.split_once(':') {
                Some(("theme", name)) => self.prefs.theme = Some(name.to_owned()),
                Some((_, "light")) => (self.prefs.theme, self.prefs.mode) = (None, Mode::Light),
                Some((_, "system")) => (self.prefs.theme, self.prefs.mode) = (None, Mode::System),
                _ => (self.prefs.theme, self.prefs.mode) = (None, Mode::Dark),
            }
        }
        if density_changed {
            self.prefs.density = density;
        }
        if language_changed {
            self.prefs.language = language;
        }
        if theme_changed || density_changed || language_changed {
            self.prefs.apply(&ctx, &self.themes);
            if let Some(dir) = &self.config {
                self.settings_error = settings::write_preferences(dir, &self.prefs).err();
            }
        }
    }

    /// Sends the window commands for a changed `window`.
    fn apply_window(&mut self, ctx: &egui::Context) {
        use egui::{ViewportCommand as Cmd, WindowLevel};
        let (old, new) = (self.applied, self.window);
        if old == new {
            return;
        }
        if new.borderless != old.borderless {
            ctx.send_viewport_cmd(Cmd::Decorations(!new.borderless));
        }
        if new.on_top != old.on_top {
            ctx.send_viewport_cmd(Cmd::WindowLevel(if new.on_top {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            }));
        }
        self.applied = new;
        self.save_host_settings();
        self.wake();
    }

    fn vmc_bind_host(&self) -> &str {
        if let Some(ip) = &self.vmc_bind_override {
            ip.as_str()
        } else if self.vmc_bind_lan {
            "0.0.0.0"
        } else {
            "127.0.0.1"
        }
    }

    /// Starts or stops the VMC receiver; a bind failure is recorded and returned.
    fn set_tracking(&mut self, ctx: &egui::Context, on: bool) -> Result<(), String> {
        if !on {
            self.live.detach();
            self.tracking_error = None;
            return Ok(());
        }
        match self.port.trim().parse::<u16>() {
            Ok(port) if port != 0 => {
                let bind_host = self.vmc_bind_host().to_owned();
                match VmcReceiver::bind((bind_host.as_str(), port)) {
                    Ok(rx) => {
                        self.live.attach(Box::new(rx));
                        self.tracking_error = None;
                        self.save_host_settings();
                        Ok(())
                    }
                    Err(e) => {
                        let msg = format!("UDP {bind_host}:{port}: {e}");
                        self.tracking_error = Some(msg.clone());
                        Err(msg)
                    }
                }
            }
            _ => {
                let msg = tr(ctx, "live-port-invalid");
                self.tracking_error = Some(msg.clone());
                Err(msg)
            }
        }
    }

    /// Starts or stops the Syphon output; a failure is recorded and returned.
    #[cfg(all(feature = "syphon", target_os = "macos"))]
    fn set_syphon(&mut self, on: bool) -> Result<(), String> {
        if !on {
            self.output.detach();
            self.output_error = None;
            return Ok(());
        }
        match SyphonSink::new(self.syphon_name.trim()) {
            Ok(sink) => {
                self.output.attach(Box::new(sink));
                self.output_error = None;
                Ok(())
            }
            Err(e) => {
                self.output_error = Some(e.clone());
                Err(e)
            }
        }
    }

    #[cfg(all(feature = "syphon", target_os = "macos"))]
    fn syphon_panel(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let text = |key: &str| tr(&ctx, key);
        section_header(ui, &text("syphon-title"));
        ui.horizontal(|ui| {
            let mut on = self.output.enabled();
            if switch(ui, &mut on, &text("syphon-title")).changed() {
                let _ = self.set_syphon(on);
            }
            if let Some(sink) = self.output.sink() {
                let (key, tone) = match sink.status() {
                    SinkStatus::NoClients => ("syphon-status-no-clients", Tone::Warning),
                    SinkStatus::Publishing => ("syphon-status-publishing", Tone::Success),
                };
                badge(ui, &text(key), tone);
            }
        });
        hint(ui, text("syphon-name"));
        ui.add_enabled_ui(!self.output.enabled(), |ui| {
            text_input(ui, &mut self.syphon_name, &text("syphon-name"), "Tsukumoe");
        });
    }

    /// Starts or stops the Spout output; a failure is recorded and returned.
    #[cfg(all(feature = "spout", windows))]
    fn set_spout(&mut self, on: bool) -> Result<(), String> {
        if !on {
            self.output.detach();
            self.output_error = None;
            return Ok(());
        }
        match SpoutSink::new(self.spout_name.trim()) {
            Ok(sink) => {
                self.output.attach(Box::new(sink));
                self.output_error = None;
                Ok(())
            }
            Err(e) => {
                self.output_error = Some(e.clone());
                Err(e)
            }
        }
    }

    #[cfg(all(feature = "spout", windows))]
    fn spout_panel(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let text = |key: &str| tr(&ctx, key);
        section_header(ui, &text("spout-title"));
        ui.horizontal(|ui| {
            let mut on = self.output.enabled();
            if switch(ui, &mut on, &text("spout-title")).changed() {
                let _ = self.set_spout(on);
            }
            if let Some(sink) = self.output.sink() {
                let (key, tone) = match sink.status() {
                    SinkStatus::NoClients => ("spout-status-no-clients", Tone::Warning),
                    SinkStatus::Publishing => ("spout-status-publishing", Tone::Success),
                };
                badge(ui, &text(key), tone);
            }
        });
        hint(ui, text("spout-name"));
        ui.add_enabled_ui(!self.output.enabled(), |ui| {
            text_input(ui, &mut self.spout_name, &text("spout-name"), "Tsukumoe");
        });
    }

    fn playback_panel(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let text = |key: &str| tr(&ctx, key);
        ui.horizontal_wrapped(|ui| {
            let mut blink = self.viewer.scene.auto_blink();
            if checkbox(ui, &mut blink, &text("host-auto-blink")).changed() {
                self.viewer.scene.set_auto_blink(blink);
                self.save_host_settings();
                self.wake();
            }
            let mut breath = self.viewer.scene.auto_breath();
            if checkbox(ui, &mut breath, &text("host-auto-breath")).changed() {
                self.viewer.scene.set_auto_breath(breath);
                self.save_host_settings();
                self.wake();
            }
        });
        let expressions: Vec<String> = self.viewer.scene.expression_names().to_vec();
        if !expressions.is_empty() {
            hint(ui, text("host-expressions"));
            ui.horizontal_wrapped(|ui| {
                for name in &expressions {
                    let active = self.viewer.scene.is_expression_active(name);
                    let variant = if active {
                        Variant::Primary
                    } else {
                        Variant::Secondary
                    };
                    if button(ui, name, variant).clicked() {
                        let _ = self.viewer.scene.toggle_expression(name);
                        self.wake();
                    }
                }
            });
        }
        let motions: Vec<String> = self.viewer.scene.motion_names().to_vec();
        if !motions.is_empty() {
            hint(ui, text("host-motions"));
            ui.horizontal_wrapped(|ui| {
                for name in &motions {
                    if button(ui, name, Variant::Secondary).clicked() {
                        let _ = self.viewer.scene.play_motion(name);
                        self.wake();
                    }
                }
                if self.viewer.scene.is_any_motion_playing()
                    && button(ui, &text("host-stop-motions"), Variant::Secondary).clicked()
                {
                    self.viewer.scene.stop_all_motions();
                    self.wake();
                }
            });
        }
        ui.horizontal_wrapped(|ui| {
            if button(ui, &text("host-reset-physics"), Variant::Secondary).clicked() {
                self.viewer.scene.reset_physics();
                self.wake();
            }
            if button(ui, &text("host-reset-camera"), Variant::Secondary).clicked() {
                self.viewer.scene.reset_camera();
                self.wake();
            }
        });
    }

    fn live_panel(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let text = |key: &str| tr(&ctx, key);
        ui.horizontal(|ui| {
            let mut on = self.live.enabled();
            if switch(ui, &mut on, &text("live-tracking")).changed() {
                let _ = self.set_tracking(&ctx, on);
            }
            let (key, tone) = match self.live.status() {
                Status::Off => ("live-status-off", Tone::Neutral),
                Status::Waiting => ("live-status-waiting", Tone::Warning),
                Status::Receiving => ("live-status-receiving", Tone::Success),
                Status::Dropped => ("live-status-dropped", Tone::Error),
            };
            badge(ui, &text(key), tone);
        });
        hint(ui, text("live-port"));
        ui.add_enabled_ui(!self.live.enabled(), |ui| {
            text_input(ui, &mut self.port, &text("live-port"), "39539");
            if self.vmc_bind_override.is_none()
                && checkbox(ui, &mut self.vmc_bind_lan, &text("live-bind-lan")).changed()
            {
                self.save_host_settings();
            }
        });
        for (key, range, get, set) in [
            (
                "live-smoothing",
                SMOOTHING,
                Live::smoothing as fn(&Live) -> f32,
                Live::set_smoothing as fn(&mut Live, f32),
            ),
            (
                "live-sensitivity",
                SENSITIVITY,
                Live::sensitivity,
                Live::set_sensitivity,
            ),
        ] {
            let mut value = get(&self.live);
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(110.0, 20.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| label(ui, text(key)),
                );
                let width = (ui.available_width() - READOUT_WIDTH).max(40.0);
                let changed = ui
                    .allocate_ui(Vec2::new(width, 20.0), |ui| {
                        slider(ui, &mut value, range, &text(key)).changed()
                    })
                    .inner;
                hint(ui, format!("{value:.2}"));
                if changed {
                    set(&mut self.live, value);
                    self.save_host_settings();
                }
            });
        }
        hint(
            ui,
            tr_args(
                &ctx,
                "live-mapping",
                &[
                    ("bound", Arg::from(self.live.bound())),
                    ("skipped", Arg::from(self.live.skipped())),
                ],
            ),
        );
        if self.live.enabled() {
            let stats = self.live.stats();
            hint(
                ui,
                tr_args(
                    &ctx,
                    "live-packets",
                    &[("packets", Arg::from(stats.packets as usize))],
                ),
            );
            hint(ui, text("live-driven"));
        }
    }

    fn window_panel(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let text = |key: &str| tr(&ctx, key);
        checkbox(ui, &mut self.window.transparent, &text("live-transparent"));
        checkbox(ui, &mut self.window.borderless, &text("live-borderless"));
        checkbox(ui, &mut self.window.on_top, &text("live-on-top"));
        #[cfg(all(feature = "syphon", target_os = "macos"))]
        self.syphon_panel(ui);
        #[cfg(all(feature = "spout", windows))]
        self.spout_panel(ui);
        hint(ui, text("live-hint-panel"));
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let t = Theme::get(ui.ctx());
        let ctx = ui.ctx().clone();
        panel(ui, |ui| {
            ui.set_width(SIDEBAR_WIDTH - 2.0 * t.metrics.pad);
            ui.horizontal(|ui| {
                label(ui, self.name.clone());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if button(ui, &tr(&ctx, "host-panel-hide"), Variant::Secondary).clicked() {
                        self.show_panel = false;
                    }
                    if button(ui, &tr(&ctx, "host-reset"), Variant::Secondary).clicked() {
                        self.viewer.scene.reset();
                        self.viewer.scene.reset_camera();
                        self.wake();
                    }
                });
            });
            let count = self.viewer.scene.parameters().len();
            hint(
                ui,
                tr_args(&ctx, "host-parameters", &[("count", Arg::from(count))]),
            );
            hint(ui, tr(&ctx, "host-hint-drive"));
            for e in self
                .render_error
                .iter()
                .chain(&self.tracking_error)
                .chain(&self.output_error)
                .chain(&self.settings_error)
            {
                badge(ui, e, Tone::Error);
            }
            egui::CollapsingHeader::new(tr(&ctx, "live-tracking"))
                .default_open(true)
                .show(ui, |ui| self.live_panel(ui));
            egui::CollapsingHeader::new(tr(&ctx, "host-playback"))
                .default_open(
                    !self.viewer.scene.expression_names().is_empty()
                        || !self.viewer.scene.motion_names().is_empty(),
                )
                .show(ui, |ui| self.playback_panel(ui));
            egui::CollapsingHeader::new(tr(&ctx, "host-window"))
                .default_open(false)
                .show(ui, |ui| self.window_panel(ui));
            egui::CollapsingHeader::new(tr(&ctx, "host-appearance"))
                .default_open(false)
                .show(ui, |ui| self.appearance(ui));
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .show(ui, |ui| {
                    let count = self.viewer.scene.parameters().len();
                    for i in 0..count {
                        let mut value = self.viewer.scene.value(i);
                        let (min, max) = {
                            let p = &self.viewer.scene.parameters()[i];
                            (p.min, p.max)
                        };
                        let driven = self.live.is_driven(i);
                        let changed = ui
                            .horizontal(|ui| {
                                let name = self.viewer.scene.parameters()[i].name.as_str();
                                ui.allocate_ui_with_layout(
                                    Vec2::new(110.0, t.metrics.control),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| ui.add(egui::Label::new(name).truncate()),
                                );
                                let width = (ui.available_width() - READOUT_WIDTH).max(40.0);
                                let changed = ui
                                    .allocate_ui(Vec2::new(width, t.metrics.control), |ui| {
                                        // Read-only while the tracking drives it.
                                        ui.add_enabled_ui(!driven, |ui| {
                                            slider(ui, &mut value, min..=max, name).changed()
                                        })
                                        .inner
                                    })
                                    .inner;
                                hint(ui, format!("{value:.2}"));
                                changed
                            })
                            .inner;
                        if changed {
                            self.viewer.scene.set_parameter(i, value);
                            self.wake();
                        }
                    }
                });
        });
    }

    /// Makes the render target match `size` (pixels), registering it with egui.
    fn ensure_target(&mut self, frame: &eframe::Frame, size: (u32, u32)) {
        if self.target.as_ref().map(|t| t.size) == Some(size) {
            return;
        }
        let rs = frame
            .wgpu_render_state()
            .expect("the wgpu renderer is selected");
        let mut renderer = rs.renderer.write();
        if let Some(old) = self.target.take() {
            renderer.free_texture(&old.id);
        }
        let texture = rs.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: tsukumoe_gpu::OUTPUT_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let id = renderer.register_native_texture(&rs.device, &view, wgpu::FilterMode::Linear);
        self.target = Some(Target {
            texture,
            view,
            id,
            size,
        });
        // A new target is empty: draw it.
        self.active_until = self.active_until.max(Instant::now());
    }

    fn viewport(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let avail = ui.available_size();
        let ppp = ui.ctx().pixels_per_point();
        let max_dim = frame
            .wgpu_render_state()
            .map_or(8192, |rs| rs.device.limits().max_texture_dimension_2d);
        let size = (
            ((avail.x * ppp) as u32).clamp(1, max_dim),
            ((avail.y * ppp) as u32).clamp(1, max_dim),
        );
        let resized = self.target.as_ref().map(|t| t.size) != Some(size);
        self.ensure_target(frame, size);
        let (rect, response) = ui.allocate_exact_size(avail, egui::Sense::click_and_drag());

        let space_down = ui.input(|i| i.key_down(egui::Key::Space));
        if response.hovered() && space_down {
            let delta = ui.input(|i| i.pointer.delta());
            let dx = if self.live.is_driven(0) {
                0.0
            } else {
                delta.x / DRAG_POINTS
            };
            let dy = if self.live.is_driven(1) {
                0.0
            } else {
                -delta.y / DRAG_POINTS
            };
            // Right is +x and up is +y, as on a slider and in the model.
            if self.viewer.scene.drive(dx, dy) {
                self.wake();
            }
        } else {
            // Borderless window drag on primary drag.
            if self.window.borderless && response.drag_started_by(egui::PointerButton::Primary) {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            // Middle-button drag (or primary drag when bordered) pans the camera.
            let pan_drag = response.dragged_by(egui::PointerButton::Middle)
                || (!self.window.borderless && response.dragged_by(egui::PointerButton::Primary));
            if pan_drag {
                let delta = response.drag_delta();
                if delta != Vec2::ZERO && rect.width() > 0.0 && rect.height() > 0.0 {
                    self.viewer.scene.pan_by_screen_fraction(
                        delta.x / rect.width(),
                        -delta.y / rect.height(),
                        size,
                    );
                    self.wake();
                }
            }
            // Scroll wheel zooms the camera.
            if response.hovered() {
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                if scroll.abs() > 0.0 {
                    let factor = (1.0 + scroll * 0.002).clamp(0.5, 2.0);
                    self.viewer.scene.adjust_zoom(factor);
                    self.wake();
                }
            }
            if response.double_clicked() {
                self.viewer.scene.reset_camera();
                self.wake();
            }
        }

        // Right-click context menu so users can always toggle the panel or reset.
        let ctx = ui.ctx().clone();
        response.context_menu(|ui| {
            let label_key = if self.show_panel {
                "host-panel-hide"
            } else {
                "host-panel-show"
            };
            if ui.button(tr(&ctx, label_key)).clicked() {
                self.show_panel = !self.show_panel;
                ui.close();
            }
            if ui.button(tr(&ctx, "host-reset-camera")).clicked() {
                self.viewer.scene.reset_camera();
                self.wake();
                ui.close();
            }
            if ui.button(tr(&ctx, "host-reset")).clicked() {
                self.viewer.scene.reset();
                self.wake();
                ui.close();
            }
            if ui.button(tr(&ctx, "host-reset-physics")).clicked() {
                self.viewer.scene.reset_physics();
                self.wake();
                ui.close();
            }
        });

        let now = Instant::now();
        if resized || now < self.active_until {
            let dt = now.duration_since(self.last_frame).as_secs_f32().min(0.1);
            let rs = frame
                .wgpu_render_state()
                .expect("the wgpu renderer is selected");
            let target = self.target.as_ref().expect("target was just ensured");
            match self
                .viewer
                .render(&rs.device, &rs.queue, &target.view, size, dt)
            {
                Ok(()) => {
                    self.render_error = None;
                    // The output gets the same frame the window just drew.
                    let viewer = &mut self.viewer;
                    if let Err(e) =
                        self.output
                            .publish(&rs.device, &rs.queue, &target.texture, |view, size| {
                                viewer.draw(&rs.device, &rs.queue, view, size)
                            })
                    {
                        self.output_error = Some(e);
                        self.output.detach();
                    }
                }
                Err(e) => self.render_error = Some(e),
            }
            ui.ctx().request_repaint();
        }
        self.last_frame = now;
        if let Some(target) = &self.target {
            ui.painter().image(
                target.id,
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        // Floating corner button when the sidebar is hidden so macOS users are
        // never trapped by F1 being mapped to brightness.
        if !self.show_panel {
            egui::Area::new(egui::Id::unique("host-show-panel-btn"))
                .fixed_pos(rect.left_top() + Vec2::splat(8.0))
                .show(ui.ctx(), |ui| {
                    if button(ui, &tr(&ctx, "host-panel-show"), Variant::Secondary).clicked() {
                        self.show_panel = true;
                    }
                });
        }
    }
}

impl eframe::App for Host {
    /// Transparent: the surface is cleared to alpha 0 and nothing paints behind
    /// the model. The renderer's output is premultiplied alpha, which is also
    /// what egui composites, so the image goes through unchanged.
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        if self.window.transparent {
            [0.0; 4]
        } else {
            visuals.panel_fill.to_normalized_gamma_f32()
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let Theme {
            colors, metrics, ..
        } = Theme::get(ui.ctx());
        let (background, pad) = (colors.background, metrics.pad);
        let dropped_path = ui
            .ctx()
            .input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()));
        if let Some(path) = dropped_path {
            let ctx = ui.ctx().clone();
            self.load_model_path(&ctx, frame, &path);
        }
        self.apply_window(ui.ctx());
        if ui.input(|i| i.key_pressed(egui::Key::F1)) {
            self.show_panel = !self.show_panel;
        }
        if self
            .live
            .step(self.started.elapsed().as_secs_f64(), &mut self.viewer.scene)
        {
            self.wake();
        }
        // Only spin 60fps when actively receiving/dropping tracking, running
        // playback/auto motion, or publishing to an output sink with receivers.
        let output_active = self.output.sink().is_some_and(|s| s.wants_frame());
        if matches!(self.live.status(), Status::Receiving | Status::Dropped)
            || self.viewer.scene.has_active_playback()
            || output_active
        {
            self.wake();
        } else if self.live.status() == Status::Waiting || self.output.enabled() {
            // Low-power poll while waiting for the first packet or Syphon client.
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        if self.show_panel {
            egui::Panel::left("parameters")
                .resizable(false)
                .exact_size(SIDEBAR_WIDTH)
                .frame(egui::Frame::NONE.fill(background).inner_margin(pad))
                .show(ui, |ui| self.sidebar(ui));
        }
        let fill = if self.window.transparent {
            egui::Color32::TRANSPARENT
        } else {
            background
        };
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(fill))
            .show(ui, |ui| self.viewport(ui, frame));
    }
}

/// Opens `path` (project directory, `.tproj`, or `.tmod`) and shows it until the window closes.
pub fn run(mut options: Options) -> Result<(), String> {
    let path = options.project.clone();
    let source = open_source(&path)?;
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let native = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("Tsukumoe - {name}"))
            .with_inner_size([1200.0, 800.0])
            // The surface must be created with alpha to be made transparent later.
            .with_transparent(true),
        ..Default::default()
    };
    eframe::run_native(
        "tsukumoe-host",
        native,
        Box::new(move |cc| {
            tsukumoe_ui::init(&cc.egui_ctx);
            let config = settings::config_dir();
            let (themes, theme_errors) = config.as_deref().map_or_else(
                || (tsukumoe_ui::builtin_themes(), Vec::new()),
                settings::load_themes,
            );
            let prefs = config
                .as_deref()
                .map(settings::read_preferences)
                .unwrap_or_default();
            let saved = config
                .as_deref()
                .map(settings::read_host_settings)
                .unwrap_or_default();
            prefs.apply(&cc.egui_ctx, &themes);
            let rs = cc
                .wgpu_render_state
                .as_ref()
                .ok_or("no wgpu render state")?;
            let mut viewer = Viewer::from_source(&rs.device, &rs.queue, &source)?;
            viewer.scene.set_auto_blink(saved.auto_blink);
            viewer.scene.set_auto_breath(saved.auto_breath);
            let mapping = options.mapping.take();
            let mut live = Live::new(&viewer.scene, mapping.clone());
            live.set_smoothing(saved.smoothing);
            live.set_sensitivity(saved.sensitivity);
            let port = options.vmc_port.unwrap_or(saved.vmc_port).to_string();
            let window = WindowMode {
                transparent: options.transparent || saved.transparent,
                borderless: saved.borderless,
                on_top: saved.on_top,
            };
            let mut host = Host {
                name,
                viewer,
                target: None,
                last_frame: Instant::now(),
                active_until: Instant::now() + SETTLE,
                render_error: None,
                tracking_error: None,
                settings_error: (!theme_errors.is_empty()).then(|| theme_errors.join("\n")),
                prefs,
                themes,
                config,
                live,
                mapping,
                started: Instant::now(),
                port,
                vmc_bind_override: options.vmc_bind.take(),
                vmc_bind_lan: saved.vmc_bind_lan,
                window,
                applied: WindowMode {
                    transparent: false,
                    borderless: false,
                    on_top: false,
                },
                show_panel: true,
                output: Output::new(options.syphon_size.or(options.spout_size)),
                output_error: None,
                #[cfg(all(feature = "syphon", target_os = "macos"))]
                syphon_name: if options.syphon_name == crate::options::DEFAULT_SYPHON_NAME {
                    saved.syphon_name
                } else {
                    options.syphon_name.clone()
                },
                #[cfg(all(feature = "spout", windows))]
                spout_name: if options.spout_name == crate::options::DEFAULT_SPOUT_NAME {
                    saved.spout_name
                } else {
                    options.spout_name.clone()
                },
            };
            #[cfg(all(feature = "syphon", target_os = "macos"))]
            if options.syphon {
                host.set_syphon(true)?;
            }
            #[cfg(all(feature = "spout", windows))]
            if options.spout {
                host.set_spout(true)?;
            }
            if options.vmc_port.is_some() {
                host.set_tracking(&cc.egui_ctx, true)?;
            }
            Ok(Box::new(host))
        }),
    )
    .map_err(|e| e.to_string())
}
