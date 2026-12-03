// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use egui::{
    Color32, CursorIcon, Frame, Margin, Response, Role, ScrollArea, Sense, Stroke, TextStyle, Ui,
    WidgetInfo, vec2,
};

use crate::icons::Icon;
use crate::theme::Theme;

/// A bordered surface.
pub fn panel<R>(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui) -> R) -> R {
    let t = Theme::get(ui.ctx());
    Frame::new()
        .fill(t.colors.surface)
        .stroke(Stroke::new(1.0, t.colors.border))
        .corner_radius(t.metrics.radius)
        .inner_margin(Margin::same(t.metrics.pad as i8))
        .show(ui, add_contents)
        .inner
}

/// A row of tabs; `selected` is the index of the open one. `changed()` is true
/// on the frame it changes.
pub fn tabs(ui: &mut Ui, selected: &mut usize, names: &[&str]) -> Response {
    let t = Theme::get(ui.ctx());
    let m = t.metrics;
    let mut outer = None::<Response>;
    let mut changed = false;
    let row = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (i, name) in names.iter().enumerate() {
            let font = TextStyle::Button.resolve(ui.style());
            let galley =
                ui.painter()
                    .layout_no_wrap((*name).to_owned(), font, Color32::PLACEHOLDER);
            let size = vec2(galley.size().x + 2.0 * m.pad, m.control);
            let (rect, response) = ui.allocate_exact_size(size, Sense::click());
            response
                .widget_info(|| WidgetInfo::selected(Role::Button, true, *selected == i, *name));
            response.clone().on_hover_cursor(CursorIcon::PointingHand);
            if response.clicked() && *selected != i {
                *selected = i;
                changed = true;
            }
            let active = *selected == i;
            let c = &t.colors;
            let color = if active || response.hovered() {
                c.text
            } else {
                c.text_muted
            };
            let painter = ui.painter();
            if response.hovered() && !active {
                painter.rect_filled(rect.shrink2(vec2(2.0, 3.0)), m.radius, c.control_hover);
            }
            let pos = egui::pos2(
                rect.center().x - galley.size().x / 2.0,
                rect.center().y - galley.size().y / 2.0,
            );
            painter.galley(pos, galley, color);
            if active {
                let bar = egui::Rect::from_min_max(
                    egui::pos2(rect.left() + m.gap, rect.bottom() - 2.0),
                    egui::pos2(rect.right() - m.gap, rect.bottom()),
                );
                painter.rect_filled(bar, 1.0, c.accent);
            }
            outer = Some(match outer.take() {
                Some(o) => o.union(response),
                None => response,
            });
        }
    });
    let mut response = outer.unwrap_or(row.response);
    if changed {
        response.mark_changed();
    }
    response
}

/// A full-width row for lists and trees. `clicked()` is true when picked.
pub fn selectable_row(ui: &mut Ui, selected: bool, icon: Option<Icon>, text: &str) -> Response {
    selectable_row_padded(ui, selected, icon, text, 0.0)
}

/// Like [`selectable_row`], reserving `tail_pad` points on the right (for badges or shortcuts).
pub fn selectable_row_padded(
    ui: &mut Ui,
    selected: bool,
    icon: Option<Icon>,
    text: &str,
    tail_pad: f32,
) -> Response {
    let t = Theme::get(ui.ctx());
    let m = t.metrics;
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), m.control), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Button, true, selected, text));
    response.clone().on_hover_cursor(CursorIcon::PointingHand);
    let c = &t.colors;
    let painter = ui.painter();
    if selected {
        let [r, g, b, _] = c.accent.to_array();
        painter.rect_filled(
            rect,
            m.radius,
            Color32::from_rgba_unmultiplied(r, g, b, if t.dark { 60 } else { 40 }),
        );
    } else if response.hovered() {
        painter.rect_filled(rect, m.radius, c.control_hover);
    }
    if response.has_focus() {
        painter.rect_stroke(
            rect,
            m.radius,
            Stroke::new(1.5, c.accent),
            egui::StrokeKind::Inside,
        );
    }
    let mut x = rect.left() + m.pad;
    let color = if selected { c.text } else { c.text_muted };
    if let Some(icon) = icon {
        let at = egui::Rect::from_min_size(
            egui::pos2(x, rect.center().y - m.icon / 2.0),
            vec2(m.icon, m.icon),
        );
        icon.image(color, m.icon).paint_at(ui, at);
        x += m.icon + m.gap + 2.0;
    }
    let font = TextStyle::Body.resolve(ui.style());
    let text_max = (rect.right() - x - m.pad - tail_pad.max(0.0)).max(16.0);
    let mut job = egui::text::LayoutJob::single_section(
        text.to_owned(),
        egui::TextFormat::simple(font, Color32::PLACEHOLDER),
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(text_max);
    let galley = ui.painter().layout_job(job);
    let pos = egui::pos2(x, rect.center().y - galley.size().y / 2.0);
    let color = if response.hovered() || selected {
        c.text
    } else {
        c.text_muted
    };
    ui.painter_at(rect).galley(pos, galley, color);
    response
}

/// A scrolling list of `rows` equal-height rows; only the visible ones are
/// built. `add_row` gets the row index.
pub fn list(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    rows: usize,
    mut add_row: impl FnMut(&mut Ui, usize),
) {
    let height = Theme::get(ui.ctx()).metrics.control;
    ScrollArea::vertical()
        .id_salt(egui::Id::unique(id))
        .auto_shrink(false)
        .show_rows(ui, height, rows, |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for i in range {
                add_row(ui, i);
            }
        });
}

/// A section that opens and closes: a chevron and `title` on a row you click,
/// the contents below while open. The state is kept under `id`; the response is
/// the row's.
pub fn collapsible<R>(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    title: &str,
    default_open: bool,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> (Response, Option<R>) {
    let t = Theme::get(ui.ctx());
    let m = t.metrics;
    let id = ui.make_persistent_id(id);
    let open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(default_open);
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), m.control), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Button, true, open, title));
    response.clone().on_hover_cursor(CursorIcon::PointingHand);
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, m.radius, t.colors.control_hover);
    }
    let icon = if open {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    let at = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 2.0, rect.center().y - m.icon / 2.0),
        vec2(m.icon, m.icon),
    );
    icon.image(t.colors.text_muted, m.icon).paint_at(ui, at);
    ui.painter_at(rect).text(
        egui::pos2(at.right() + m.gap, rect.center().y),
        egui::Align2::LEFT_CENTER,
        title,
        TextStyle::Body.resolve(ui.style()),
        t.colors.text,
    );
    let open = open != response.clicked();
    ui.data_mut(|d| d.insert_temp(id, open));
    let inner = open.then(|| {
        let out = ui
            .indent(id.with("body"), |ui| add_contents(ui))
            .inner;
        ui.add_space(m.gap);
        out
    });
    (response, inner)
}
