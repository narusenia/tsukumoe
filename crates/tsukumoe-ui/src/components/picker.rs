// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Searchable single-select and multi-select picker popovers with fixed width,
//! sticky filter input, single scroll area, optional hierarchy indentation, and
//! icons. Designed so opening/typing/scrolling never causes horizontal growth or
//! premature dismissal.

use egui::{
    Align2, Color32, CursorIcon, FontId, Id, Key, Popup, PopupCloseBehavior, Rect, Response, Role,
    Sense, Stroke, Ui, WidgetInfo, pos2, vec2,
};

use crate::icons::Icon;
use crate::lang::tr;
use crate::theme::Theme;

use super::display::hint;
use super::field::text_input;
use super::toggle::checkbox;

/// Default width of a searchable picker popup in points.
pub const PICKER_WIDTH: f32 = 240.0;
const PICKER_MAX_HEIGHT: f32 = 280.0;
const INDENT_STEP: f32 = 12.0;

/// One entry in a searchable picker list.
#[derive(Clone, Debug)]
pub struct PickerItem<'a, T> {
    pub value: T,
    pub label: &'a str,
    /// Optional muted secondary text (e.g. part name) shown after or beside the label.
    pub secondary: Option<&'a str>,
    pub icon: Option<Icon>,
    pub depth: usize,
}

impl<'a, T> PickerItem<'a, T> {
    pub fn plain(value: T, label: &'a str) -> Self {
        Self {
            value,
            label,
            secondary: None,
            icon: None,
            depth: 0,
        }
    }
}

/// Draws a ComboBox-styled trigger button that truncates long text and announces
/// `Role::ComboBox` to screen readers / tests.
pub fn dropdown_button(ui: &mut Ui, label: &str, accessible_name: &str) -> Response {
    let t = Theme::get(ui.ctx());
    let m = t.metrics;
    let width = if ui.is_sizing_pass() {
        140.0_f32.min(ui.available_width())
    } else if ui
        .data(|d| d.get_temp::<bool>(Id::unique("form-row-fill")))
        .unwrap_or(false)
    {
        ui.available_width().max(80.0)
    } else {
        ui.available_width().clamp(80.0, 220.0)
    };
    let (rect, response) = ui.allocate_exact_size(vec2(width, m.control), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::ComboBox, ui.is_enabled(), accessible_name));
    if ui.is_enabled() {
        response.clone().on_hover_cursor(CursorIcon::PointingHand);
    }
    let c = &t.colors;
    let fill = if !ui.is_enabled() {
        c.control
    } else if response.is_pointer_button_down_on() {
        c.control_active
    } else if response.hovered() {
        c.control_hover
    } else {
        c.control
    };
    let border = if response.has_focus() {
        c.accent
    } else {
        c.border
    };
    let painter = ui.painter();
    painter.rect(
        rect,
        m.radius,
        fill,
        Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );
    let chevron_size = (m.icon - 2.0).max(10.0);
    let chevron_rect = Rect::from_center_size(
        pos2(rect.right() - m.pad - chevron_size / 2.0, rect.center().y),
        vec2(chevron_size, chevron_size),
    );
    let text_color = if ui.is_enabled() { c.text } else { c.disabled };
    Icon::ChevronDown
        .image(c.text_muted, chevron_size)
        .paint_at(ui, chevron_rect);

    let text_clip = Rect::from_min_max(
        pos2(rect.left() + m.gap + 2.0, rect.top()),
        pos2((chevron_rect.left() - 4.0).max(rect.left() + m.gap + 2.0), rect.bottom()),
    );
    let font = egui::TextStyle::Body.resolve(ui.style());
    let mut job = egui::text::LayoutJob::single_section(
        label.to_owned(),
        egui::TextFormat {
            font_id: font,
            color: text_color,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('\u{2026}'),
        max_width: text_clip.width().max(1.0),
    };
    let galley = ui.painter().layout_job(job);
    let truncated = galley.rect.width() + 1.0 >= text_clip.width() && !label.is_empty();
    ui.painter_at(text_clip).galley(
        pos2(text_clip.left(), text_clip.center().y - galley.size().y / 2.0),
        galley,
        text_color,
    );
    if truncated {
        response.clone().on_hover_text(label);
    }
    response
}

/// Draws a single-selection searchable list inside an already-open popup or menu.
/// Returns `Some(chosen)` on click or Enter; automatically resets the filter on close.
pub fn single_picker_body<T: PartialEq + Clone>(
    ui: &mut Ui,
    state_id: Id,
    search_name: &str,
    current: Option<&T>,
    items: &[PickerItem<'_, T>],
    width: f32,
) -> Option<T> {
    let ctx = ui.ctx().clone();
    let t = Theme::get(&ctx);
    ui.set_width(width);
    let query_id = state_id.with("query");
    let open_id = state_id.with("open");
    let first = !ui.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    ui.data_mut(|d| d.insert_temp(open_id, true));
    let mut query = ui
        .data(|d| d.get_temp::<String>(query_id))
        .unwrap_or_default();
    let filter_hint = tr(&ctx, "filter-name");
    let field = text_input(ui, &mut query, search_name, &filter_hint);
    if first {
        field.request_focus();
    }
    ui.data_mut(|d| d.insert_temp(query_id, query.clone()));
    ui.add_space(4.0);

    let needle = query.trim().to_lowercase();
    let shown: Vec<&PickerItem<'_, T>> = items
        .iter()
        .filter(|it| {
            needle.is_empty()
                || it.label.to_lowercase().contains(&needle)
                || it
                    .secondary
                    .is_some_and(|s| s.to_lowercase().contains(&needle))
        })
        .collect();
    let enter = !needle.is_empty() && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter));
    let mut picked: Option<T> = None;

    egui::ScrollArea::vertical()
        .id_salt(state_id.with("scroll"))
        .max_height(PICKER_MAX_HEIGHT)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            if shown.is_empty() {
                hint(ui, tr(&ctx, "palette-none"));
                return;
            }
            for (i, item) in shown.iter().enumerate() {
                let is_current = current.is_some_and(|c| *c == item.value);
                let row = picker_row(ui, &t, item, is_current);
                if row.clicked() || (enter && i == 0) {
                    picked = Some(item.value.clone());
                }
            }
        });

    if picked.is_some() {
        ui.data_mut(|d| {
            d.remove_temp::<String>(query_id);
            d.remove_temp::<bool>(open_id);
        });
    }
    picked
}

/// Clears cached search state for a picker when its popup is closed.
pub fn clear_picker_state(ui: &Ui, state_id: Id) {
    ui.data_mut(|d| {
        d.remove_temp::<bool>(state_id.with("open"));
        d.remove_temp::<String>(state_id.with("query"));
    });
}

fn picker_row<T>(ui: &mut Ui, t: &Theme, item: &PickerItem<'_, T>, selected: bool) -> Response {
    let m = t.metrics;
    let c = &t.colors;
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), m.control), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Button, true, selected, item.label));
    response.clone().on_hover_cursor(CursorIcon::PointingHand);
    let painter = ui.painter();
    if selected {
        let [r, g, b, _] = c.accent.to_array();
        painter.rect_filled(
            rect,
            m.radius,
            Color32::from_rgba_unmultiplied(r, g, b, if t.dark { 70 } else { 45 }),
        );
    } else if response.hovered() {
        painter.rect_filled(rect, m.radius, c.control_hover);
    }

    let check_size = (m.icon - 2.0).max(10.0);
    let mut x = rect.left() + 6.0;
    let check_rect = Rect::from_center_size(
        pos2(x + check_size / 2.0, rect.center().y),
        vec2(check_size, check_size),
    );
    if selected {
        Icon::Check.image(c.accent, check_size).paint_at(ui, check_rect);
    }
    x += check_size + 4.0 + (item.depth.min(8) as f32) * INDENT_STEP;

    if let Some(icon) = item.icon {
        let icon_rect = Rect::from_center_size(
            pos2(x + m.icon / 2.0, rect.center().y),
            vec2(m.icon, m.icon),
        );
        icon.image(if selected { c.text } else { c.text_muted }, m.icon)
            .paint_at(ui, icon_rect);
        x += m.icon + 4.0;
    }

    let mut right = rect.right() - 6.0;
    if let Some(sec) = item.secondary
        && !sec.is_empty()
    {
        let sec_font = FontId::proportional((m.text - 1.0).max(10.0));
        let sec_galley = ui
            .painter()
            .layout_no_wrap(sec.to_owned(), sec_font, c.text_muted);
        let max_sec = (rect.width() * 0.35).min(sec_galley.size().x);
        if right - max_sec > x + 40.0 {
            let sec_rect = Rect::from_min_max(pos2(right - max_sec, rect.top()), pos2(right, rect.bottom()));
            ui.painter_at(sec_rect).text(
                pos2(sec_rect.right(), sec_rect.center().y),
                Align2::RIGHT_CENTER,
                sec,
                FontId::proportional((m.text - 1.0).max(10.0)),
                c.text_muted,
            );
            right = sec_rect.left() - 6.0;
        }
    }

    let label_clip = Rect::from_min_max(pos2(x, rect.top()), pos2(right.max(x + 1.0), rect.bottom()));
    let text_color = if selected || response.hovered() {
        c.text
    } else {
        c.text_muted
    };
    let mut job = egui::text::LayoutJob::single_section(
        item.label.to_owned(),
        egui::TextFormat {
            font_id: egui::TextStyle::Body.resolve(ui.style()),
            color: text_color,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('\u{2026}'),
        max_width: label_clip.width().max(1.0),
    };
    let galley = ui.painter().layout_job(job);
    ui.painter_at(label_clip).galley(
        pos2(label_clip.left(), label_clip.center().y - galley.size().y / 2.0),
        galley,
        text_color,
    );
    response
}

/// A dropdown button that opens a searchable single-selection picker popover.
/// Returns the trigger button's response (with `changed()` set on selection).
pub fn picker<T: PartialEq + Clone>(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    name: &str,
    current_label: &str,
    value: &mut T,
    items: &[PickerItem<'_, T>],
) -> Response {
    let state_id = ui.make_persistent_id(id);
    let mut response = dropdown_button(ui, current_label, name);
    let popup_w = response.rect.width().max(PICKER_WIDTH);
    let mut ran = false;
    let mut changed = false;
    Popup::from_toggle_button_response(&response)
        .id(state_id.with("popup"))
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ran = true;
            if let Some(chosen) = single_picker_body(ui, state_id, name, Some(value), items, popup_w) {
                if chosen != *value {
                    *value = chosen;
                    changed = true;
                }
                ui.close();
            }
        });
    if !ran {
        clear_picker_state(ui, state_id);
    }
    if changed {
        response.mark_changed();
    }
    response
}

/// A button that opens a searchable multi-selection checkbox picker popover.
/// Stays open while toggling items so multiple entries can be checked/unchecked
/// without reopening. Returns `Some((value, new_checked))` on each toggle.
pub fn multi_picker<T: PartialEq + Clone>(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    button_label: &str,
    accessible_name: &str,
    items: &[PickerItem<'_, T>],
    is_checked: &dyn Fn(&T) -> bool,
) -> Option<(T, bool)> {
    let ctx = ui.ctx().clone();
    let state_id = ui.make_persistent_id(id);
    let response = dropdown_button(ui, button_label, accessible_name);
    let popup_w = response.rect.width().max(PICKER_WIDTH);
    let mut ran = false;
    let mut toggled = None;
    Popup::from_toggle_button_response(&response)
        .id(state_id.with("popup"))
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ran = true;
            ui.set_width(popup_w);
            let query_id = state_id.with("query");
            let open_id = state_id.with("open");
            let first = !ui.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
            ui.data_mut(|d| d.insert_temp(open_id, true));
            let mut query = ui
                .data(|d| d.get_temp::<String>(query_id))
                .unwrap_or_default();
            let filter_hint = tr(&ctx, "filter-name");
            let field = text_input(ui, &mut query, accessible_name, &filter_hint);
            if first {
                field.request_focus();
            }
            ui.data_mut(|d| d.insert_temp(query_id, query.clone()));
            ui.add_space(4.0);

            let needle = query.trim().to_lowercase();
            let shown: Vec<&PickerItem<'_, T>> = items
                .iter()
                .filter(|it| {
                    needle.is_empty()
                        || it.label.to_lowercase().contains(&needle)
                        || it
                            .secondary
                            .is_some_and(|s| s.to_lowercase().contains(&needle))
                })
                .collect();

            egui::ScrollArea::vertical()
                .id_salt(state_id.with("scroll"))
                .max_height(PICKER_MAX_HEIGHT)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    if shown.is_empty() {
                        hint(ui, tr(&ctx, "palette-none"));
                        return;
                    }
                    let t = Theme::get(&ctx);
                    for item in shown {
                        let mut on = is_checked(&item.value);
                        ui.horizontal(|ui| {
                            if item.depth > 0 {
                                ui.add_space((item.depth.min(8) as f32) * INDENT_STEP);
                            }
                            if checkbox(ui, &mut on, item.label).changed() {
                                toggled = Some((item.value.clone(), on));
                            }
                            if let Some(sec) = item.secondary
                                && !sec.is_empty()
                            {
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(sec)
                                                .small()
                                                .color(t.colors.text_muted),
                                        )
                                        .truncate(),
                                    );
                                });
                            }
                        });
                    }
                });
        });
    if !ran {
        clear_picker_state(ui, state_id);
    }
    toggled
}
