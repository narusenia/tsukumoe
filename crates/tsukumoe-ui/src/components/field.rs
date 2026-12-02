// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use std::ops::RangeInclusive;

use egui::{Color32, DragValue, Frame, Id, Margin, Response, Stroke, TextEdit, Ui, Vec2};

use crate::theme::Theme;

/// A horizontal slider over `range`, as wide as the space left. No value text:
/// show it beside the slider, or use [`number`]. `name` is what a screen reader
/// announces.
pub fn slider(ui: &mut Ui, value: &mut f32, range: RangeInclusive<f32>, name: &str) -> Response {
    ui.scope(|ui| {
        ui.spacing_mut().slider_width = ui.available_width().max(24.0);
        // The thumb radius is a fraction of this height, so a short row gives a slim thumb.
        ui.spacing_mut().interact_size.y = 14.0;
        ui.add(
            egui::Slider::new(value, range)
                .show_value(false)
                .trailing_fill(true),
        )
        .accessible_name(name)
    })
    .inner
}

/// A number you can type into or drag. `speed` is the change per point of drag;
/// Shift makes it a tenth. Escape while typing puts back the value the field had
/// when it was entered.
pub fn number(
    ui: &mut Ui,
    value: &mut f32,
    range: RangeInclusive<f32>,
    speed: f64,
    name: &str,
) -> Response {
    number_or(ui, value, range, speed, name, None)
}

/// [`number`] that a double-click puts back to `default`, when there is one.
pub fn number_or(
    ui: &mut Ui,
    value: &mut f32,
    range: RangeInclusive<f32>,
    speed: f64,
    name: &str,
    default: Option<f32>,
) -> Response {
    number_decimals(ui, value, range, speed, name, default, 4)
}

/// [`number_or`] with an explicit maximum decimal precision (0 for integers).
pub fn number_decimals(
    ui: &mut Ui,
    value: &mut f32,
    range: RangeInclusive<f32>,
    speed: f64,
    name: &str,
    default: Option<f32>,
    max_decimals: usize,
) -> Response {
    let m = Theme::get(ui.ctx()).metrics;
    let fine = ui.input(|i| i.modifiers.shift);
    let start_id = ui.make_persistent_id(("number-start", name));
    let width = if ui
        .data(|d| d.get_temp::<bool>(Id::unique("form-row-fill")))
        .unwrap_or(false)
    {
        ui.available_width().clamp(64.0, 160.0)
    } else {
        64.0
    };
    let mut response = ui.add_sized(
        Vec2::new(width, m.control),
        DragValue::new(value)
            .range(range)
            .clamp_existing_to_range(false)
            .speed(if fine { speed * 0.1 } else { speed })
            .max_decimals(max_decimals),
    );
    if response.gained_focus() {
        ui.data_mut(|d| d.insert_temp(start_id, *value));
    }
    // The first click already turned the field into a text edit, whose own response
    // may not report the second one, so read the pointer instead.
    if ui.input(|i| {
        i.pointer
            .button_double_clicked(egui::PointerButton::Primary)
    }) && ui.rect_contains_pointer(response.rect)
        && let Some(d) = default
    {
        *value = d;
        response.mark_changed();
        response.surrender_focus();
    }
    if (response.has_focus() || response.lost_focus())
        && ui.input(|i| i.key_pressed(egui::Key::Escape))
        && let Some(start) = ui.data(|d| d.get_temp::<f32>(start_id))
    {
        *value = start;
        response.mark_changed();
        response.surrender_focus();
    }
    response.accessible_name(name)
}

/// An integer drag field with no decimal places; double-click resets to `default`.
pub fn number_int(
    ui: &mut Ui,
    value: &mut u32,
    range: RangeInclusive<u32>,
    name: &str,
    default: Option<u32>,
) -> Response {
    let mut f = *value as f32;
    let r = number_decimals(
        ui,
        &mut f,
        (*range.start() as f32)..=(*range.end() as f32),
        1.0,
        name,
        default.map(|d| d as f32),
        0,
    );
    *value = f.round().clamp(*range.start() as f32, *range.end() as f32) as u32;
    r
}

/// A live numeric field that reports every change immediately as
/// `Some((Some(new_value), ended))`, and `Some((None, true))` when the drag
/// or text edit finishes without a final delta.
pub fn number_live(
    ui: &mut Ui,
    original: f32,
    range: RangeInclusive<f32>,
    speed: f64,
    name: &str,
    default: Option<f32>,
    max_decimals: usize,
) -> Option<(Option<f32>, bool)> {
    let mut value = original;
    let response = number_decimals(ui, &mut value, range, speed, name, default, max_decimals);
    let ended = response.drag_stopped() || response.lost_focus();
    let changed = response.changed() && value != original;
    (changed || ended).then_some((changed.then_some(value), ended))
}

/// A [`number`] field for a value the caller keeps elsewhere (a model): while
/// it is dragged or typed in, it shows the draft, and gives the finished value
/// once, when the edit ends and the value is not `value`. Escape drops the edit.
pub fn number_edit(
    ui: &mut Ui,
    value: f32,
    range: RangeInclusive<f32>,
    speed: f64,
    name: &str,
) -> Option<f32> {
    let draft_id = ui.make_persistent_id(("number-draft", name));
    let draft = ui.data(|d| d.get_temp::<f32>(draft_id));
    let mut shown = draft.unwrap_or(value);
    let response = number(ui, &mut shown, range, speed, name);
    let ended = response.drag_stopped() || response.lost_focus();
    if ended {
        ui.data_mut(|d| d.remove_temp::<f32>(draft_id));
        return (shown != value).then_some(shown);
    }
    if response.changed() || response.dragged() || response.has_focus() {
        ui.data_mut(|d| d.insert_temp(draft_id, shown));
    } else if draft.is_some() {
        ui.data_mut(|d| d.remove_temp::<f32>(draft_id));
    }
    None
}

/// A single-line text field that fills the width left. `hint` shows while empty;
/// `name` is what a screen reader announces.
pub fn text_input(ui: &mut Ui, text: &mut String, name: &str, hint: &str) -> Response {
    let t = Theme::get(ui.ctx());
    let mut frame = Frame::new()
        .fill(t.colors.control)
        .corner_radius(t.metrics.radius)
        .inner_margin(Margin::symmetric(t.metrics.gap as i8 + 2, 0))
        .begin(ui);
    let response = frame.content_ui.add_sized(
        Vec2::new(frame.content_ui.available_width(), t.metrics.control - 2.0),
        TextEdit::singleline(text)
            .hint_text(hint)
            .frame(egui::Frame::NONE)
            .align(egui::Align2::LEFT_CENTER),
    );
    frame.frame.stroke = Stroke::new(
        1.0,
        if response.has_focus() {
            t.colors.accent
        } else {
            Color32::TRANSPARENT
        },
    );
    if response.hovered() && !response.has_focus() {
        frame.frame.fill = t.colors.control_hover;
    }
    frame.end(ui);
    response.accessible_name(name)
}

/// How many options a drop-down takes before it gets a filter field.
const SEARCH_FROM: usize = 10;

/// A drop-down list. `changed()` is true on the frame the choice changes. A long
/// list has a filter field on top: type to narrow it, Enter takes the first match.
pub fn select<T: PartialEq + Clone>(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    name: &str,
    value: &mut T,
    options: &[(T, &str)],
) -> Response {
    let current = options
        .iter()
        .find(|(v, _)| v == value)
        .map_or("", |(_, name)| *name);
    let combo_id = Id::unique(id);
    let (query_id, open_id) = (combo_id.with("query"), combo_id.with("open"));
    let searchable = options.len() > SEARCH_FROM;
    let mut changed = false;
    let mut ran = false;
    let mut response = egui::ComboBox::from_id_salt(combo_id)
        .selected_text(current)
        .show_ui(ui, |ui| {
            ran = true;
            let mut query = String::new();
            if searchable {
                let first = !ui.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
                ui.data_mut(|d| d.insert_temp(open_id, true));
                query = ui
                    .data(|d| d.get_temp::<String>(query_id))
                    .unwrap_or_default();
                let field = text_input(ui, &mut query, name, name);
                if first {
                    field.request_focus();
                }
                ui.data_mut(|d| d.insert_temp(query_id, query.clone()));
            }
            let needle = query.trim().to_lowercase();
            let shown: Vec<&(T, &str)> = options
                .iter()
                .filter(|(_, n)| needle.is_empty() || n.to_lowercase().contains(&needle))
                .collect();
            let enter =
                searchable && !needle.is_empty() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            egui::ScrollArea::vertical()
                .max_height(280.0)
                .show(ui, |ui| {
                    for (i, (v, label)) in shown.iter().enumerate() {
                        let picked = ui.selectable_value(value, v.clone(), *label).clicked()
                            || (enter && i == 0);
                        if picked {
                            *value = v.clone();
                            changed = true;
                            ui.data_mut(|d| d.remove_temp::<String>(query_id));
                            ui.close();
                        }
                    }
                });
        })
        .response;
    if !ran {
        ui.data_mut(|d| {
            d.remove_temp::<bool>(open_id);
            d.remove_temp::<String>(query_id);
        });
    }
    if changed {
        response.mark_changed();
    }
    response.accessible_name(name)
}

/// A color swatch that opens a picker.
pub fn color_picker(ui: &mut Ui, color: &mut Color32, name: &str) -> Response {
    ui.color_edit_button_srgba(color).accessible_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    #[test]
    fn a_typed_value_comes_back_once_when_the_edit_ends() {
        let mut h = Harness::new_ui_state(
            |ui, got: &mut Vec<f32>| {
                crate::init(ui.ctx());
                if let Some(v) = number_edit(ui, 1.0, 0.0..=100.0, 0.1, "Width") {
                    got.push(v);
                }
            },
            Vec::new(),
        );
        h.run();
        h.get_by_label("Width").click();
        h.run();
        h.get_by_label("Width").type_text("5");
        h.run();
        assert!(h.state().is_empty(), "nothing while typing");
        h.key_press(egui::Key::Enter);
        h.run();
        assert_eq!(h.state().len(), 1);
        assert!(h.state()[0] != 1.0);
        h.run();
        assert_eq!(h.state().len(), 1, "once");
    }

    #[test]
    fn escape_while_typing_puts_back_the_entered_value() {
        let mut h = Harness::new_ui_state(
            |ui, value: &mut f32| {
                crate::init(ui.ctx());
                number(ui, value, 0.0..=1.0, 0.01, "Opacity");
            },
            0.5_f32,
        );
        h.run();
        h.get_by_label("Opacity").click();
        h.run();
        h.get_by_label("Opacity").type_text("0.9");
        h.run();
        h.key_press(egui::Key::Escape);
        h.run();
        assert_eq!(*h.state(), 0.5);
    }

    #[test]
    fn a_long_list_is_narrowed_by_typing_and_enter_takes_the_first_match() {
        let names: Vec<String> = (0..14).map(|i| format!("Item {i}")).collect();
        let mut h = Harness::new_ui_state(
            move |ui, value: &mut usize| {
                crate::init(ui.ctx());
                let options: Vec<(usize, &str)> = names
                    .iter()
                    .enumerate()
                    .map(|(i, n)| (i, n.as_str()))
                    .collect();
                select(ui, "long", "Pick", value, &options);
            },
            0usize,
        );
        h.run();
        h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Pick")
            .click();
        h.run();
        h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Pick")
            .type_text("item 12");
        h.run();
        assert!(h.query_by_label("Item 3").is_none(), "the list is narrowed");
        h.key_press(egui::Key::Enter);
        h.run();
        assert_eq!(*h.state(), 12);
    }
}
