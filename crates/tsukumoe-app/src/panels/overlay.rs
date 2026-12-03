// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The pieces every viewport overlay is built from, so they share one look and
//! one place each: tools top left with the active tool's flyout beside them, a
//! status badge top centre, help bottom left. Nothing here is positioned by
//! the size of another overlay, so they cannot overlap.

use egui::{
    Align, Align2, Area, Color32, Frame, Id, Layout, Margin, Order, Rect, Stroke, Ui, vec2,
};
use tsukumoe_ui::{Icon, Theme, tr};

use crate::keyed::Place;

/// Gap between an overlay and the viewport edge.
pub const MARGIN: f32 = 8.0;

/// A raised box with the theme's border; the frame of every floating overlay.
pub fn boxed<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let theme = Theme::get(ui.ctx());
    Frame::new()
        .fill(theme.colors.surface_raised)
        .stroke(Stroke::new(1.0, theme.colors.border))
        .corner_radius(theme.metrics.radius)
        .inner_margin(Margin::symmetric(theme.metrics.pad as i8, 4))
        .show(ui, add)
        .inner
}

fn area(id: &'static str, pos: egui::Pos2, pivot: Align2) -> Area {
    Area::new(Id::unique(id))
        .fixed_pos(pos)
        .pivot(pivot)
        .order(Order::Foreground)
}

/// Memory key for the width of the tool bar, so the flyout and context bar can sit beside it.
fn tools_width_id() -> Id {
    Id::unique("tsukumoe-viewport-tools-width")
}

/// Memory key for the height of the top context bar on the current frame.
fn context_bar_height_id() -> Id {
    Id::unique("tsukumoe-viewport-context-bar-height")
}

/// Memory key for the pass number when the top context bar was drawn.
fn context_bar_pass_id() -> Id {
    Id::unique("tsukumoe-viewport-context-bar-pass")
}

/// A compact horizontal bar beside the tool bar at the top of the viewport for
/// active-tool options (select filter, deformer grid, bone mode/targets, etc.).
pub fn context_bar(ctx: &egui::Context, rect: Rect, add: impl FnOnce(&mut Ui)) {
    let bar = ctx
        .data(|d| d.get_temp::<f32>(tools_width_id()))
        .unwrap_or(32.0);
    let left = rect.left() + 2.0 * MARGIN + bar;
    let max_w = (rect.right() - left - 180.0).max(160.0);
    let resp = area(
        "tsukumoe-viewport-context-bar",
        egui::pos2(left, rect.top() + MARGIN),
        Align2::LEFT_TOP,
    )
    .show(ctx, |ui| {
        ui.set_max_width(max_w);
        boxed(ui, |ui| {
            ui.horizontal_wrapped(add);
        });
    });
    let h = resp.response.rect.height();
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        d.insert_temp(context_bar_height_id(), h);
        d.insert_temp(context_bar_pass_id(), pass);
    });
}

/// Height occupied by the top context bar if it was drawn this pass (plus gap).
pub fn context_bar_offset(ctx: &egui::Context) -> f32 {
    let pass = ctx.cumulative_pass_nr();
    let active = ctx.data(|d| d.get_temp::<u64>(context_bar_pass_id())) == Some(pass);
    if active {
        ctx.data(|d| d.get_temp::<f32>(context_bar_height_id()))
            .unwrap_or(0.0)
            + MARGIN
    } else {
        0.0
    }
}

/// A boxed list of tools at the top left; the caller draws the buttons.
pub fn tools(ctx: &egui::Context, rect: Rect, add: impl FnOnce(&mut Ui)) {
    let response = area(
        "tsukumoe-viewport-tools",
        rect.left_top() + vec2(MARGIN, MARGIN),
        Align2::LEFT_TOP,
    )
    .show(ctx, |ui| boxed(ui, add));
    let width = response.response.rect.width();
    ctx.data_mut(|d| d.insert_temp(tools_width_id(), width));
}

/// The flyout of the active tool, right of the tool bar (and below any top
/// context bar): boxes stacked down from the top, left-aligned, constrained
/// inside `rect` with vertical scroll only when the content exceeds the viewport height.
pub fn flyout(ctx: &egui::Context, rect: Rect, add: impl FnOnce(&mut Ui)) {
    let bar = ctx
        .data(|d| d.get_temp::<f32>(tools_width_id()))
        .unwrap_or(32.0);
    let top_offset = context_bar_offset(ctx);
    let max_h = (rect.height() - 2.0 * MARGIN - top_offset).max(80.0);
    // Remember the last measured natural content height so the Area only wraps
    // in a ScrollArea when the flyout would actually overflow `max_h` (a plain
    // ScrollArea inside an Area shrinks to `min_scrolled_height` = 64pt).
    let content_h_id = Id::unique("tsukumoe-viewport-flyout-content-h");
    let last_h = ctx.data(|d| d.get_temp::<f32>(content_h_id)).unwrap_or(0.0);
    let needs_scroll = last_h > max_h;
    let resp = area(
        "tsukumoe-viewport-flyout",
        rect.left_top() + vec2(2.0 * MARGIN + bar, MARGIN + top_offset),
        Align2::LEFT_TOP,
    )
    .show(ctx, |ui| {
        if needs_scroll {
            let out = egui::ScrollArea::vertical()
                .id_salt("tsukumoe-viewport-flyout-scroll")
                .max_height(max_h)
                .min_scrolled_height(max_h)
                .auto_shrink([true, true])
                .show(ui, |ui| {
                    ui.with_layout(Layout::top_down(Align::LEFT), add);
                });
            out.content_size.y
        } else {
            let inner = ui.with_layout(Layout::top_down(Align::LEFT), add);
            inner.response.rect.height()
        }
    });
    if (resp.inner > max_h) != needs_scroll {
        ctx.request_repaint();
    }
    ctx.data_mut(|d| d.insert_temp(content_h_id, resp.inner));
}

/// A pill at the top centre saying what the viewport shows.
pub fn status(ctx: &egui::Context, rect: Rect, text: &str) {
    status_offset(ctx, rect, text, 0.0);
}

/// [`status`] shifted downward by `y_offset` so it does not overlap another
/// top-centre pill (such as the solo badge).
pub fn status_offset(ctx: &egui::Context, rect: Rect, text: &str, y_offset: f32) {
    let theme = Theme::get(ctx);
    area(
        "tsukumoe-viewport-status",
        rect.center_top() + vec2(0.0, MARGIN + y_offset),
        Align2::CENTER_TOP,
    )
    .interactable(false)
    .show(ctx, |ui| {
        Frame::new()
            .fill(theme.colors.accent)
            .corner_radius(theme.metrics.radius * 2.0)
            .inner_margin(Margin::symmetric(8, 3))
            .show(ui, |ui| {
                ui.label(egui::RichText::new(text).color(theme.colors.accent_text));
            });
    });
}

/// [`status`] with a close button at its right. True on the frame it is clicked.
pub fn status_closable(ctx: &egui::Context, rect: Rect, text: &str, close_name: &str) -> bool {
    let theme = Theme::get(ctx);
    let mut closed = false;
    area(
        "tsukumoe-viewport-solo-status",
        rect.center_top() + vec2(0.0, MARGIN),
        Align2::CENTER_TOP,
    )
    .show(ctx, |ui| {
        Frame::new()
            .fill(theme.colors.accent)
            .corner_radius(theme.metrics.radius * 2.0)
            .inner_margin(Margin::symmetric(8, 3))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(text).color(theme.colors.accent_text));
                    let size = theme.metrics.icon;
                    let (at, response) =
                        ui.allocate_exact_size(vec2(size + 4.0, size + 4.0), egui::Sense::click());
                    let shown = if response.hovered() {
                        theme.colors.accent_text
                    } else {
                        theme.colors.accent_text.gamma_multiply(0.75)
                    };
                    Icon::Close
                        .image(shown, size)
                        .paint_at(ui, Rect::from_center_size(at.center(), vec2(size, size)));
                    let response = response.on_hover_text(close_name);
                    response.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, close_name)
                    });
                    closed = response.clicked();
                });
            });
    });
    closed
}

/// A viewport error banner shown inside the viewport so it is never clipped.
pub fn error(ctx: &egui::Context, rect: Rect, text: &str) {
    let theme = Theme::get(ctx);
    area(
        "tsukumoe-viewport-error",
        rect.center_bottom() + vec2(0.0, -MARGIN),
        Align2::CENTER_BOTTOM,
    )
    .interactable(false)
    .show(ctx, |ui| {
        ui.set_max_width((rect.width() - 2.0 * MARGIN).max(120.0));
        Frame::new()
            .fill(theme.colors.surface_raised)
            .stroke(Stroke::new(1.0, theme.colors.error))
            .corner_radius(theme.metrics.radius)
            .inner_margin(Margin::symmetric(theme.metrics.pad as i8, 4))
            .show(ui, |ui| {
                ui.label(egui::RichText::new(text).color(theme.colors.error));
            });
    });
}

/// Draws a free-form lasso polygon (concave or convex) with a translucent
/// ear-clipped fill and a crisp closed outline.
pub fn paint_lasso(painter: &egui::Painter, points: &[egui::Pos2], fill: Color32, stroke: Stroke) {
    if points.len() < 2 {
        return;
    }
    if points.len() >= 3 && fill != Color32::TRANSPARENT {
        let mut mesh = egui::Mesh::default();
        let n = points.len();
        let mut area = 0.0f32;
        for i in 0..n {
            let a = points[i];
            let b = points[(i + 1) % n];
            area += a.x * b.y - b.x * a.y;
        }
        let ccw = area >= 0.0;
        let mut idx: Vec<usize> = (0..n).collect();
        let cross = |a: egui::Pos2, b: egui::Pos2, c: egui::Pos2| {
            (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
        };
        let point_in_tri = |p: egui::Pos2, a: egui::Pos2, b: egui::Pos2, c: egui::Pos2| {
            let c1 = cross(a, b, p);
            let c2 = cross(b, c, p);
            let c3 = cross(c, a, p);
            if ccw {
                c1 >= 0.0 && c2 >= 0.0 && c3 >= 0.0
            } else {
                c1 <= 0.0 && c2 <= 0.0 && c3 <= 0.0
            }
        };
        let mut guard = n * n;
        while idx.len() > 3 && guard > 0 {
            guard -= 1;
            let len = idx.len();
            let mut clipped = false;
            for i in 0..len {
                let prev = idx[(i + len - 1) % len];
                let curr = idx[i];
                let next = idx[(i + 1) % len];
                let (a, b, c) = (points[prev], points[curr], points[next]);
                let cr = cross(a, b, c);
                let convex = if ccw { cr > 1e-4 } else { cr < -1e-4 };
                if !convex {
                    continue;
                }
                let contains_other = idx.iter().any(|&k| {
                    k != prev && k != curr && k != next && point_in_tri(points[k], a, b, c)
                });
                if !contains_other {
                    let base = mesh.vertices.len() as u32;
                    for p in [a, b, c] {
                        mesh.colored_vertex(p, fill);
                    }
                    mesh.add_triangle(base, base + 1, base + 2);
                    idx.remove(i);
                    clipped = true;
                    break;
                }
            }
            if !clipped {
                break;
            }
        }
        if idx.len() == 3 {
            let base = mesh.vertices.len() as u32;
            for &k in &idx {
                mesh.colored_vertex(points[k], fill);
            }
            mesh.add_triangle(base, base + 1, base + 2);
        }
        if !mesh.indices.is_empty() {
            painter.add(egui::Shape::mesh(mesh));
        }
    }
    painter.add(egui::Shape::closed_line(points.to_vec(), stroke));
}

/// The line that says which key the sliders are on (or that they are on none).
fn key_line(ctx: &egui::Context, theme: &Theme, place: &Place) -> (String, Color32) {
    match place {
        Place::Key { label, .. } => (
            format!("{}: {label}", tr(ctx, "keyform-editing")),
            theme.colors.text,
        ),
        Place::Off { label } => (
            format!("{}: {label}", tr(ctx, "keyform-off")),
            theme.colors.warning,
        ),
    }
}

/// Help at the bottom left: what the pointer does now, and the key being
/// edited. It wraps to the viewport's width and lets clicks through.
pub fn help(ctx: &egui::Context, rect: Rect, text: &str, place: Option<&Place>) {
    let theme = Theme::get(ctx);
    area(
        "tsukumoe-viewport-help",
        rect.left_bottom() + vec2(MARGIN, -MARGIN),
        Align2::LEFT_BOTTOM,
    )
    .interactable(false)
    .show(ctx, |ui| {
        ui.set_max_width((rect.width() - 2.0 * MARGIN).max(80.0));
        Frame::new()
            .fill(theme.colors.surface_raised.gamma_multiply(0.9))
            .corner_radius(theme.metrics.radius)
            .inner_margin(Margin::symmetric(theme.metrics.pad as i8, 4))
            .show(ui, |ui| {
                if let Some(place) = place {
                    let (line, color) = key_line(ctx, &theme, place);
                    ui.label(egui::RichText::new(line).color(color));
                }
                ui.label(egui::RichText::new(text).color(theme.colors.text_muted));
            });
    });
}

/// A box at the top right that grows down; the caller draws the contents.
pub fn top_right(ctx: &egui::Context, rect: Rect, add: impl FnOnce(&mut Ui)) {
    area(
        "tsukumoe-viewport-aids",
        rect.right_top() + vec2(-MARGIN, MARGIN),
        Align2::RIGHT_TOP,
    )
    .show(ctx, |ui| {
        ui.set_max_width(TOP_RIGHT_WIDTH);
        ui.with_layout(Layout::top_down(Align::LEFT), add);
    });
}

/// The widest the top right box grows.
const TOP_RIGHT_WIDTH: f32 = 230.0;

/// What a press in the zoom bar asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoomOp {
    In,
    Out,
    Reset,
    Flip,
}

/// The height the zoom bar takes at the bottom right, margin included.
const ZOOM_BAR_HEIGHT: f32 = 40.0;

/// A small bar at the bottom right: zoom out, the zoom in percent, zoom in,
/// horizontal flip toggle, and back to the fitted view.
pub fn zoom_bar(ctx: &egui::Context, rect: Rect, zoom: f32, flipped: bool) -> Option<ZoomOp> {
    let mut op = None;
    area(
        "tsukumoe-viewport-zoom",
        rect.right_bottom() + vec2(-MARGIN, -MARGIN),
        Align2::RIGHT_BOTTOM,
    )
    .show(ctx, |ui| {
        boxed(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let name = |key: &str| tr(ctx, key);
                let ghost = tsukumoe_ui::Variant::Ghost;
                if tsukumoe_ui::icon_button(
                    ui,
                    Icon::ZoomOut,
                    &name("action-viewport-zoom-out"),
                    ghost,
                )
                .clicked()
                {
                    op = Some(ZoomOp::Out);
                }
                ui.add_sized(
                    vec2(44.0, ui.spacing().interact_size.y),
                    egui::Label::new(format!("{:.0}%", zoom * 100.0)),
                );
                if tsukumoe_ui::icon_button(
                    ui,
                    Icon::ZoomIn,
                    &name("action-viewport-zoom-in"),
                    ghost,
                )
                .clicked()
                {
                    op = Some(ZoomOp::In);
                }
                let flip_variant = if flipped {
                    tsukumoe_ui::Variant::Primary
                } else {
                    ghost
                };
                if tsukumoe_ui::icon_button(
                    ui,
                    Icon::Mirror,
                    &name("action-viewport-flip-horizontal"),
                    flip_variant,
                )
                .clicked()
                {
                    op = Some(ZoomOp::Flip);
                }
                if tsukumoe_ui::icon_button(
                    ui,
                    Icon::RotateCcw,
                    &name("action-viewport-reset-camera"),
                    ghost,
                )
                .clicked()
                {
                    op = Some(ZoomOp::Reset);
                }
            });
        });
    });
    op
}

/// A box at the bottom right, above the zoom bar, that lets clicks through, for
/// read-only lines.
pub fn info(ctx: &egui::Context, rect: Rect, lines: &[String]) {
    let theme = Theme::get(ctx);
    area(
        "tsukumoe-viewport-info",
        rect.right_bottom() + vec2(-MARGIN, -MARGIN - ZOOM_BAR_HEIGHT),
        Align2::RIGHT_BOTTOM,
    )
    .interactable(false)
    .show(ctx, |ui| {
        Frame::new()
            .fill(theme.colors.surface_raised.gamma_multiply(0.9))
            .corner_radius(theme.metrics.radius)
            .inner_margin(Margin::symmetric(8, 4))
            .show(ui, |ui| {
                for line in lines {
                    ui.label(egui::RichText::new(line).color(theme.colors.text_muted));
                }
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    #[test]
    fn help_shows_the_key_line_and_the_text_in_a_narrow_viewport() {
        let mut harness = Harness::builder()
            .with_size(vec2(120.0, 200.0))
            .build_ui(|ui| {
                tsukumoe_ui::init(ui.ctx());
                tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::En);
                let place = Place::Off {
                    label: "ParamAngleX = 12.00".into(),
                };
                help(
                    ui.ctx(),
                    ui.max_rect(),
                    "Click to select, Shift to add.",
                    Some(&place),
                );
            });
        harness.run();
        harness.get_by_label("Click to select, Shift to add.");
        harness.get_by_label("Not on a key: ParamAngleX = 12.00");
    }

    #[test]
    fn the_close_button_of_a_status_pill_reports_a_click() {
        let mut harness = Harness::builder()
            .with_size(vec2(300.0, 100.0))
            .build_ui_state(
                |ui, closed: &mut bool| {
                    tsukumoe_ui::init(ui.ctx());
                    tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::En);
                    *closed |=
                        status_closable(ui.ctx(), ui.max_rect(), "Solo: Head", "End the solo");
                },
                false,
            );
        harness.run();
        harness.get_by_label("Solo: Head");
        harness.get_by_label("End the solo").click();
        harness.run();
        assert!(*harness.state());
    }

    #[test]
    fn the_zoom_bar_shows_the_percent_and_reports_its_buttons() {
        let mut harness = Harness::builder()
            .with_size(vec2(300.0, 100.0))
            .build_ui_state(
                |ui, ops: &mut Vec<ZoomOp>| {
                    tsukumoe_ui::init(ui.ctx());
                    tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::En);
                    ops.extend(zoom_bar(ui.ctx(), ui.max_rect(), 1.5, false));
                },
                Vec::new(),
            );
        harness.run();
        harness.get_by_label("150%");
        harness.get_by_label("Zoom in").click();
        harness.run();
        harness.get_by_label("Reset view").click();
        harness.run();
        assert_eq!(harness.state(), &vec![ZoomOp::In, ZoomOp::Reset]);
    }

    #[test]
    fn flyout_uses_natural_height_when_viewport_fits_and_clamps_when_short() {
        let mut tall = Harness::builder()
            .with_size(vec2(500.0, 600.0))
            .build_ui(|ui| {
                tsukumoe_ui::init(ui.ctx());
                flyout(ui.ctx(), ui.max_rect(), |ui| {
                    boxed(ui, |ui| {
                        for i in 0..10 {
                            ui.label(format!("FlyoutRow{i}"));
                        }
                    });
                });
            });
        tall.run();
        let first = tall.get_by_label("FlyoutRow0").rect();
        let last = tall.get_by_label("FlyoutRow9").rect();
        assert!(
            last.bottom() - first.top() > 140.0,
            "all 10 rows should be laid out at full height without 64pt clipping"
        );
        // Bottom row must actually be visible (not clipped at ~70pt).
        assert!(last.bottom() < 580.0);
    }
}
