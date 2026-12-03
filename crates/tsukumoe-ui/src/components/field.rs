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
    let start_id = response.id.with("number-start");
    if response.gained_focus() {
        ui.data_mut(|d| d.insert_temp(start_id, *value));
    }
    // The first click already turned the field into a text edit, whose own response
    // may not report the second one, so read the pointer instead. Guard with
    // `is_enabled` and `hovered` so occluded or disabled fields never reset.
    if ui.is_enabled()
        && response.hovered()
        && ui.input(|i| {
            i.pointer
                .button_double_clicked(egui::PointerButton::Primary)
        })
        && let Some(d) = default
    {
        *value = d;
        response.mark_changed();
        response.surrender_focus();
    }
    if (response.has_focus() || response.lost_focus())
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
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
    let draft_id = ui.next_auto_id().with(("number-draft", name));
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
    // Reserve the 1pt border stroke BEFORE `begin()` so `available_width()` accounts
    // for it; mutating `stroke.width` after `begin()` would grow auto-sized containers
    // by +2pt on every frame.
    let mut frame = Frame::new()
        .fill(t.colors.control)
        .stroke(Stroke::new(1.0, Color32::TRANSPARENT))
        .corner_radius(t.metrics.radius)
        .inner_margin(Margin::symmetric(t.metrics.gap as i8 + 2, 0))
        .begin(ui);
    let avail = if ui.is_sizing_pass() {
        frame.content_ui.available_width().min(180.0)
    } else {
        frame.content_ui.available_width()
    };
    let response = frame.content_ui.add_sized(
        Vec2::new(avail.max(24.0), (t.metrics.control - 2.0).max(12.0)),
        TextEdit::singleline(text)
            .hint_text(hint)
            .frame(egui::Frame::NONE)
            .align(egui::Align2::LEFT_CENTER),
    );
    if response.has_focus() {
        frame.frame.stroke.color = t.colors.accent;
    } else if response.hovered() {
        frame.frame.fill = t.colors.control_hover;
    }
    frame.end(ui);
    response.accessible_name(name)
}

/// How many options a drop-down takes before it gets a filter field.
const SEARCH_FROM: usize = 10;

/// A drop-down list. `changed()` is true on the frame the choice changes. A long
/// list has a fixed filter field on top: type to narrow it, Enter takes the first match.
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
    if options.len() > SEARCH_FROM {
        let items: Vec<super::picker::PickerItem<'_, T>> = options
            .iter()
            .map(|(v, label)| super::picker::PickerItem::plain(v.clone(), label))
            .collect();
        return super::picker::picker(ui, id, name, current, value, &items);
    }
    let combo_id = ui.make_persistent_id(id);
    let mut changed = false;
    let mut response = egui::ComboBox::from_id_salt(combo_id)
        .selected_text(current)
        .truncate()
        .show_ui(ui, |ui| {
            for (v, label) in options {
                if ui.selectable_value(value, v.clone(), *label).clicked() {
                    changed = true;
                }
            }
        })
        .response;
    if changed {
        response.mark_changed();
    }
    response.accessible_name(name)
}

/// A color swatch that opens a picker.
pub fn color_picker(ui: &mut Ui, color: &mut Color32, name: &str) -> Response {
    ui.color_edit_button_srgba(color).accessible_name(name)
}

/// An RGB-only color picker (`[r, g, b]` in `0.0..=1.0`, no alpha slider).
pub fn color_picker_rgb(ui: &mut Ui, rgb: &mut [f32; 3], name: &str) -> Response {
    ui.color_edit_button_rgb(rgb).accessible_name(name)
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

    #[test]
    fn text_input_does_not_grow_an_auto_sized_area_across_frames() {
        let ctx = egui::Context::default();
        let mut text = String::from("hello");
        let mut widths = Vec::new();
        for _ in 0..24 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 800.0),
                )),
                ..Default::default()
            };
            let mut width = 0.0;
            let mut out = ctx.run_ui(input, |ui| {
                egui::Area::new(egui::Id::unique("auto-area")).show(ui.ctx(), |ui| {
                    text_input(ui, &mut text, "Input", "hint");
                    width = ui.min_rect().width();
                });
            });
            out.textures_delta.clear();
            widths.push(width);
        }
        let settled = widths[4];
        for (i, w) in widths.iter().enumerate().skip(4) {
            assert!(
                (w - settled).abs() < 0.5,
                "frame {i}: width {w} grew from {settled} ({widths:?})"
            );
        }
        assert!(settled < 250.0, "auto-sized text_input grew to {settled}");
    }

    #[test]
    fn searchable_select_stays_open_when_clicking_filter_and_isolates_push_id() {
        let names: Vec<String> = (0..14).map(|i| format!("Param {i}")).collect();
        let mut h = Harness::builder()
            .with_size(egui::vec2(500.0, 400.0))
            .build_ui_state(
                move |ui, values: &mut [usize; 2]| {
                    crate::init(ui.ctx());
                    let options: Vec<(usize, &str)> = names
                        .iter()
                        .enumerate()
                        .map(|(i, n)| (i, n.as_str()))
                        .collect();
                    for (idx, val) in values.iter_mut().enumerate() {
                        ui.push_id(idx, |ui| {
                            select(ui, "same-id", &format!("Row {idx}"), val, &options);
                        });
                    }
                },
                [0usize, 1usize],
            );
        h.run();
        h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Row 0")
            .click();
        h.run();
        // Clicking the filter field must not close the popup.
        h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Row 0")
            .click();
        h.run();
        h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Row 0")
            .type_text("11");
        h.run();
        // Row 1 (closed) must not clear Row 0's search query on the next frame.
        h.run();
        assert!(h.query_by_label("Param 2").is_none());
        h.get_by_label("Param 11").click();
        h.run();
        assert_eq!(h.state()[0], 11);
        assert_eq!(h.state()[1], 1);
    }
}
