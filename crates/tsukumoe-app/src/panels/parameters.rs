// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The parameter list: a name filter and, per parameter, a slider and a
//! number field you can type into or drag. The values are view state, not
//! model data: moving one never creates an undo step.

use egui::{Ui, Vec2};
use tsukumoe_core::command::Command;
use tsukumoe_core::elements::Parameter;
use tsukumoe_core::model::Model;
use tsukumoe_ui::{
    Arg, Icon, Variant, button, icon_button, menu_item_icon, number_or, slider, text_input, tr,
    tr_args,
};

use crate::confirm::Kind;
use crate::mesh_tool::Op;
use crate::param_ops;
use crate::tree_model::matches;
use crate::view::{Selection, ViewState};

/// Names of the parameters matching the filter (name or display name).
pub fn names(model: &Model, filter: &str) -> Vec<String> {
    model
        .parameters()
        .iter()
        .filter(|(_, name, p)| {
            matches(name, filter) || matches(&p.display_name, filter) && !p.display_name.is_empty()
        })
        .map(|(_, name, _)| name.to_owned())
        .collect()
}

const LABEL_WIDTH: f32 = 68.0;
/// The width of the drag handle at the start of a row.
const GRIP_WIDTH: f32 = 16.0;
/// The width of the number field next to a slider or a pad.
const NUMBER_WIDTH: f32 = 64.0;
/// The least widths of a name and a slider; below them a row runs past the panel.
const MIN_LABEL_WIDTH: f32 = 58.0;
const MIN_SLIDER_WIDTH: f32 = 28.0;
/// The width of the link button at the start of a row.
const LINK_WIDTH: f32 = 24.0;
/// The width of the reset button at the end of a row.
const RESET_WIDTH: f32 = 24.0;
/// Below this width a row takes two lines.
const TWO_LINE_BELOW: f32 = 260.0;

/// A slider snaps to a key within this many points.
const SNAP_POINTS: f32 = 6.0;

/// What the panel asks the editor to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    /// A command and its history name.
    Op(Op),
    /// A deletion the editor may ask about first: its kind, the parameter it is about, the op.
    Confirm(Kind, String, Op),
    /// The new list of linked parameter pairs (kept with the project).
    Links(Vec<(String, String)>),
    /// A parameter rename; the editor moves the view state along with it.
    Rename { from: String, to: String },
    /// Something that cannot be done, as a translation key for a toast.
    Error(&'static str),
}

/// Draws a marker at each key over the slider `rect`.
fn paint_keys(ui: &Ui, rect: egui::Rect, keys: &[f32], min: f32, max: f32, value: f32) {
    let theme = tsukumoe_ui::Theme::get(ui.ctx());
    let r = rect.height() / 2.5;
    let span = (max - min).max(1e-6);
    for &k in keys {
        let t = ((k - min) / span).clamp(0.0, 1.0);
        let x = rect.left() + r + t * (rect.width() - 2.0 * r);
        let on = (k - value).abs() <= span * 1e-4;
        let color = if on {
            theme.colors.warning
        } else {
            theme.colors.accent
        };
        let y = rect.bottom() + 1.0;
        let d = if on { 3.0 } else { 2.2 };
        ui.painter().add(egui::Shape::convex_polygon(
            vec![
                egui::pos2(x, y - d),
                egui::pos2(x + d, y),
                egui::pos2(x, y + d),
                egui::pos2(x - d, y),
            ],
            color,
            egui::Stroke::NONE,
        ));
    }
}

/// The width of the settings dialog of a parameter.
const SETTINGS_WIDTH: f32 = 380.0;

pub fn show(ui: &mut Ui, model: &Model, view: &mut ViewState) -> Vec<Out> {
    let ctx = ui.ctx().clone();
    let mut outs = Vec::new();
    let selection = view.selected();
    let name = tr(&ctx, "filter-name");
    ui.horizontal(|ui| {
        if icon_button(ui, Icon::Plus, &tr(&ctx, "param-new"), Variant::Secondary).clicked() {
            outs.push(Out::Op(param_ops::create_parameter(model)));
        }
        if button(ui, &tr(&ctx, "parameters-reset"), Variant::Secondary).clicked() {
            view.reset_params();
        }
    });
    text_input(ui, &mut view.param_filter, &name, &name);
    let mut shown = names(model, &view.param_filter);
    let links: Vec<(String, String)> = view
        .param_links
        .iter()
        .filter(|(a, b)| {
            model.parameters().find(a).is_some() && model.parameters().find(b).is_some()
        })
        .cloned()
        .collect();
    // If a filter matches the second parameter of a linked pair, keep the pair
    // visible by including the first parameter (which renders the 2D pad).
    if !view.param_filter.trim().is_empty() {
        for (a, b) in &links {
            if let Some(pos) = shown.iter().position(|n| n == b)
                && !shown.contains(a)
            {
                shown.insert(pos, a.clone());
            }
        }
    }
    let shift = ui.input(|i| i.modifiers.shift);
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .show(ui, |ui| {
            let ctx = &ctx;
            let draw = |ui: &mut Ui, view: &mut ViewState, outs: &mut Vec<Out>, name: &str| {
                if links.iter().any(|(_, b)| b == name) {
                    return;
                }
                // A linked pair is one pad: it is not a drag source or a drop target.
                let rect = if let Some((_, b)) = links.iter().find(|(a, _)| a == name) {
                    link_row(ui, model, view, name, b, &selection, outs);
                    None
                } else {
                    row(ui, model, view, name, &selection, shift, outs)
                };
                if let Some(rect) = rect {
                    drop_on_row(ctx, ui, rect, model, name, outs);
                }
            };
            for (group, rows) in sections(model, &shown) {
                let Some(group) = group else {
                    for name in &rows {
                        draw(ui, view, &mut outs, name);
                    }
                    continue;
                };
                let (header, _) =
                    tsukumoe_ui::collapsible(ui, ("param-group", &group), &group, true, |ui| {
                        for name in &rows {
                            draw(ui, view, &mut outs, name);
                        }
                    });
                drop_on_header(ctx, &header, model, &group, &mut outs);
            }
        });
    // The settings dialog of one parameter (name, range, repeat, delete).
    if let Some(name) = view.param_dialog.clone() {
        let mut open = true;
        let target = model
            .parameters()
            .find(&name)
            .and_then(|id| model.parameters().get(id));
        match target {
            Some(p) => {
                let title = format!("{}: {name}", tr(&ctx, "param-settings"));
                tsukumoe_ui::dialog_sized(
                    &ctx,
                    ("param-settings", &name),
                    &title,
                    SETTINGS_WIDTH,
                    &mut open,
                    |ui| settings_section(ui, model, &name, p, &mut outs),
                );
            }
            None => open = false,
        }
        if !open {
            view.param_dialog = None;
        }
    }
    outs
}

/// The parameters to show, by group: those without one first, then each group
/// in the order it first appears. Rows keep the model order inside a group.
fn sections(model: &Model, shown: &[String]) -> Vec<(Option<String>, Vec<String>)> {
    let mut out: Vec<(Option<String>, Vec<String>)> = vec![(None, Vec::new())];
    for name in shown {
        let group = model
            .parameters()
            .find(name)
            .and_then(|id| model.parameters().get(id))
            .and_then(|p| p.group.clone());
        match out.iter_mut().find(|(g, _)| *g == group) {
            Some((_, rows)) => rows.push(name.clone()),
            None => out.push((group, vec![name.clone()])),
        }
    }
    out.retain(|(g, rows)| g.is_some() || !rows.is_empty());
    out
}

/// One parameter: grip, link button, name, slider, number and reset. Returns the row's rectangle.
fn row(
    ui: &mut Ui,
    model: &Model,
    view: &mut ViewState,
    name: &str,
    selection: &[Selection],
    shift: bool,
    outs: &mut Vec<Out>,
) -> Option<egui::Rect> {
    let m = tsukumoe_ui::Theme::get(ui.ctx()).metrics;
    let id = model.parameters().find(name)?;
    let p = model.parameters().get(id)?;
    let keys = param_ops::primary(model, name, selection).map(|(_, k)| k);
    let mut value = view.param(name, p);
    let mut changed = false;
    let mut interacted = false;
    let bg = ui.painter().add(egui::Shape::Noop);
    let narrow = ui.available_width() < TWO_LINE_BELOW;
    let focused = view.param_focus.as_deref() == Some(name);
    let locked = view.is_param_locked(name);
    let has_selection = !param_ops::elements(selection).is_empty();
    let bound = keys.is_some();
    let row = ui.scope(|ui| {
        if narrow {
            // Name and buttons above, slider and number below, each as wide as the panel allows.
            let gap = ui.spacing().item_spacing.x;
            ui.horizontal(|ui| {
                grip(ui, name);
                let label = (ui.available_width() - m.control - RESET_WIDTH - 2.0 * gap)
                    .max(MIN_LABEL_WIDTH);
                ui.allocate_ui_with_layout(
                    Vec2::new(label, m.control),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.set_min_width(label);
                        name_label(ui, model, view, name, bound, outs);
                    },
                );
                link_button(ui, model, view, name, outs);
                if reset_button(ui, locked || value == p.default) {
                    value = p.default;
                    changed = true;
                    interacted = true;
                }
            });
            ui.add_enabled_ui(!locked, |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(GRIP_WIDTH + gap);
                    let width = (ui.available_width() - NUMBER_WIDTH - gap).max(MIN_SLIDER_WIDTH);
                    let slider_rect = ui
                        .allocate_ui(Vec2::new(width, m.control), |ui| {
                            let r = slider(ui, &mut value, p.min..=p.max, name);
                            interacted |= r.clicked() || r.drag_started() || r.changed();
                            changed |= r.changed();
                            r.rect
                        })
                        .inner;
                    if let Some(keys) = &keys {
                        if changed && !shift {
                            let threshold =
                                (p.max - p.min) * SNAP_POINTS / slider_rect.width().max(1.0);
                            value = param_ops::snap(keys, value, threshold);
                        }
                        paint_keys(ui, slider_rect, keys, p.min, p.max, value);
                    }
                    let speed = f64::from((p.max - p.min).abs()) / 200.0;
                    let nr = number_or(
                        ui,
                        &mut value,
                        p.min..=p.max,
                        speed.max(1e-4),
                        name,
                        Some(p.default),
                    );
                    interacted |= nr.clicked() || nr.drag_started() || nr.gained_focus() || nr.changed();
                    changed |= nr.changed();
                });
            });
        } else {
            ui.horizontal(|ui| {
                grip(ui, name);
                link_button(ui, model, view, name, outs);
                // What follows the slider: the number, the reset button and the gaps before them.
                let after = NUMBER_WIDTH + RESET_WIDTH + 2.0 * ui.spacing().item_spacing.x;
                // The name gives way in a narrow panel, so the slider keeps its least width
                // and the number stays inside.
                let label =
                    (ui.available_width() - after - MIN_SLIDER_WIDTH - ui.spacing().item_spacing.x)
                        .clamp(MIN_LABEL_WIDTH, LABEL_WIDTH);
                ui.allocate_ui_with_layout(
                    Vec2::new(label, m.control),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        // The slider starts at the same x on every row, whatever the name.
                        ui.set_min_width(label);
                        name_label(ui, model, view, name, bound, outs);
                    },
                );
                let width = (ui.available_width() - after).max(MIN_SLIDER_WIDTH);
                ui.add_enabled_ui(!locked, |ui| {
                    let slider_rect = ui
                        .allocate_ui(Vec2::new(width, m.control), |ui| {
                            let r = slider(ui, &mut value, p.min..=p.max, name);
                            interacted |= r.clicked() || r.drag_started() || r.changed();
                            changed |= r.changed();
                            r.rect
                        })
                        .inner;
                    if let Some(keys) = &keys {
                        if changed && !shift {
                            let threshold =
                                (p.max - p.min) * SNAP_POINTS / slider_rect.width().max(1.0);
                            value = param_ops::snap(keys, value, threshold);
                        }
                        paint_keys(ui, slider_rect, keys, p.min, p.max, value);
                    }
                    let speed = f64::from((p.max - p.min).abs()) / 200.0;
                    let nr = number_or(
                        ui,
                        &mut value,
                        p.min..=p.max,
                        speed.max(1e-4),
                        name,
                        Some(p.default),
                    );
                    interacted |= nr.clicked() || nr.drag_started() || nr.gained_focus() || nr.changed();
                    changed |= nr.changed();
                    if reset_button(ui, locked || value == p.default) {
                        value = p.default;
                        changed = true;
                        interacted = true;
                    }
                });
            });
        }
        if interacted {
            view.param_focus = Some(name.to_owned());
        }
        if (focused || interacted) && has_selection {
            inline_key_bar(
                ui,
                model,
                name,
                p,
                &mut value,
                &mut changed,
                keys.as_deref(),
                selection,
                outs,
            );
        }
    });
    highlight(ui, bg, row.response.rect, focused || interacted);
    if changed {
        view.set_param(name, p, value);
    }
    Some(row.response.rect)
}

/// Inline keyframe controls shown under the focused parameter row so the user
/// can bind, step between keys, or add/remove keys without leaving Parameters.
#[allow(clippy::too_many_arguments)]
fn inline_key_bar(
    ui: &mut Ui,
    model: &Model,
    name: &str,
    p: &Parameter,
    value: &mut f32,
    changed: &mut bool,
    keys: Option<&[f32]>,
    selection: &[Selection],
    outs: &mut Vec<Out>,
) {
    let ctx = ui.ctx().clone();
    let t = |k: &str| tr(&ctx, k);
    let range = p.max - p.min;
    let on_key = keys.is_some_and(|k| param_ops::on_key(k, *value, range).is_some());
    ui.horizontal_wrapped(|ui| {
        ui.add_space(GRIP_WIDTH + ui.spacing().item_spacing.x);
        match keys {
            None => {
                if button(ui, &t("param-bind"), Variant::Secondary).clicked() {
                    outs.push(match param_ops::bind(model, name, selection) {
                        Ok(op) => Out::Op(op),
                        Err(e) => Out::Error(e.key()),
                    });
                }
            }
            Some(keys) => {
                if icon_button(ui, Icon::ChevronLeft, &t("param-key-prev"), Variant::Ghost)
                    .clicked()
                    && let Some(k) = param_ops::neighbour(keys, *value, range, -1)
                {
                    *value = k;
                    *changed = true;
                }
                if icon_button(ui, Icon::ChevronRight, &t("param-key-next"), Variant::Ghost)
                    .clicked()
                    && let Some(k) = param_ops::neighbour(keys, *value, range, 1)
                {
                    *value = k;
                    *changed = true;
                }
                ui.add_enabled_ui(!on_key, |ui| {
                    if icon_button(ui, Icon::Plus, &t("param-key-add"), Variant::Secondary)
                        .clicked()
                    {
                        outs.push(match param_ops::add_key(model, name, *value, selection) {
                            Ok(op) => Out::Op(op),
                            Err(e) => Out::Error(e.key()),
                        });
                    }
                });
                ui.add_enabled_ui(on_key, |ui| {
                    if icon_button(ui, Icon::Minus, &t("param-key-remove"), Variant::Ghost)
                        .clicked()
                    {
                        outs.push(
                            match param_ops::remove_key(model, name, *value, selection) {
                                Ok(op) => Out::Confirm(Kind::Key, name.to_owned(), op),
                                Err(e) => Out::Error(e.key()),
                            },
                        );
                    }
                });
                if icon_button(ui, Icon::Unlink, &t("param-unbind"), Variant::Ghost).clicked() {
                    outs.push(match param_ops::unbind(model, name, selection) {
                        Ok(op) => Out::Confirm(Kind::Unbind, name.to_owned(), op),
                        Err(e) => Out::Error(e.key()),
                    });
                }
                if let Some(element) = param_ops::elements(selection).pop() {
                    let mut set_keys = |list: Vec<f32>| {
                        outs.push(Out::Op((
                            Command::SetParameterKeys {
                                parameter: name.to_owned(),
                                element: element.clone(),
                                keys: list,
                            },
                            format!("set_parameter_keys: {name}"),
                        )));
                    };
                    if button(ui, &t("keys-preset-2"), Variant::Ghost).clicked() {
                        set_keys(vec![p.min, p.max]);
                    }
                    if button(ui, &t("keys-preset-3"), Variant::Ghost).clicked() {
                        let mut list = vec![p.min, p.default, p.max];
                        list.sort_by(f32::total_cmp);
                        list.dedup_by(|a, b| (*a - *b).abs() <= 1e-6);
                        set_keys(list);
                    }
                }
                let theme = tsukumoe_ui::Theme::get(&ctx);
                let (glyph, color) = if on_key {
                    ("\u{25c6}", theme.colors.warning)
                } else {
                    ("\u{25c7}", theme.colors.text_muted)
                };
                ui.label(egui::RichText::new(glyph).small().color(color));
            }
        }
    });
}

/// The handle at the start of a row: dragging it carries the parameter's name.
fn grip(ui: &mut Ui, name: &str) {
    let color = tsukumoe_ui::Theme::get(ui.ctx()).colors.text_muted;
    let r = tsukumoe_ui::icon(ui, Icon::Grip, color);
    let r = ui.interact(
        r.rect,
        ui.make_persistent_id(("param-grip", name)),
        egui::Sense::drag(),
    );
    if r.drag_started() {
        egui::DragAndDrop::set_payload(ui.ctx(), name.to_owned());
    }
    r.on_hover_cursor(egui::CursorIcon::Grab);
}

/// The parameter being dragged, taken when the pointer is released over `rect`.
fn dropped(ctx: &egui::Context, rect: egui::Rect) -> Option<String> {
    if !egui::DragAndDrop::has_payload_of_type::<String>(ctx)
        || !ctx.input(|i| i.pointer.any_released())
        || !ctx.pointer_interact_pos().is_some_and(|p| rect.contains(p))
    {
        return None;
    }
    egui::DragAndDrop::take_payload::<String>(ctx).map(|s| (*s).clone())
}

/// A drag over a row shows a line above or below it; the release moves the
/// dragged parameter there.
fn drop_on_row(
    ctx: &egui::Context,
    ui: &Ui,
    rect: egui::Rect,
    model: &Model,
    name: &str,
    outs: &mut Vec<Out>,
) {
    let Some(pos) = ctx.pointer_interact_pos().filter(|p| rect.contains(*p)) else {
        return;
    };
    if !egui::DragAndDrop::has_payload_of_type::<String>(ctx) {
        return;
    }
    let after = pos.y > rect.center().y;
    let y = if after { rect.bottom() } else { rect.top() };
    let color = tsukumoe_ui::Theme::get(ctx).colors.accent;
    ui.painter()
        .hline(rect.x_range(), y, egui::Stroke::new(2.0, color));
    if let Some(dragged) = dropped(ctx, rect) {
        outs.extend(param_ops::move_beside(model, &dragged, name, after).map(Out::Op));
    }
}

/// Dropping on a group header puts the parameter into the group.
fn drop_on_header(
    ctx: &egui::Context,
    header: &egui::Response,
    model: &Model,
    group: &str,
    outs: &mut Vec<Out>,
) {
    if egui::DragAndDrop::has_payload_of_type::<String>(ctx) && header.contains_pointer() {
        let color = tsukumoe_ui::Theme::get(ctx).colors.accent;
        ctx.layer_painter(header.layer_id).rect_stroke(
            header.rect,
            3.0,
            egui::Stroke::new(2.0, color),
            egui::StrokeKind::Inside,
        );
    }
    if let Some(dragged) = dropped(ctx, header.rect) {
        outs.extend(param_ops::move_to_group(model, &dragged, group).map(Out::Op));
    }
}

/// The button that puts a value back to its default; dimmed, and inert, when
/// it is there already. True when it was clicked.
fn reset_button(ui: &mut Ui, at_default: bool) -> bool {
    let name = tr(ui.ctx(), "param-reset");
    ui.add_enabled_ui(!at_default, |ui| {
        icon_button(ui, Icon::RotateCcw, &name, Variant::Ghost).clicked()
    })
    .inner
}

/// A tint behind the row of the parameter the keys panel works on.
fn highlight(ui: &Ui, bg: egui::layers::ShapeIdx, rect: egui::Rect, on: bool) {
    if !on {
        return;
    }
    let theme = tsukumoe_ui::Theme::get(ui.ctx());
    ui.painter().set(
        bg,
        egui::epaint::RectShape::filled(
            rect.expand2(Vec2::new(3.0, 1.0)),
            3.0,
            theme.colors.accent.gamma_multiply(0.22),
        ),
    );
}

/// The link button at the start of a row: for a free parameter it opens a
/// list of the others to link with; for a linked one it unlinks the pair.
fn link_button(ui: &mut Ui, model: &Model, view: &ViewState, name: &str, outs: &mut Vec<Out>) {
    let ctx = ui.ctx().clone();
    let linked = view.param_links.iter().any(|(a, b)| a == name || b == name);
    if linked {
        if icon_button(ui, Icon::Unlink, &tr(&ctx, "param-unlink"), Variant::Ghost).clicked() {
            let mut links = view.param_links.clone();
            links.retain(|(a, b)| a != name && b != name);
            outs.push(Out::Links(links));
        }
        return;
    }
    let r = icon_button(ui, Icon::Link, &tr(&ctx, "param-link"), Variant::Ghost);
    egui::Popup::from_toggle_button_response(&r).show(|ui| {
        let free: Vec<String> = model
            .parameters()
            .iter()
            .map(|(_, n, _)| n.to_owned())
            .filter(|n| n != name && !view.param_links.iter().any(|(a, b)| a == n || b == n))
            .collect();
        egui::ScrollArea::vertical()
            .max_height(220.0)
            .show(ui, |ui| {
                for other in free {
                    if tsukumoe_ui::menu_item(ui, &other, None).clicked() {
                        let mut links = view.param_links.clone();
                        links.push((name.to_owned(), other));
                        outs.push(Out::Links(links));
                        ui.close();
                    }
                }
            });
    });
}

/// The parameter's name: a click focuses it (the keys panel works on it), a
/// double click opens its settings; the menu also links it with another
/// parameter or unlinks it.
fn name_label(
    ui: &mut Ui,
    model: &Model,
    view: &mut ViewState,
    name: &str,
    bound: bool,
    outs: &mut Vec<Out>,
) {
    let ctx = ui.ctx().clone();
    let display = model
        .parameters()
        .find(name)
        .and_then(|id| model.parameters().get(id))
        .map(|p| p.display_name.as_str())
        .filter(|s| !s.is_empty());
    let shown_name = display.unwrap_or(name);
    let hover = match display {
        Some(d) if d != name => format!("{d} ({name})"),
        _ => name.to_owned(),
    };
    let text = if view.param_focus.as_deref() == Some(name) {
        egui::RichText::new(shown_name).strong()
    } else {
        egui::RichText::new(shown_name)
    };
    let theme = tsukumoe_ui::Theme::get(&ctx);
    let locked = view.is_param_locked(name);
    if locked {
        ui.add(Icon::Lock.image(theme.colors.warning, 11.0));
    }
    if bound {
        let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(6.0), egui::Sense::hover());
        ui.painter()
            .circle_filled(dot_rect.center(), 2.5, theme.colors.accent);
    }
    // A long name is cut to the column; the tooltip shows all of it.
    let r = ui
        .add(
            egui::Label::new(text)
                .truncate()
                .sense(egui::Sense::click()),
        )
        .on_hover_text(hover);
    if r.clicked() || r.secondary_clicked() {
        view.param_focus = Some(name.to_owned());
    }
    if r.double_clicked() {
        view.param_dialog = Some(name.to_owned());
    }
    r.context_menu(|ui| {
        if menu_item_icon(ui, Icon::Settings, &tr(&ctx, "param-settings"), None, true).clicked() {
            view.param_dialog = Some(name.to_owned());
            ui.close();
        }
        let locked = view.is_param_locked(name);
        if menu_item_icon(
            ui,
            if locked { Icon::Unlock } else { Icon::Lock },
            &tr(&ctx, if locked { "param-unlock" } else { "param-lock" }),
            None,
            true,
        )
        .clicked()
        {
            view.toggle_param_lock(name);
            ui.close();
        }
        let bound = param_ops::bound_selections(model, name);
        if menu_item_icon(
            ui,
            Icon::BoxSelect,
            &tr(&ctx, "param-select-bound"),
            None,
            !bound.is_empty(),
        )
        .clicked()
        {
            view.select_all(bound);
            ui.close();
        }
        let id = model.parameters().find(name);
        if let Some(p) = id.and_then(|id| model.parameters().get(id)) {
            let value = view.param(name, p);
            let at_default = (value - p.default).abs() < 1e-6;
            if menu_item_icon(
                ui,
                Icon::RotateCcw,
                &tr(&ctx, "param-reset"),
                None,
                !at_default && !locked,
            )
            .clicked()
            {
                view.set_param(name, p, p.default);
                ui.close();
            }
            // Bind and key work on the selection, as the keys panel's buttons do.
            let selection = view.selected();
            let mut op = |ui: &mut Ui,
                          icon: Icon,
                          key: &str,
                          confirm: Option<Kind>,
                          result: Result<Op, param_ops::ParamError>| {
                if menu_item_icon(ui, icon, &tr(&ctx, key), None, true).clicked() {
                    outs.push(match result {
                        Ok(op) => match confirm {
                            Some(kind) => Out::Confirm(kind, name.to_owned(), op),
                            None => Out::Op(op),
                        },
                        Err(e) => Out::Error(e.key()),
                    });
                    ui.close();
                }
            };
            op(
                ui,
                Icon::Link,
                "param-bind",
                None,
                param_ops::bind(model, name, &selection),
            );
            op(
                ui,
                Icon::Unlink,
                "param-unbind",
                Some(Kind::Unbind),
                param_ops::unbind(model, name, &selection),
            );
            op(
                ui,
                Icon::Plus,
                "param-key-add",
                None,
                param_ops::add_key(model, name, value, &selection),
            );
            if menu_item_icon(ui, Icon::Copy, &tr(&ctx, "param-duplicate"), None, true).clicked() {
                outs.extend(param_ops::duplicate(model, name).map(Out::Op));
                ui.close();
            }
            let groups: std::collections::BTreeSet<String> = model
                .parameters()
                .iter()
                .filter_map(|(_, _, p)| p.group.clone())
                .filter(|g| p.group.as_ref() != Some(g))
                .collect();
            if !groups.is_empty() {
                tsukumoe_ui::menu_sub_icon(ui, None, &tr(&ctx, "param-move-to-group"), |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(220.0)
                        .show(ui, |ui| {
                            for group in groups {
                                if tsukumoe_ui::menu_item(ui, &group, None).clicked() {
                                    outs.extend(
                                        param_ops::move_to_group(model, name, &group).map(Out::Op),
                                    );
                                    ui.close();
                                }
                            }
                        });
                });
            }
            ui.separator();
        }
        if tsukumoe_ui::menu_item(ui, &tr(&ctx, "param-keyforms-pick"), None).clicked() {
            view.param_source = Some(name.to_owned());
            ui.close();
        }
        // The source is checked again here: it may have been renamed or deleted.
        let source = view
            .param_source
            .clone()
            .filter(|s| s != name && model.parameters().find(s).is_some());
        if let Some(source) = source {
            let label = tr_args(
                &ctx,
                "param-keyforms-put",
                &[("name", Arg::from(source.as_str()))],
            );
            if tsukumoe_ui::menu_item(ui, &label, None).clicked() {
                outs.push(Out::Op((
                    Command::MoveParameterKeyforms {
                        from: source.clone(),
                        to: name.to_owned(),
                    },
                    format!("param_keyforms: {source} -> {name}"),
                )));
                view.param_source = None;
                ui.close();
            }
        }
        let linked = view.param_links.iter().any(|(a, b)| a == name || b == name);
        if linked {
            if tsukumoe_ui::menu_item_icon(ui, Icon::Unlink, &tr(&ctx, "param-unlink"), None, true)
                .clicked()
            {
                let mut links = view.param_links.clone();
                links.retain(|(a, b)| a != name && b != name);
                outs.push(Out::Links(links));
                ui.close();
            }
        } else {
            let free: Vec<String> = model
                .parameters()
                .iter()
                .map(|(_, n, _)| n.to_owned())
                .filter(|n| {
                    n != name && !view.param_links.iter().any(|(a, b)| a == n || b == n)
                })
                .collect();
            if !free.is_empty() {
                tsukumoe_ui::menu_sub_icon(ui, Icon::Link, &tr(&ctx, "param-link"), |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(220.0)
                        .show(ui, |ui| {
                            for other in free {
                                if tsukumoe_ui::menu_item(ui, &other, None).clicked() {
                                    let mut links = view.param_links.clone();
                                    links.push((name.to_owned(), other));
                                    outs.push(Out::Links(links));
                                    ui.close();
                                }
                            }
                        });
                });
            }
        }
    });
}

/// Keys to draw for `name`: the selected element's, else the range ends and the default.
fn keys_for(model: &Model, name: &str, p: &Parameter, selection: &[Selection]) -> Vec<f32> {
    param_ops::primary(model, name, selection)
        .map(|(_, k)| k)
        .unwrap_or_else(|| {
            let mut k = vec![p.min, p.default, p.max];
            k.sort_by(f32::total_cmp);
            k.dedup();
            k
        })
}

/// Two linked parameters as one pad (the way Live2D shows a pair): white
/// circles at the key combinations of the selected element, a dot at the
/// values, two number fields on the right. Click or drag moves both values,
/// snapping to a circle (Shift: no snap).
fn link_row(
    ui: &mut Ui,
    model: &Model,
    view: &mut ViewState,
    a: &str,
    b: &str,
    selection: &[Selection],
    outs: &mut Vec<Out>,
) {
    let m = tsukumoe_ui::Theme::get(ui.ctx()).metrics;
    let (Some(ia), Some(ib)) = (model.parameters().find(a), model.parameters().find(b)) else {
        return;
    };
    let (Some(pa), Some(pb)) = (model.parameters().get(ia), model.parameters().get(ib)) else {
        return;
    };
    let (xkeys, ykeys) = (
        keys_for(model, a, pa, selection),
        keys_for(model, b, pb, selection),
    );
    let keys_a = param_ops::primary(model, a, selection).map(|(_, k)| k);
    let keys_b = param_ops::primary(model, b, selection).map(|(_, k)| k);
    let (mut va, mut vb) = (view.param(a, pa), view.param(b, pb));
    let (locked_a, locked_b) = (view.is_param_locked(a), view.is_param_locked(b));
    let mut changed = false;
    let shift = ui.input(|i| i.modifiers.shift);
    // The names column covers the grip too, so the pad lines up with the sliders.
    let row = Vec2::new(LABEL_WIDTH + GRIP_WIDTH, m.control);
    let gap = ui.spacing().item_spacing.y;
    let focused = [a, b].contains(&view.param_focus.as_deref().unwrap_or_default());
    let has_selection = !param_ops::elements(selection).is_empty();
    let bg = ui.painter().add(egui::Shape::Noop);
    let whole = ui.scope(|ui| {
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(LINK_WIDTH, 3.0 * m.control + 2.0 * gap),
                egui::Layout::top_down(egui::Align::Center),
                |ui| {
                    ui.add_space(m.control + gap);
                    link_button(ui, model, view, a, outs);
                },
            );
            // The names and the number fields sit at the top and the bottom of the
            // pad, each as high as a slider row.
            ui.vertical(|ui| {
                for (i, (name, bound)) in [(a, keys_a.is_some()), (b, keys_b.is_some())]
                    .into_iter()
                    .enumerate()
                {
                    if i == 1 {
                        ui.add_space(m.control);
                    }
                    ui.allocate_ui_with_layout(
                        row,
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.set_min_width(LABEL_WIDTH + GRIP_WIDTH);
                            name_label(ui, model, view, name, bound, outs);
                        },
                    );
                }
            });
            let width = (ui.available_width()
                - NUMBER_WIDTH
                - RESET_WIDTH
                - 2.0 * ui.spacing().item_spacing.x)
                .max(60.0);
            let (rect, response) = ui.allocate_exact_size(
                Vec2::new(width, 3.0 * m.control + 2.0 * gap),
                egui::Sense::click_and_drag(),
            );
            if (response.clicked() || response.drag_started()) && !focused {
                view.param_focus = Some(a.to_owned());
            }
            let inner = rect.shrink2(Vec2::new(8.0, m.control / 2.0));
            let to_screen = |x: f32, y: f32| {
                egui::pos2(
                    inner.left() + (x - pa.min) / (pa.max - pa.min).max(1e-6) * inner.width(),
                    inner.bottom() - (y - pb.min) / (pb.max - pb.min).max(1e-6) * inner.height(),
                )
            };
            let spots: Vec<(egui::Pos2, f32, f32)> = ykeys
                .iter()
                .flat_map(|&y| xkeys.iter().map(move |&x| (x, y)))
                .map(|(x, y)| (to_screen(x, y), x, y))
                .collect();
            let snap_id = response.id.with("pad-snapped");
            let was_snapped = ui.data(|d| d.get_temp::<(f32, f32)>(snap_id));
            if (!locked_a || !locked_b)
                && (response.clicked() || response.dragged())
                && let Some(pointer) = response.interact_pointer_pos()
            {
                let before = (va, vb);
                if !locked_a {
                    va = pa.min
                        + ((pointer.x - inner.left()) / inner.width()).clamp(0.0, 1.0)
                            * (pa.max - pa.min);
                }
                if !locked_b {
                    vb = pb.min
                        + ((inner.bottom() - pointer.y) / inner.height()).clamp(0.0, 1.0)
                            * (pb.max - pb.min);
                }
                let mut snapped = None;
                if !shift {
                    // Hysteresis: slightly larger hold radius once snapped so the
                    // pointer does not chatter across the snap threshold.
                    let hold = was_snapped.and_then(|(sx, sy)| {
                        spots
                            .iter()
                            .find(|&&(_, x, y)| x == sx && y == sy)
                            .filter(|(pos, ..)| pos.distance(pointer) <= SNAP_POINTS * 1.8)
                            .map(|&(_, x, y)| (x, y))
                    });
                    let picked = hold.or_else(|| {
                        spots
                            .iter()
                            .filter(|(pos, ..)| pos.distance(pointer) <= SNAP_POINTS * 1.2)
                            .min_by(|s, t| s.0.distance(pointer).total_cmp(&t.0.distance(pointer)))
                            .map(|&(_, x, y)| (x, y))
                    });
                    if let Some((x, y)) = picked {
                        if !locked_a {
                            va = x;
                        }
                        if !locked_b {
                            vb = y;
                        }
                        snapped = Some((x, y));
                    }
                }
                ui.data_mut(|d| match snapped {
                    Some(v) => {
                        d.insert_temp(snap_id, v);
                    }
                    None => d.remove::<(f32, f32)>(snap_id),
                });
                if (va, vb) != before {
                    changed = true;
                }
            } else if response.drag_stopped() {
                ui.data_mut(|d| d.remove::<(f32, f32)>(snap_id));
            }
            let theme = tsukumoe_ui::Theme::get(ui.ctx());
            let painter = ui.painter_at(rect);
            painter.rect(
                rect,
                theme.metrics.radius,
                theme.colors.surface,
                egui::Stroke::new(1.0, theme.colors.border_strong),
                egui::StrokeKind::Inside,
            );
            let dotted = egui::Stroke::new(1.0, theme.colors.border_strong.gamma_multiply(0.75));
            for &x in &xkeys {
                painter.line_segment([to_screen(x, pb.max), to_screen(x, pb.min)], dotted);
            }
            for &y in &ykeys {
                painter.line_segment([to_screen(pa.min, y), to_screen(pa.max, y)], dotted);
            }
            for (pos, ..) in &spots {
                painter.circle(
                    *pos,
                    4.0,
                    theme.colors.surface_raised,
                    egui::Stroke::new(1.0, theme.colors.text_muted),
                );
            }
            let now = to_screen(va.clamp(pa.min, pa.max), vb.clamp(pb.min, pb.max));
            painter.circle_filled(now, 4.5, theme.colors.accent);
            ui.vertical(|ui| {
                let speed = |p: &Parameter| (f64::from(p.max - p.min) / 200.0).max(1e-4);
                for (i, (v, p, name, locked)) in [(&mut va, pa, a, locked_a), (&mut vb, pb, b, locked_b)]
                    .into_iter()
                    .enumerate()
                {
                    if i == 1 {
                        ui.add_space(m.control);
                    }
                    ui.allocate_ui_with_layout(
                        Vec2::new(NUMBER_WIDTH, m.control),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.add_enabled_ui(!locked, |ui| {
                                let nr =
                                    number_or(ui, v, p.min..=p.max, speed(p), name, Some(p.default));
                                if nr.clicked()
                                    || nr.drag_started()
                                    || nr.gained_focus()
                                    || nr.changed()
                                {
                                    view.param_focus = Some(name.to_owned());
                                }
                                changed |= nr.changed();
                            });
                        },
                    );
                }
            });
            // One button puts unlocked axes back.
            ui.allocate_ui_with_layout(
                Vec2::new(RESET_WIDTH, 3.0 * m.control + 2.0 * gap),
                egui::Layout::top_down(egui::Align::Center),
                |ui| {
                    ui.add_space(m.control + gap);
                    let reset_disabled =
                        (locked_a || va == pa.default) && (locked_b || vb == pb.default);
                    if reset_button(ui, reset_disabled) {
                        if !locked_a {
                            va = pa.default;
                        }
                        if !locked_b {
                            vb = pb.default;
                        }
                        changed = true;
                    }
                },
            );
        });
        if has_selection {
            if view.param_focus.as_deref() == Some(a) {
                inline_key_bar(
                    ui,
                    model,
                    a,
                    pa,
                    &mut va,
                    &mut changed,
                    keys_a.as_deref(),
                    selection,
                    outs,
                );
            } else if view.param_focus.as_deref() == Some(b) {
                inline_key_bar(
                    ui,
                    model,
                    b,
                    pb,
                    &mut vb,
                    &mut changed,
                    keys_b.as_deref(),
                    selection,
                    outs,
                );
            }
        }
    });
    let focused_now = [a, b].contains(&view.param_focus.as_deref().unwrap_or_default());
    highlight(ui, bg, whole.response.rect, focused_now);
    if changed {
        view.set_param(a, pa, va);
        view.set_param(b, pb, vb);
    }
}

/// The settings of one parameter: its name and range, repeat and delete.
pub(super) fn settings_section(
    ui: &mut Ui,
    model: &Model,
    name: &str,
    p: &Parameter,
    outs: &mut Vec<Out>,
) {
    let ctx = ui.ctx().clone();
    let t = |k: &str| tr(&ctx, k);
    // The name: edited in a buffer, sent when the field is left.
    let buffer_id = ui.make_persistent_id(("param-name", name));
    let mut text: String = ui
        .data_mut(|d| d.get_temp(buffer_id))
        .unwrap_or_else(|| name.to_owned());
    ui.horizontal(|ui| {
        // The delete button first: the name field takes the width that is left.
        if icon_button(ui, Icon::Trash, &t("param-delete"), Variant::Danger).clicked() {
            match param_ops::delete_parameter(model, name) {
                Some(op) => outs.push(Out::Confirm(Kind::Parameter, name.to_owned(), op)),
                None => outs.push(Out::Error("param-err-in-use")),
            }
        }
        let response = text_input(ui, &mut text, &t("param-name"), &t("param-name"));
        if response.lost_focus() {
            let escaped = ui.input(|i| i.key_pressed(egui::Key::Escape));
            if !escaped && text != name && !text.is_empty() {
                outs.push(Out::Rename {
                    from: name.to_owned(),
                    to: text.clone(),
                });
            }
            text = name.to_owned();
        }
    });
    ui.data_mut(|d| d.insert_temp(buffer_id, text));
    // Display name (human-readable label shown alongside the parameter id).
    let disp_id = ui.make_persistent_id(("param-display-name", name));
    let mut disp: String = ui
        .data_mut(|d| d.get_temp(disp_id))
        .unwrap_or_else(|| p.display_name.clone());
    let disp_r = text_input(
        ui,
        &mut disp,
        &t("param-display-name"),
        &t("param-display-name"),
    );
    if disp_r.lost_focus() {
        let escaped = ui.input(|i| i.key_pressed(egui::Key::Escape));
        if !escaped && disp != p.display_name {
            outs.push(Out::Op((
                Command::SetParameterDisplayName {
                    name: name.to_owned(),
                    display_name: disp.clone(),
                },
                format!("param_display_name: {name}"),
            )));
        }
        disp = p.display_name.clone();
    } else if !disp_r.has_focus() {
        disp = p.display_name.clone();
    }
    ui.data_mut(|d| d.insert_temp(disp_id, disp));
    // The group: edited in a buffer like the name; empty takes the parameter out of it.
    let group_id = ui.make_persistent_id(("param-group-name", name));
    let current = p.group.clone().unwrap_or_default();
    let mut group: String = ui
        .data_mut(|d| d.get_temp(group_id))
        .unwrap_or_else(|| current.clone());
    let response = text_input(ui, &mut group, &t("param-group"), &t("param-group"));
    if response.lost_focus() {
        let escaped = ui.input(|i| i.key_pressed(egui::Key::Escape));
        if !escaped && group != current {
            outs.push(Out::Op((
                Command::SetParameterGroup {
                    name: name.to_owned(),
                    group: (!group.is_empty()).then(|| group.clone()),
                },
                format!("param_group: {name}"),
            )));
        }
        group = current;
    } else if !response.has_focus() {
        // Keep the unfocused buffer in sync with Undo/Redo model changes.
        group = current;
    }
    ui.data_mut(|d| d.insert_temp(group_id, group));
    // The range and the default: edited in a buffer, sent when a drag or an entry ends.
    let range_id = ui.make_persistent_id(("param-range", name));
    let mut vals: [f32; 3] = ui
        .data_mut(|d| d.get_temp(range_id))
        .unwrap_or([p.min, p.default, p.max]);
    let mut done = false;
    let mut touched = false;
    let mut repeat = p.repeat;
    // Wraps: in a narrow panel or a longer language the row would run past the edge.
    ui.horizontal_wrapped(|ui| {
        for (i, key) in ["param-min", "param-default", "param-max"]
            .into_iter()
            .enumerate()
        {
            ui.label(t(key));
            let r = ui
                .add(
                    egui::DragValue::new(&mut vals[i])
                        .speed(0.01)
                        .max_decimals(3),
                )
                .accessible_name(t(key));
            touched |= r.changed();
            done |= r.drag_stopped()
                || (r.lost_focus() && !ui.input(|i| i.key_pressed(egui::Key::Escape)));
        }
        if ui.checkbox(&mut repeat, t("param-repeat")).changed() {
            outs.push(Out::Op((
                Command::SetParameterRepeat {
                    name: name.to_owned(),
                    repeat,
                },
                format!("param_repeat: {name}"),
            )));
        }
    });
    if done && vals != [p.min, p.default, p.max] {
        outs.push(Out::Op((
            Command::SetParameterRange {
                name: name.to_owned(),
                min: vals[0],
                max: vals[2],
                default: vals[1],
            },
            format!("param_range: {name}"),
        )));
    }
    ui.data_mut(|d| {
        if done || !touched && vals == [p.min, p.default, p.max] {
            d.remove::<[f32; 3]>(range_id);
        } else {
            d.insert_temp(range_id, vals);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::{NodeT, Queryable};
    use tsukumoe_core::command::Command;

    fn model() -> Model {
        let mut m = Model::new();
        for n in ["ParamAngleX", "ParamAngleY", "ParamEyeOpen"] {
            m.apply(Command::AddParameter {
                name: n.into(),
                min: -1.0,
                max: 1.0,
                default: 0.0,
                repeat: false,
            })
            .unwrap();
        }
        m
    }

    #[test]
    fn the_filter_matches_names_case_insensitively() {
        let m = model();
        assert_eq!(names(&m, "").len(), 3);
        assert_eq!(names(&m, "angle"), ["ParamAngleX", "ParamAngleY"]);
        assert_eq!(names(&m, "EYE"), ["ParamEyeOpen"]);
        assert!(names(&m, "nope").is_empty());
    }

    #[test]
    fn changing_a_value_does_not_touch_the_model_or_history() {
        let m = model();
        let mut view = ViewState::default();
        let id = m.parameters().find("ParamAngleX").unwrap();
        let p = m.parameters().get(id).unwrap();
        view.set_param("ParamAngleX", p, 0.5);
        assert_eq!(view.param("ParamAngleX", p), 0.5);
        assert_eq!(m.history().commands().count(), 3, "only the three adds");
        assert_eq!(p.default, 0.0);
    }

    struct Panel {
        model: Model,
        view: ViewState,
        outs: Vec<Out>,
    }

    fn panel() -> Panel {
        let mut model = model();
        model
            .apply(Command::AddPart {
                name: "Part".into(),
                parent: None,
            })
            .unwrap();
        let pts = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        model
            .apply(Command::AddMesh {
                name: "Skin".into(),
                part: "Part".into(),
                positions: pts.clone(),
                uvs: pts,
                indices: vec![0, 1, 2],
            })
            .unwrap();
        let mut view = ViewState::default();
        view.select_only(Selection::Mesh("Skin".into()));
        view.param_focus = Some("ParamAngleX".into());
        Panel {
            model,
            view,
            outs: Vec::new(),
        }
    }

    fn harness(p: Panel) -> Harness<'static, Panel> {
        harness_in(p, tsukumoe_ui::Language::En)
    }

    fn harness_in(p: Panel, language: tsukumoe_ui::Language) -> Harness<'static, Panel> {
        harness_scaled(p, language, 1.0)
    }

    fn harness_scaled(
        p: Panel,
        language: tsukumoe_ui::Language,
        scale: f32,
    ) -> Harness<'static, Panel> {
        Harness::builder()
            .with_pixels_per_point(scale)
            .with_size(egui::vec2(420.0, 420.0))
            .build_ui_state(
                move |ui, p: &mut Panel| {
                    tsukumoe_ui::init(ui.ctx());
                    tsukumoe_ui::set_language(ui.ctx(), language);
                    let outs = show(ui, &p.model, &mut p.view);
                    p.outs.extend(outs);
                },
                p,
            )
    }

    #[test]
    fn the_settings_window_keeps_its_width_from_frame_to_frame() {
        use egui_kittest::kittest::Queryable;
        let mut p = panel();
        p.view.param_dialog = Some("ParamAngleX".into());
        let mut h = harness(p);
        for _ in 0..3 {
            h.run();
        }
        let width = |h: &Harness<'static, Panel>| {
            h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Name")
                .rect()
                .right()
        };
        let before = width(&h);
        for _ in 0..30 {
            h.step();
        }
        assert!((width(&h) - before).abs() < 0.5, "the window grew");
    }

    #[test]
    fn the_settings_window_keeps_its_width_on_a_high_density_screen() {
        use egui_kittest::kittest::Queryable;
        for scale in [1.5_f32, 2.0, 2.25] {
            let mut p = panel();
            p.view.param_dialog = Some("ParamAngleX".into());
            let mut h = harness_scaled(p, tsukumoe_ui::Language::Ja, scale);
            for _ in 0..3 {
                h.run();
            }
            let width = |h: &Harness<'static, Panel>| {
                h.get_by_role_and_label(egui::accesskit::Role::TextInput, "名前")
                    .rect()
                    .right()
            };
            let before = width(&h);
            for _ in 0..40 {
                h.step();
            }
            assert!(
                (width(&h) - before).abs() < 0.5,
                "grew at {scale}: {before} -> {}",
                width(&h)
            );
        }
    }

    #[test]
    fn the_settings_window_keeps_its_width_in_japanese_too() {
        use egui_kittest::kittest::Queryable;
        let mut p = panel();
        p.view.param_dialog = Some("ParamAngleX".into());
        let mut h = harness_in(p, tsukumoe_ui::Language::Ja);
        for _ in 0..3 {
            h.run();
        }
        let width = |h: &Harness<'static, Panel>| {
            h.get_by_role_and_label(egui::accesskit::Role::TextInput, "名前")
                .rect()
                .right()
        };
        let before = width(&h);
        for _ in 0..30 {
            h.step();
        }
        assert!((width(&h) - before).abs() < 0.5, "the window grew");
    }

    #[test]
    fn the_settings_section_stays_inside_a_narrow_panel() {
        let p = panel();
        let target = p.model.parameters().find("ParamAngleX").unwrap();
        let param = p.model.parameters().get(target).unwrap().clone();
        let right = std::rc::Rc::new(std::cell::Cell::new(0.0_f32));
        let seen = right.clone();
        let edge = std::rc::Rc::new(std::cell::Cell::new(0.0_f32));
        let limit = edge.clone();
        let mut h = Harness::builder()
            .with_size(egui::vec2(260.0, 300.0))
            .build_ui_state(
                move |ui, p: &mut Panel| {
                    tsukumoe_ui::init(ui.ctx());
                    tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::Ja);
                    let mut outs = Vec::new();
                    ui.scope(|ui| {
                        ui.set_max_width(160.0);
                        limit.set(ui.max_rect().right());
                        settings_section(ui, &p.model, "ParamAngleX", &param, &mut outs);
                        seen.set(ui.min_rect().right());
                    });
                },
                p,
            );
        h.run();
        // The last widget of the range row, which is the one that runs out.
        use egui_kittest::kittest::Queryable;
        right.set(
            h.get_by_role(egui::accesskit::Role::CheckBox)
                .rect()
                .right(),
        );
        assert!(
            right.get() <= edge.get() + 0.5,
            "the section ran out to {}",
            right.get()
        );
    }

    #[test]
    fn a_narrow_row_keeps_its_number_and_reset_inside_the_panel() {
        use egui_kittest::kittest::Queryable;
        let mut h = Harness::builder()
            .with_size(egui::vec2(230.0, 300.0))
            .build_ui_state(
                |ui, p: &mut Panel| {
                    tsukumoe_ui::init(ui.ctx());
                    tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::En);
                    let outs = show(ui, &p.model, &mut p.view);
                    p.outs.extend(outs);
                },
                panel(),
            );
        h.run();
        for n in h.get_all_by_role(egui::accesskit::Role::SpinButton) {
            assert!(
                n.rect().right() <= 230.0 - 2.0,
                "a number ends at {}",
                n.rect().right()
            );
        }
    }

    #[test]
    fn the_new_button_sends_an_add_parameter() {
        let mut h = harness(panel());
        h.run();
        h.get_by_label("New parameter").click();
        h.run();
        assert!(matches!(
            h.state().outs.last(),
            Some(Out::Op((Command::AddParameter { .. }, _)))
        ));
    }

    #[test]
    fn the_reset_button_puts_one_parameter_back_and_is_inert_at_the_default() {
        let mut p = panel();
        let id = p.model.parameters().find("ParamAngleX").unwrap();
        let param = p.model.parameters().get(id).unwrap().clone();
        p.view.set_param("ParamAngleX", &param, 0.5);
        let mut h = harness(p);
        h.run();
        let enabled: Vec<_> = h
            .get_all_by_label("Reset to the default")
            .filter(|n| !n.accesskit_node().is_disabled())
            .collect();
        assert_eq!(enabled.len(), 1, "only the moved parameter can be reset");
        enabled[0].click();
        h.run();
        assert_eq!(h.state().view.param("ParamAngleX", &param), param.default);
    }

    #[test]
    fn parameters_are_listed_by_group_with_the_ungrouped_first() {
        let mut m = model();
        let names: Vec<String> = m
            .parameters()
            .iter()
            .map(|(_, n, _)| n.to_owned())
            .collect();
        m.apply(Command::SetParameterGroup {
            name: names[0].clone(),
            group: Some("Head".into()),
        })
        .unwrap();
        let s = sections(&m, &names);
        assert_eq!(s[0].0, None);
        assert_eq!(s[1], (Some("Head".to_owned()), vec![names[0].clone()]));
        assert_eq!(s[0].1, names[1..]);
    }

    #[test]
    fn a_group_shows_as_a_header() {
        use egui_kittest::kittest::Queryable;
        let mut p = panel();
        let first = p.model.parameters().iter().next().unwrap().1.to_owned();
        p.model
            .apply(Command::SetParameterGroup {
                name: first,
                group: Some("Head".into()),
            })
            .unwrap();
        let mut h = harness(p);
        h.run();
        h.get_by_label("Head");
    }
}
