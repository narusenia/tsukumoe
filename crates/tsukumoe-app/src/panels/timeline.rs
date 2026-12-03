// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The timeline: the motions of the model, the curves of one motion as lanes of
//! keys on a time axis, and a playhead. Playing sets the parameter values of
//! the view (never the model); every edit goes out as a command. A drag works
//! on a copy of the curve and sends one `SetMotionCurve` when it ends.

use egui::{Color32, Pos2, Rect, Sense, Shape, Stroke, Ui, pos2, vec2};
use tsukumoe_core::command::{Command, MotionTarget};
use tsukumoe_core::model::Model;
use tsukumoe_core::playback::{Curve, CurveTarget, Motion};
use tsukumoe_ui::{
    Arg, Icon, Theme, Variant, button, checkbox, hint, icon_button, number, number_edit, tr,
    tr_args,
};

use crate::view::ViewState;

pub(super) const LABEL_WIDTH: f32 = 150.0;
const RULER_HEIGHT: f32 = 22.0;
const LANE_HEIGHT: f32 = 26.0;
const KEY_RADIUS: f32 = 5.0;
/// A press within this many points of a key picks it.
const KEY_HIT: f32 = 8.0;
pub const DEFAULT_ZOOM: f32 = 120.0;
const ZOOM_RANGE: (f32, f32) = (10.0, 2000.0);

/// What the timeline remembers between frames. Not saved, not in the history.
#[derive(Clone, Debug)]
pub struct State {
    pub motion: Option<String>,
    /// The playhead, in seconds.
    pub time: f32,
    pub playing: bool,
    /// Points per second.
    pub zoom: f32,
    /// The time at the left edge, in seconds.
    pub scroll: f32,
    pub curve: Option<usize>,
    pub key: Option<usize>,
    /// The curve being dragged or typed into, until the edit ends.
    pub(super) work: Option<(usize, Curve)>,
    /// The segment the curve editor's kind buttons act on.
    pub segment: Option<usize>,
    /// The keys picked in the curve editor (`key` is the main one).
    pub picked: Vec<usize>,
    pub(super) drag: Option<super::curve_editor::Drag>,
    /// Locked vertical value range while dragging in the curve editor so the
    /// y-axis does not auto-rescale under the pointer.
    pub(super) drag_range: Option<(f32, f32)>,
    /// The playhead moved or the motion changed: the parameters follow.
    pub(super) apply: bool,
    scrubbing: bool,
    /// The UI pass number on which [`tick`] already advanced playback.
    last_tick_pass: Option<u64>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            motion: None,
            time: 0.0,
            playing: false,
            zoom: DEFAULT_ZOOM,
            scroll: 0.0,
            curve: None,
            key: None,
            work: None,
            segment: None,
            picked: Vec::new(),
            drag: None,
            drag_range: None,
            apply: false,
            scrubbing: false,
            last_tick_pass: None,
        }
    }
}

pub enum Out {
    Command(Command, String),
    Error(&'static str),
    /// Ask for a motion file to import.
    Import,
}

impl State {
    /// The motion chosen, if the model still has it.
    pub fn current<'m>(&self, model: &'m Model) -> Option<(&str, &'m Motion)> {
        let name = self.motion.as_deref()?;
        let id = model.motions().find(name)?;
        Some((name, model.motions().get(id)?))
    }

    pub fn select_motion(&mut self, name: Option<String>) {
        self.motion = name;
        self.curve = None;
        self.key = None;
        self.work = None;
        self.segment = None;
        self.picked.clear();
        self.drag = None;
        self.drag_range = None;
        self.playing = false;
        self.time = 0.0;
        self.apply = true;
    }

    pub fn x_of(&self, time: f32) -> f32 {
        (time - self.scroll) * self.zoom
    }

    pub fn time_at(&self, x: f32) -> f32 {
        x / self.zoom + self.scroll
    }

    /// Moves the playhead; the parameters follow at the next frame.
    pub fn seek(&mut self, time: f32) {
        self.time = time.max(0.0);
        self.apply = true;
    }

    /// Plays, or pauses a playing motion. From the end it plays from the start.
    pub fn toggle_play(&mut self, duration: f32) {
        if self.playing {
            self.playing = false;
        } else {
            if self.time >= duration {
                self.seek(0.0);
            }
            self.playing = true;
        }
    }

    /// Advances a playing motion by `dt` seconds.
    pub fn advance(&mut self, motion: &Motion, dt: f32) {
        if !self.playing {
            return;
        }
        self.time += dt;
        if self.time >= motion.duration {
            if motion.looped && motion.duration > 0.0 {
                self.time %= motion.duration;
            } else {
                self.time = motion.duration;
                self.playing = false;
            }
        }
        self.apply = true;
    }
}

/// A name for a new motion that no motion has.
pub fn unique_motion_name(model: &Model) -> String {
    (1..)
        .map(|n| format!("Motion{n}"))
        .find(|name| model.motions().find(name).is_none())
        .expect("endless range")
}

/// The name a curve's target goes by.
pub fn target_name(model: &Model, target: CurveTarget) -> String {
    match target {
        CurveTarget::Parameter(id) => model.parameters().name(id),
        CurveTarget::PartOpacity(id) => model.parts().name(id),
    }
    .unwrap_or("?")
    .to_owned()
}

/// The parameter values a motion gives at `time`: one per parameter curve.
pub fn values_at(model: &Model, motion: &Motion, time: f32) -> Vec<(String, f32)> {
    motion
        .curves
        .iter()
        .filter_map(|c| match c.target {
            CurveTarget::Parameter(id) => {
                Some((model.parameters().name(id)?.to_owned(), c.value_at(time)))
            }
            CurveTarget::PartOpacity(_) => None,
        })
        .collect()
}

/// The part opacities a motion gives at `time`: one per part opacity curve.
pub fn part_opacities_at(model: &Model, motion: &Motion, time: f32) -> Vec<(String, f32)> {
    motion
        .curves
        .iter()
        .filter_map(|c| match c.target {
            CurveTarget::PartOpacity(id) => {
                Some((model.parts().name(id)?.to_owned(), c.value_at(time)))
            }
            CurveTarget::Parameter(_) => None,
        })
        .collect()
}

/// Applies the motion's parameter and part opacity curves at the current playhead.
fn apply_playhead(model: &Model, motion: &Motion, view: &mut ViewState) {
    let time = view.timeline.time;
    for (param, value) in values_at(model, motion, time) {
        if let Some(id) = model.parameters().find(&param)
            && let Some(p) = model.parameters().get(id)
        {
            view.set_param(&param, p, value);
        }
    }
    let part_values = part_opacities_at(model, motion, time);
    view.clear_part_opacities();
    for (part, value) in part_values {
        view.set_part_opacity(&part, value);
    }
}

/// Advances timeline playback and applies curves even when the Timeline tab is
/// hidden. Safe to call both from `Editor::ui` and `timeline::show`: advances
/// at most once per egui pass.
pub fn tick(ctx: &egui::Context, model: &Model, view: &mut ViewState) {
    let pass = ctx.cumulative_pass_nr();
    if view.timeline.last_tick_pass == Some(pass) {
        return;
    }
    view.timeline.last_tick_pass = Some(pass);
    if view.timeline.motion.is_some() && view.timeline.current(model).is_none() {
        view.timeline.select_motion(None);
        view.clear_part_opacities();
    }
    let Some((_, motion)) = view.timeline.current(model).map(|(n, m)| (n, m.clone())) else {
        view.clear_part_opacities();
        return;
    };
    view.timeline.advance(&motion, ctx.input(|i| i.stable_dt));
    if view.timeline.playing {
        ctx.request_repaint();
    }
    if std::mem::take(&mut view.timeline.apply) {
        apply_playhead(model, &motion, view);
    }
}

pub(super) fn set_curve(motion: &str, index: usize, curve: &Curve) -> Command {
    Command::SetMotionCurve {
        motion: motion.to_owned(),
        curve: index,
        start: curve.start,
        segments: curve.segments.clone(),
    }
}

/// The commands that make a new curve for `target` and put a key at `time`
/// with `value` (replacing the key already there).
pub fn key_here(
    model: &Model,
    motion: &str,
    target: &MotionTarget,
    time: f32,
    value: f32,
) -> Result<Command, &'static str> {
    let (_, m) = model
        .motions()
        .find(motion)
        .and_then(|id| model.motions().get(id).map(|m| (id, m)))
        .ok_or("timeline-error-no-motion")?;
    let target_id = match target {
        MotionTarget::Parameter { name } => {
            model.parameters().find(name).map(CurveTarget::Parameter)
        }
        MotionTarget::PartOpacity { name } => {
            model.parts().find(name).map(CurveTarget::PartOpacity)
        }
    }
    .ok_or("timeline-error-no-target")?;
    let existing = m.curves.iter().position(|c| c.target == target_id);
    let mut curve = existing.map_or_else(
        || Curve {
            target: target_id,
            start: [0.0, value],
            segments: Vec::new(),
            fade_in: None,
            fade_out: None,
        },
        |i| m.curves[i].clone(),
    );
    match curve.key_at(time) {
        Some(k) => {
            let [t, _] = curve.key(k).expect("key_at gives a key");
            curve
                .move_key(k, t, value)
                .map_err(|_| "timeline-error-bad-key")?;
        }
        None => {
            let k = curve
                .insert_key(time)
                .map_err(|_| "timeline-error-bad-key")?;
            let [t, _] = curve.key(k).expect("insert_key gives a key");
            curve
                .move_key(k, t, value)
                .map_err(|_| "timeline-error-bad-key")?;
        }
    }
    let mut commands = Vec::new();
    let index = match existing {
        Some(i) => i,
        None => {
            commands.push(Command::AddMotionCurve {
                motion: motion.to_owned(),
                target: target.clone(),
            });
            m.curves.len()
        }
    };
    commands.push(set_curve(motion, index, &curve));
    Ok(Command::Batch { commands })
}

pub fn show(ui: &mut Ui, model: &Model, view: &mut ViewState) -> Vec<Out> {
    let mut outs = Vec::new();
    let ctx = ui.ctx().clone();
    let t = |k: &str| tr(&ctx, k);
    tick(&ctx, model, view);
    toolbar(ui, model, view, &mut outs);
    let Some((name, motion)) = view
        .timeline
        .current(model)
        .map(|(n, m)| (n.to_owned(), m.clone()))
    else {
        hint(ui, t("timeline-empty"));
        return outs;
    };
    actions_row(ui, model, view, &name, &motion, &mut outs);
    // The curve editor takes the lower part when a curve is picked, leaving
    // room at the bottom for `key_fields` when a key is selected.
    let editor = view.timeline.curve.filter(|i| *i < motion.curves.len());
    let has_key_fields = view.timeline.curve.zip(view.timeline.key).is_some();
    let fields_height = if has_key_fields {
        Theme::get(&ctx).metrics.control + ui.spacing().item_spacing.y + 4.0
    } else {
        0.0
    };
    let avail = (ui.available_height() - fields_height).max(80.0);
    let editor_height = editor.map_or(0.0, |_| (avail * 0.5).clamp(110.0, 340.0).min(avail * 0.65));
    ui.scope(|ui| {
        ui.set_max_height((avail - editor_height).max(40.0));
        body(ui, model, view, &name, &motion, &mut outs);
    });
    if let Some(ci) = editor {
        ui.allocate_ui(vec2(ui.available_width(), editor_height), |ui| {
            super::curve_editor::show(ui, model, view, &name, ci, &mut outs);
        });
    }
    let fields_active = key_fields(ui, view, &motion);
    commit_work(ui, view, &name, &motion, fields_active, &mut outs);
    if std::mem::take(&mut view.timeline.apply) {
        let mut live_motion = motion.clone();
        if let Some((wi, work_curve)) = &view.timeline.work
            && let Some(slot) = live_motion.curves.get_mut(*wi)
        {
            *slot = work_curve.clone();
        }
        apply_playhead(model, &live_motion, view);
    }
    outs
}

fn toolbar(ui: &mut Ui, model: &Model, view: &mut ViewState, outs: &mut Vec<Out>) {
    let ctx = ui.ctx().clone();
    let t = |k: &str| tr(&ctx, k);
    ui.horizontal(|ui| {
        let names: Vec<String> = model
            .motions()
            .iter()
            .map(|(_, n, _)| n.to_owned())
            .collect();
        let shown = view
            .timeline
            .motion
            .clone()
            .unwrap_or_else(|| t("timeline-pick"));
        egui::ComboBox::from_id_salt("timeline-motion")
            .selected_text(shown)
            .show_ui(ui, |ui| {
                for n in &names {
                    let on = view.timeline.motion.as_deref() == Some(n.as_str());
                    if ui.selectable_label(on, n).clicked() && !on {
                        view.timeline.select_motion(Some(n.clone()));
                    }
                }
            })
            .response
            .accessible_name(t("timeline-pick"));
        if icon_button(ui, Icon::Plus, &t("timeline-new"), Variant::Secondary).clicked() {
            let name = unique_motion_name(model);
            outs.push(Out::Command(
                Command::AddMotion {
                    name: name.clone(),
                    duration: 2.0,
                    fps: 30.0,
                    looped: false,
                },
                format!("motion_add: {name}"),
            ));
            view.timeline.select_motion(Some(name));
        }
        if let Some(name) = view.timeline.motion.clone() {
            let rename_id = ui.make_persistent_id(("timeline-rename", &name));
            let mut draft = ui
                .data(|d| d.get_temp::<String>(rename_id))
                .unwrap_or_else(|| name.clone());
            let r = ui
                .scope(|ui| {
                    ui.set_max_width(110.0);
                    tsukumoe_ui::text_input(ui, &mut draft, &t("timeline-rename"), &name)
                })
                .inner;
            if r.changed() {
                ui.data_mut(|d| d.insert_temp(rename_id, draft.clone()));
            }
            if r.lost_focus() {
                ui.data_mut(|d| d.remove::<String>(rename_id));
                let escaped = ui.input(|i| i.key_pressed(egui::Key::Escape));
                let trimmed = draft.trim();
                if !escaped && !trimmed.is_empty() && trimmed != name {
                    outs.push(Out::Command(
                        Command::RenameMotion {
                            name: name.clone(),
                            new_name: trimmed.to_owned(),
                        },
                        format!("motion_rename: {name}"),
                    ));
                    view.timeline.motion = Some(trimmed.to_owned());
                }
            }
            if icon_button(ui, Icon::Trash, &t("timeline-delete"), Variant::Ghost).clicked() {
                outs.push(Out::Command(
                    Command::RemoveMotion { name: name.clone() },
                    format!("motion_remove: {name}"),
                ));
                view.timeline.select_motion(None);
            }
        }
        if icon_button(ui, Icon::Upload, &t("timeline-import"), Variant::Ghost).clicked() {
            outs.push(Out::Import);
        }
    });
}

fn actions_row(
    ui: &mut Ui,
    model: &Model,
    view: &mut ViewState,
    name: &str,
    motion: &Motion,
    outs: &mut Vec<Out>,
) {
    let ctx = ui.ctx().clone();
    let t = |k: &str| tr(&ctx, k);
    ui.horizontal_wrapped(|ui| {
        let (icon, key) = if view.timeline.playing {
            (Icon::Pause, "timeline-pause")
        } else {
            (Icon::Play, "timeline-play")
        };
        if icon_button(ui, icon, &t(key), Variant::Secondary).clicked() {
            view.timeline.toggle_play(motion.duration);
        }
        if icon_button(ui, Icon::RotateCcw, &t("timeline-rewind"), Variant::Ghost).clicked() {
            view.timeline.seek(0.0);
        }
        let now = format!("{:.2}", view.timeline.time);
        let total = format!("{:.2}", motion.duration);
        ui.label(tr_args(
            &ctx,
            "timeline-time-readout",
            &[
                ("now", Arg::from(now.as_str())),
                ("total", Arg::from(total.as_str())),
            ],
        ));
        // Length, rate, fades and loop: one command per finished edit.
        let mut next = (
            motion.duration,
            motion.fps,
            motion.looped,
            motion.fade_in,
            motion.fade_out,
        );
        let mut changed = false;
        tsukumoe_ui::group_rule(ui);
        tsukumoe_ui::hint(ui, t("timeline-duration"));
        if let Some(v) = number_edit(ui, next.0, 0.0..=3600.0, 0.05, &t("timeline-duration")) {
            next.0 = v;
            changed = true;
        }
        tsukumoe_ui::hint(ui, t("timeline-fps"));
        if let Some(v) = number_edit(ui, next.1, 1.0..=240.0, 0.5, &t("timeline-fps")) {
            next.1 = v;
            changed = true;
        }
        tsukumoe_ui::hint(ui, t("expressions-fade-in"));
        if let Some(v) = number_edit(ui, next.3, 0.0..=60.0, 0.05, &t("expressions-fade-in")) {
            next.3 = v;
            changed = true;
        }
        tsukumoe_ui::hint(ui, t("expressions-fade-out"));
        if let Some(v) = number_edit(ui, next.4, 0.0..=60.0, 0.05, &t("expressions-fade-out")) {
            next.4 = v;
            changed = true;
        }
        changed |= checkbox(ui, &mut next.2, &t("timeline-loop")).changed();
        if changed {
            outs.push(Out::Command(
                Command::SetMotionTiming {
                    name: name.to_owned(),
                    duration: next.0,
                    fps: next.1,
                    looped: next.2,
                    fade_in: next.3,
                    fade_out: next.4,
                },
                format!("motion_timing: {name}"),
            ));
        }
        if let Some(ci) = view.timeline.curve.filter(|&i| i < motion.curves.len()) {
            tsukumoe_ui::group_rule(ui);
            let curve = &motion.curves[ci];
            let mut fi = curve.fade_in.unwrap_or(0.0);
            let mut fo = curve.fade_out.unwrap_or(0.0);
            let mut fade_changed = false;
            tsukumoe_ui::hint(ui, t("timeline-curve-fade-in"));
            if let Some(v) = number_edit(ui, fi, 0.0..=60.0, 0.05, &t("timeline-curve-fade-in")) {
                fi = v;
                fade_changed = true;
            }
            tsukumoe_ui::hint(ui, t("timeline-curve-fade-out"));
            if let Some(v) = number_edit(ui, fo, 0.0..=60.0, 0.05, &t("timeline-curve-fade-out")) {
                fo = v;
                fade_changed = true;
            }
            if fade_changed {
                outs.push(Out::Command(
                    Command::SetMotionCurveFade {
                        motion: name.to_owned(),
                        curve: ci,
                        fade_in: (fi > 0.0).then_some(fi),
                        fade_out: (fo > 0.0).then_some(fo),
                    },
                    format!("motion_curve_fade: {name}"),
                ));
            }
            if icon_button(ui, Icon::Trash, &t("timeline-remove-curve"), Variant::Ghost).clicked() {
                outs.push(Out::Command(
                    Command::RemoveMotionCurve {
                        motion: name.to_owned(),
                        curve: ci,
                    },
                    format!("motion_remove_curve: {name}"),
                ));
                view.timeline.curve = None;
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        let focus = view
            .param_focus
            .clone()
            .filter(|f| model.parameters().find(f).is_some());
        let param = focus.as_deref().and_then(|f| {
            let id = model.parameters().find(f)?;
            Some((f, model.parameters().get(id)?))
        });
        let part = match view.selection() {
            Some(crate::view::Selection::Part(p)) => model
                .parts()
                .find(p)
                .and_then(|id| Some((p.as_str(), id, model.parts().get(id)?))),
            _ => None,
        };
        let target_info = if let Some((p_name, id, part_def)) = part {
            let has = motion
                .curves
                .iter()
                .any(|c| c.target == CurveTarget::PartOpacity(id));
            let val = view
                .part_opacities()
                .find(|(n, _)| *n == p_name)
                .map_or(part_def.opacity, |(_, v)| v);
            Some((
                MotionTarget::PartOpacity {
                    name: p_name.to_owned(),
                },
                p_name.to_owned(),
                val,
                has,
            ))
        } else if let Some((f, p)) = param {
            let id = model.parameters().find(f).expect("checked");
            let has = motion
                .curves
                .iter()
                .any(|c| c.target == CurveTarget::Parameter(id));
            Some((
                MotionTarget::Parameter { name: f.to_owned() },
                f.to_owned(),
                view.param(f, p),
                has,
            ))
        } else {
            None
        };
        let can_add = target_info.as_ref().is_some_and(|(_, _, _, has)| !has);
        ui.add_enabled_ui(can_add, |ui| {
            if button(ui, &t("timeline-add-curve"), Variant::Secondary).clicked()
                && let Some((target, label, _, _)) = &target_info
            {
                outs.push(Out::Command(
                    Command::AddMotionCurve {
                        motion: name.to_owned(),
                        target: target.clone(),
                    },
                    format!("motion_curve_add: {label}"),
                ));
            }
        });
        ui.add_enabled_ui(target_info.is_some(), |ui| {
            if button(ui, &t("timeline-key-here"), Variant::Secondary).clicked()
                && let Some((target, label, value, _)) = &target_info
            {
                match key_here(model, name, target, view.timeline.time, *value) {
                    Ok(command) => outs.push(Out::Command(command, format!("motion_key: {label}"))),
                    Err(key) => outs.push(Out::Error(key)),
                }
            }
        });
        let selected = view.timeline.curve.zip(view.timeline.key);
        let delete_key = !ui.ctx().text_edit_focused()
            && ui.rect_contains_pointer(ui.max_rect())
            && ui.input_mut(|i| {
                i.consume_key(egui::Modifiers::NONE, egui::Key::Delete)
                    || i.consume_key(egui::Modifiers::NONE, egui::Key::Backspace)
            });
        ui.add_enabled_ui(selected.is_some(), |ui| {
            if (button(ui, &t("timeline-key-delete"), Variant::Secondary).clicked() || delete_key)
                && let Some((ci, ki)) = selected
                && let Some(curve) = motion.curves.get(ci)
            {
                let mut curve = curve.clone();
                let mut to_remove = if view.timeline.picked.len() > 1 {
                    view.timeline.picked.clone()
                } else {
                    vec![ki]
                };
                to_remove.sort_unstable();
                to_remove.dedup();
                to_remove.reverse();
                let mut ok = true;
                for idx in to_remove {
                    if curve.remove_key(idx).is_err() {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    outs.push(Out::Command(
                        set_curve(name, ci, &curve),
                        format!("motion_key_remove: {name}"),
                    ));
                    view.timeline.key = None;
                    view.timeline.picked.clear();
                } else {
                    outs.push(Out::Error("timeline-error-last-key"));
                }
            }
        });
    });
}

fn lane_color(theme: &Theme, selected: bool) -> Color32 {
    if selected {
        theme.colors.accent
    } else {
        theme.colors.text_muted
    }
}

fn body(
    ui: &mut Ui,
    model: &Model,
    view: &mut ViewState,
    name: &str,
    motion: &Motion,
    outs: &mut Vec<Out>,
) {
    let theme = Theme::get(ui.ctx());
    let curves: Vec<Curve> = motion
        .curves
        .iter()
        .enumerate()
        .map(|(i, c)| match &view.timeline.work {
            Some((w, curve)) if *w == i => curve.clone(),
            _ => c.clone(),
        })
        .collect();
    let height = (RULER_HEIGHT + LANE_HEIGHT * curves.len() as f32).max(RULER_HEIGHT + LANE_HEIGHT);
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .id_salt("timeline-scroll")
        .show(ui, |ui| {
            let width = ui.available_width();
            let (rect, response) = ui.allocate_exact_size(
                vec2(width, height.max(ui.available_height())),
                Sense::click_and_drag(),
            );
            let track = Rect::from_min_max(pos2(rect.left() + LABEL_WIDTH, rect.top()), rect.max);
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 0.0, theme.colors.surface);
            // Ruler: a tick per second, finer when zoomed in.
            let step = if view.timeline.zoom >= 400.0 {
                0.1
            } else if view.timeline.zoom >= 60.0 {
                1.0
            } else {
                5.0
            };
            let (t0, t1) = (
                view.timeline.time_at(0.0).max(0.0),
                view.timeline.time_at(track.width()),
            );
            let mut tick = (t0 / step).floor() * step;
            while tick <= t1 {
                let x = track.left() + view.timeline.x_of(tick);
                if x >= track.left() {
                    painter.line_segment(
                        [
                            pos2(x, rect.top() + RULER_HEIGHT - 6.0),
                            pos2(x, rect.top() + RULER_HEIGHT),
                        ],
                        Stroke::new(1.0, theme.colors.border_strong),
                    );
                    painter.text(
                        pos2(x + 3.0, rect.top() + 2.0),
                        egui::Align2::LEFT_TOP,
                        format!("{tick:.1}"),
                        egui::FontId::proportional(10.0),
                        theme.colors.text_muted,
                    );
                }
                tick += step;
            }
            // The motion's length and shaded region past the end.
            let end_x = track.left() + view.timeline.x_of(motion.duration);
            if end_x < track.right() {
                let past = Rect::from_min_max(pos2(end_x.max(track.left()), rect.top()), rect.max);
                painter.rect_filled(past, 0.0, theme.colors.background.gamma_multiply(0.45));
            }
            if end_x >= track.left() && end_x <= track.right() {
                painter.line_segment(
                    [pos2(end_x, rect.top()), pos2(end_x, rect.bottom())],
                    Stroke::new(1.5, theme.colors.border_strong),
                );
            }
            // Lanes.
            let lane_rect = |i: usize| {
                let top = rect.top() + RULER_HEIGHT + LANE_HEIGHT * i as f32;
                Rect::from_min_size(pos2(track.left(), top), vec2(track.width(), LANE_HEIGHT))
            };
            let mut label_click = None;
            for (i, curve) in curves.iter().enumerate() {
                let lane = lane_rect(i);
                let on = view.timeline.curve == Some(i);
                let label = Rect::from_min_size(
                    pos2(rect.left(), lane.top()),
                    vec2(LABEL_WIDTH, LANE_HEIGHT),
                );
                if on {
                    painter.rect_filled(lane.union(label), 0.0, theme.colors.control);
                }
                ui.painter_at(label.shrink2(vec2(4.0, 0.0))).text(
                    pos2(label.left() + 8.0, label.center().y),
                    egui::Align2::LEFT_CENTER,
                    target_name(model, curve.target),
                    egui::FontId::proportional(12.0),
                    theme.colors.text,
                );
                painter.line_segment(
                    [lane.left_bottom(), lane.right_bottom()],
                    Stroke::new(1.0, theme.colors.border),
                );
                draw_curve(&painter, &theme, model, view, curve, lane, on);
                for k in 0..curve.key_count() {
                    let [kt, _] = curve.key(k).expect("in range");
                    let x = lane.left() + view.timeline.x_of(kt);
                    if x < lane.left() - KEY_RADIUS || x > lane.right() + KEY_RADIUS {
                        continue;
                    }
                    let picked = on && view.timeline.key == Some(k);
                    painter.add(Shape::circle_filled(
                        pos2(x, lane.center().y),
                        KEY_RADIUS,
                        if picked {
                            theme.colors.accent
                        } else {
                            theme.colors.text
                        },
                    ));
                }
                if let Some(p) = response.interact_pointer_pos()
                    && response.clicked()
                    && p.x < track.left()
                    && label.contains(p)
                {
                    label_click = Some(i);
                }
            }
            // The playhead.
            let px = track.left() + view.timeline.x_of(view.timeline.time);
            if px >= track.left() && px <= track.right() {
                painter.line_segment(
                    [pos2(px, rect.top()), pos2(px, rect.bottom())],
                    Stroke::new(1.5, theme.colors.accent),
                );
            }
            if let Some(i) = label_click {
                view.timeline.curve = Some(i);
                view.timeline.key = None;
                if let CurveTarget::Parameter(_) = curves[i].target {
                    view.param_focus = Some(target_name(model, curves[i].target));
                }
            }
            pointer(view, name, &curves, &response, track, rect, outs);
            wheel(ui, view, &response, track);
        });
}

/// A faint outline of the curve, scaled to the parameter's range.
fn draw_curve(
    painter: &egui::Painter,
    theme: &Theme,
    model: &Model,
    view: &ViewState,
    curve: &Curve,
    lane: Rect,
    selected: bool,
) {
    let (lo, hi) = match curve.target {
        CurveTarget::Parameter(id) => model
            .parameters()
            .get(id)
            .map_or((0.0, 1.0), |p| (p.min, p.max)),
        CurveTarget::PartOpacity(_) => (0.0, 1.0),
    };
    let span = (hi - lo).max(f32::EPSILON);
    let mut points: Vec<Pos2> = Vec::new();
    let mut x = lane.left();
    while x <= lane.right() {
        let v = curve.value_at(view.timeline.time_at(x - lane.left()));
        let y = lane.bottom() - 3.0 - ((v - lo) / span).clamp(0.0, 1.0) * (LANE_HEIGHT - 6.0);
        points.push(pos2(x, y));
        x += 3.0;
    }
    painter.add(Shape::line(
        points,
        Stroke::new(1.0, lane_color(theme, selected)),
    ));
}

/// Press, drag and double click on the track: scrub, move a key, add a key.
fn pointer(
    view: &mut ViewState,
    name: &str,
    curves: &[Curve],
    response: &egui::Response,
    track: Rect,
    rect: Rect,
    outs: &mut Vec<Out>,
) {
    let st = &mut view.timeline;
    let Some(p) = response.interact_pointer_pos() else {
        return;
    };
    let lane_of = |y: f32| {
        let i = ((y - rect.top() - RULER_HEIGHT) / LANE_HEIGHT).floor();
        (i >= 0.0 && (i as usize) < curves.len()).then_some(i as usize)
    };
    let (zoom, scroll) = (st.zoom, st.scroll);
    let hit_key = |pt: Pos2| {
        lane_of(pt.y).and_then(|i| {
            let lane_y = rect.top() + RULER_HEIGHT + LANE_HEIGHT * (i as f32 + 0.5);
            (0..curves[i].key_count())
                .find(|&k| {
                    let t = curves[i].key(k).expect("in range")[0];
                    let x = track.left() + (t - scroll) * zoom;
                    (x - pt.x).abs() <= KEY_HIT && (lane_y - pt.y).abs() <= LANE_HEIGHT / 2.0
                })
                .map(|k| (i, k))
        })
    };
    if response.dragged_by(egui::PointerButton::Middle) {
        let dx = response.drag_delta().x;
        st.scroll = (st.scroll - dx / st.zoom).max(0.0);
        return;
    }
    if response.drag_started_by(egui::PointerButton::Primary) && p.x >= track.left() {
        // A key under the pointer is picked; anything else moves the playhead.
        match hit_key(p) {
            Some((i, k)) => {
                st.curve = Some(i);
                st.key = Some(k);
                st.picked = vec![k];
                st.work = Some((i, curves[i].clone()));
                st.scrubbing = false;
            }
            None => st.scrubbing = true,
        }
    }
    if response.dragged_by(egui::PointerButton::Primary) && p.x >= track.left() - 1.0 {
        let time = st.time_at(p.x - track.left()).max(0.0);
        if st.scrubbing {
            st.seek(time);
            st.playing = false;
        } else if let (Some((_, curve)), Some(k)) = (st.work.as_mut(), st.key) {
            let lo = k
                .checked_sub(1)
                .and_then(|b| curve.key(b))
                .map_or(0.0, |b| b[0] + 1e-4);
            let hi = curve.key(k + 1).map_or(f32::MAX, |a| (a[0] - 1e-4).max(lo));
            let value = curve.key(k).map_or(0.0, |v| v[1]);
            let _ = curve.move_key(k, time.clamp(lo, hi), value);
            st.apply = true;
        }
    }
    if response.drag_stopped_by(egui::PointerButton::Primary) {
        st.scrubbing = false;
    }
    if response.clicked_by(egui::PointerButton::Primary) && p.x >= track.left() {
        if let Some((i, k)) = hit_key(p) {
            st.curve = Some(i);
            st.key = Some(k);
            st.picked = vec![k];
            if let Some([kt, _]) = curves[i].key(k) {
                st.seek(kt);
                st.playing = false;
            }
        } else {
            // A click on the ruler or empty lane moves the playhead and picks a lane.
            let time = st.time_at(p.x - track.left()).max(0.0);
            st.seek(time);
            st.playing = false;
            if let Some(i) = lane_of(p.y) {
                st.curve = Some(i);
                st.key = None;
                st.picked.clear();
            }
        }
    }
    if response.double_clicked()
        && p.x >= track.left()
        && let Some(i) = lane_of(p.y)
    {
        let time = st.time_at(p.x - track.left()).max(0.0);
        let mut curve = curves[i].clone();
        if let Ok(k) = curve.insert_key(time) {
            outs.push(Out::Command(
                set_curve(name, i, &curve),
                format!("motion_key_add: {name}"),
            ));
            st.curve = Some(i);
            st.key = Some(k);
        }
    }
}

/// Ctrl / Cmd and the wheel zoom the time axis; horizontal scroll or Shift + wheel scrolls it.
pub(super) fn wheel(ui: &Ui, view: &mut ViewState, response: &egui::Response, track: Rect) {
    if !response.hovered() {
        return;
    }
    let (zoom, scroll, shift) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta, i.modifiers.shift));
    let st = &mut view.timeline;
    if (zoom - 1.0).abs() > f32::EPSILON
        && let Some(p) = response.hover_pos()
    {
        let anchor = st.time_at(p.x - track.left());
        st.zoom = (st.zoom * zoom).clamp(ZOOM_RANGE.0, ZOOM_RANGE.1);
        st.scroll = anchor - (p.x - track.left()) / st.zoom;
    } else if scroll.x != 0.0 {
        st.scroll -= scroll.x / st.zoom;
    } else if shift && scroll.y != 0.0 {
        st.scroll -= scroll.y / st.zoom;
    }
    st.scroll = st.scroll.max(0.0);
}

/// Time and value of the picked key as fields; a change goes into the working
/// copy. Returns `true` while either field is being edited (focused or dragged).
fn key_fields(ui: &mut Ui, view: &mut ViewState, motion: &Motion) -> bool {
    let ctx = ui.ctx().clone();
    let (Some(ci), Some(ki)) = (view.timeline.curve, view.timeline.key) else {
        return false;
    };
    let mut curve = match &view.timeline.work {
        Some((wi, c)) if *wi == ci => c.clone(),
        _ => match motion.curves.get(ci) {
            Some(c) => c.clone(),
            None => return false,
        },
    };
    let Some([mut time, mut value]) = curve.key(ki) else {
        return false;
    };
    let lo = ki
        .checked_sub(1)
        .and_then(|b| curve.key(b))
        .map_or(0.0, |b| b[0]);
    let hi = curve.key(ki + 1).map_or(3600.0, |a| a[0]);
    let before = (time, value);
    let mut active = false;
    ui.horizontal(|ui| {
        ui.label(tr(&ctx, "timeline-time"));
        let r_time = number(ui, &mut time, lo..=hi, 0.01, &tr(&ctx, "timeline-time"));
        ui.label(tr(&ctx, "timeline-value"));
        let r_val = number(
            ui,
            &mut value,
            -1.0e6..=1.0e6,
            0.01,
            &tr(&ctx, "timeline-value"),
        );
        active = r_time.has_focus() || r_time.dragged() || r_val.has_focus() || r_val.dragged();
    });
    if (time, value) != before && curve.move_key(ki, time.clamp(lo, hi), value).is_ok() {
        view.timeline.work = Some((ci, curve));
    }
    active
}

/// Sends the working copy of a curve once the drag and key fields let go,
/// if it differs from the model's.
fn commit_work(
    ui: &mut Ui,
    view: &mut ViewState,
    name: &str,
    motion: &Motion,
    fields_active: bool,
    outs: &mut Vec<Out>,
) {
    if view.timeline.work.is_none() {
        return;
    }
    if ui.input(|i| i.pointer.any_down()) || view.timeline.drag.is_some() || fields_active {
        return;
    }
    let Some((i, curve)) = view.timeline.work.take() else {
        return;
    };
    if motion.curves.get(i) != Some(&curve) {
        outs.push(Out::Command(
            set_curve(name, i, &curve),
            format!("motion_key_move: {name}"),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;
    use tsukumoe_core::playback::Segment;

    fn model() -> Model {
        let mut m = Model::new();
        for c in [
            Command::AddParameter {
                name: "P".into(),
                min: 0.0,
                max: 10.0,
                default: 0.0,
                repeat: false,
            },
            Command::AddMotion {
                name: "M".into(),
                duration: 2.0,
                fps: 30.0,
                looped: false,
            },
            Command::AddMotionCurve {
                motion: "M".into(),
                target: MotionTarget::Parameter { name: "P".into() },
            },
            Command::SetMotionCurve {
                motion: "M".into(),
                curve: 0,
                start: [0.0, 0.0],
                segments: vec![Segment::Linear([2.0, 10.0])],
            },
        ] {
            m.apply(c).unwrap();
        }
        m
    }

    fn motion(m: &Model) -> Motion {
        m.motions()
            .get(m.motions().find("M").unwrap())
            .unwrap()
            .clone()
    }

    #[test]
    fn values_follow_the_playhead() {
        let m = model();
        let values = values_at(&m, &motion(&m), 1.0);
        assert_eq!(values, vec![("P".to_owned(), 5.0)]);
    }

    #[test]
    fn playing_stops_at_the_end_or_wraps() {
        let m = model();
        let mut mo = motion(&m);
        let mut st = State {
            playing: true,
            time: 1.5,
            ..State::default()
        };
        st.advance(&mo, 1.0);
        assert!(!st.playing && st.time == 2.0);
        mo.looped = true;
        st.playing = true;
        st.time = 1.5;
        st.advance(&mo, 1.0);
        assert!(st.playing && (st.time - 0.5).abs() < 1e-6);
    }

    #[test]
    fn toggling_play_pauses_and_restarts_from_the_end() {
        let mut st = State::default();
        st.toggle_play(2.0);
        assert!(st.playing);
        st.toggle_play(2.0);
        assert!(!st.playing);
        st.time = 2.0;
        st.toggle_play(2.0);
        assert!(st.playing && st.time == 0.0);
    }

    #[test]
    fn a_key_at_the_playhead_adds_a_curve_or_edits_the_key() {
        let mut m = model();
        let target = MotionTarget::Parameter { name: "P".into() };
        // Inside the segment: a key splits it, then holds the given value.
        let command = key_here(&m, "M", &target, 1.0, 2.0).unwrap();
        m.apply(command).unwrap();
        let c = &motion(&m).curves[0];
        assert_eq!(c.key_count(), 3);
        assert_eq!(c.key(1), Some([1.0, 2.0]));
        // On the key: its value changes, no key is added.
        let command = key_here(&m, "M", &target, 1.0, 7.0).unwrap();
        m.apply(command).unwrap();
        assert_eq!(motion(&m).curves[0].key(1), Some([1.0, 7.0]));
        assert_eq!(motion(&m).curves[0].key_count(), 3);
        // A parameter without a curve gets one.
        m.apply(Command::AddParameter {
            name: "Q".into(),
            min: 0.0,
            max: 1.0,
            default: 0.0,
            repeat: false,
        })
        .unwrap();
        let q = MotionTarget::Parameter { name: "Q".into() };
        m.apply(key_here(&m, "M", &q, 0.5, 1.0).unwrap()).unwrap();
        assert_eq!(motion(&m).curves.len(), 2);
        assert!(
            key_here(
                &m,
                "M",
                &MotionTarget::Parameter {
                    name: "Nope".into()
                },
                0.0,
                0.0
            )
            .is_err()
        );
    }

    struct Panel {
        model: Model,
        view: ViewState,
        outs: Vec<Out>,
    }

    fn harness(model: Model) -> Harness<'static, Panel> {
        let mut view = ViewState::default();
        view.timeline.select_motion(Some("M".into()));
        Harness::builder()
            .with_size(egui::vec2(700.0, 320.0))
            .build_ui_state(
                |ui, p: &mut Panel| {
                    tsukumoe_ui::init(ui.ctx());
                    tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::En);
                    let outs = show(ui, &p.model, &mut p.view);
                    p.outs.extend(outs);
                },
                Panel {
                    model,
                    view,
                    outs: Vec::new(),
                },
            )
    }

    #[test]
    fn the_new_button_makes_a_motion() {
        let mut h = harness(Model::new());
        h.state_mut().view.timeline.select_motion(None);
        h.run();
        h.get_by_label("Add motion").click();
        h.run();
        let Some(Out::Command(Command::AddMotion { name, .. }, _)) = h.state().outs.last() else {
            panic!("an AddMotion");
        };
        assert_eq!(name, "Motion1");
    }

    #[test]
    fn play_moves_the_playhead_and_the_parameter() {
        let mut h = harness(model());
        h.run();
        h.get_by_label("Play").click();
        h.run_steps(6);
        let st = &h.state().view.timeline;
        assert!(st.time > 0.0, "the playhead moved");
        let p = h.state().model.parameters().find("P").unwrap();
        let value = h
            .state()
            .view
            .param("P", h.state().model.parameters().get(p).unwrap());
        assert!(value > 0.0, "the parameter follows: {value}");
    }

    #[test]
    fn the_end_of_a_motion_that_does_not_loop_stops_playing() {
        let mut h = harness(model());
        h.state_mut().view.timeline.playing = true;
        h.state_mut().view.timeline.time = 1.99;
        h.run();
        h.run();
        assert!(!h.state().view.timeline.playing);
    }

    #[test]
    fn the_curve_editor_switches_the_kind_of_the_picked_segment() {
        let mut h = harness(model());
        h.state_mut().view.timeline.curve = Some(0);
        h.state_mut().view.timeline.key = Some(0);
        h.run();
        h.get_by_label("Bezier").click();
        h.run();
        let Some(Out::Command(Command::SetMotionCurve { segments, .. }, _)) = h.state().outs.last()
        else {
            panic!("a SetMotionCurve, got {}", h.state().outs.len());
        };
        assert!(matches!(segments[0], Segment::Bezier(_)));
        assert_eq!(segments[0].end(), [2.0, 10.0]);
    }

    #[test]
    fn work_commits_even_when_an_unrelated_widget_has_focus() {
        let mut h = harness(model());
        let mut edited = h.state().model.motions().iter().next().unwrap().2.curves[0].clone();
        edited.move_key(1, 1.5, 5.0).unwrap();
        h.state_mut().view.timeline.work = Some((0, edited));
        // Simulate another panel (like Tree) holding keyboard focus.
        h.ctx
            .memory_mut(|m| m.request_focus(egui::Id::unique("unrelated-tree-panel")));
        h.run();
        assert!(
            h.state().view.timeline.work.is_none(),
            "working curve should commit despite unrelated focus"
        );
        assert!(
            matches!(
                h.state().outs.last(),
                Some(Out::Command(Command::SetMotionCurve { .. }, _))
            ),
            "expected SetMotionCurve command"
        );
    }

    #[test]
    fn part_opacity_curves_apply_during_playback() {
        let mut m = model();
        m.apply(Command::AddPart {
            name: "Hair".into(),
            parent: None,
        })
        .unwrap();
        m.apply(Command::AddMotionCurve {
            motion: "M".into(),
            target: MotionTarget::PartOpacity {
                name: "Hair".into(),
            },
        })
        .unwrap();
        m.apply(Command::SetMotionCurve {
            motion: "M".into(),
            curve: 1,
            start: [0.0, 1.0],
            segments: vec![Segment::Linear([2.0, 0.2])],
        })
        .unwrap();
        let mut h = harness(m);
        h.state_mut().view.timeline.seek(1.0);
        h.run();
        let op = h
            .state()
            .view
            .part_opacities()
            .find(|(n, _)| *n == "Hair")
            .map(|(_, v)| v);
        assert!(op.is_some_and(|v| (v - 0.6).abs() < 1e-4), "got {op:?}");
    }
}
