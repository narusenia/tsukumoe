// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! What the deformer tool draws over the viewport: the grid and handles of
//! the deformer being edited, its parents and child deformers in other
//! colours, the selected control points and the drag box, and the small
//! options box for new warps. It only reads the tool and the shapes; the
//! pointer handling is in the viewport.

use egui::{Painter, Pos2, Rect, Shape as Draw, Stroke, StrokeKind, pos2, vec2};
use tsukumoe_ui::Theme;

use crate::deformer_tool::{DeformerTool, Handle, Role, Shape};
use crate::mesh_tool::Mapper;

const DOT: f32 = 3.5;
const DOT_SELECTED: f32 = 5.0;
const HANDLE: f32 = 5.0;

fn screen(m: &Mapper, p: [f32; 2]) -> Pos2 {
    let s = m.to_screen(p);
    pos2(s[0], s[1])
}

/// The lines of a warp grid: every row and every column, subdivided along the
/// Catmull-Rom curve when `bezier` is enabled so curved deformations read clearly.
fn grid_lines(points: &[Pos2], rows: u32, columns: u32, bezier: bool) -> Vec<[Pos2; 2]> {
    let at = |r: u32, c: u32| points.get((r * (columns + 1) + c) as usize).copied();
    let mut lines = Vec::new();
    if bezier && rows > 0 && columns > 0 && points.len() >= ((rows + 1) * (columns + 1)) as usize {
        const STEPS: usize = 6;
        let grid: Vec<[f64; 2]> = points
            .iter()
            .map(|p| [f64::from(p.x), f64::from(p.y)])
            .collect();
        let eval = |u: f64, v: f64| {
            let p = tsukumoe_core::deformer_space::warp_forward_bezier(
                &grid,
                rows as usize,
                columns as usize,
                [u, v],
            );
            pos2(p[0] as f32, p[1] as f32)
        };
        for r in 0..=rows {
            let v = f64::from(r) / f64::from(rows);
            let total = columns as usize * STEPS;
            let mut prev = eval(0.0, v);
            for s in 1..=total {
                let next = eval(s as f64 / total as f64, v);
                lines.push([prev, next]);
                prev = next;
            }
        }
        for c in 0..=columns {
            let u = f64::from(c) / f64::from(columns);
            let total = rows as usize * STEPS;
            let mut prev = eval(u, 0.0);
            for s in 1..=total {
                let next = eval(u, s as f64 / total as f64);
                lines.push([prev, next]);
                prev = next;
            }
        }
        return lines;
    }
    for r in 0..=rows {
        for c in 0..columns {
            if let (Some(a), Some(b)) = (at(r, c), at(r, c + 1)) {
                lines.push([a, b]);
            }
        }
    }
    for c in 0..=columns {
        for r in 0..rows {
            if let (Some(a), Some(b)) = (at(r, c), at(r + 1, c)) {
                lines.push([a, b]);
            }
        }
    }
    lines
}

/// A deformer other than the one being edited: its grid, or a cross at the
/// origin of a rotation, in the colour of its role.
fn paint_related(painter: &Painter, theme: &Theme, m: &Mapper, role: Role, shape: &Shape) {
    let c = &theme.colors;
    let color = match role {
        Role::Parent => c.warning,
        Role::Child => c.success,
    }
    .gamma_multiply(0.75);
    match shape {
        Shape::Warp {
            rows,
            columns,
            bezier,
            ..
        } => {
            let points: Vec<Pos2> = shape.world_points().iter().map(|&p| screen(m, p)).collect();
            painter.extend(
                grid_lines(&points, *rows, *columns, *bezier)
                    .into_iter()
                    .map(|l| Draw::line_segment(l, Stroke::new(1.0, color))),
            );
        }
        Shape::Rotation { .. } => {
            if let Some((_, o)) = shape.handles().first() {
                let p = screen(m, *o);
                let r = 6.0;
                painter.line_segment(
                    [p - vec2(r, 0.0), p + vec2(r, 0.0)],
                    Stroke::new(1.5, color),
                );
                painter.line_segment(
                    [p - vec2(0.0, r), p + vec2(0.0, r)],
                    Stroke::new(1.5, color),
                );
            }
        }
    }
}

/// Draws `shape` (the one being edited, or its preview) with the other
/// deformers around it and the tool's selection.
pub fn paint(
    painter: &Painter,
    theme: &Theme,
    m: &Mapper,
    shape: &Shape,
    related: &[(Role, Shape)],
    tool: &DeformerTool,
) {
    let c = &theme.colors;
    for (role, other) in related {
        paint_related(painter, theme, m, *role, other);
    }
    match shape {
        Shape::Warp {
            rows,
            columns,
            bezier,
            ..
        } => {
            let points: Vec<Pos2> = shape.world_points().iter().map(|&p| screen(m, p)).collect();
            painter.extend(
                grid_lines(&points, *rows, *columns, *bezier)
                    .into_iter()
                    .map(|l| Draw::line_segment(l, Stroke::new(1.5, c.accent))),
            );
            let clip = painter.clip_rect().expand(DOT_SELECTED);
            for (i, &p) in points.iter().enumerate() {
                if !clip.contains(p) {
                    continue;
                }
                if tool.points().contains(&(i as u32)) {
                    painter.circle_filled(p, DOT_SELECTED, c.accent);
                    painter.circle_stroke(p, DOT_SELECTED, Stroke::new(1.0, c.accent_text));
                } else {
                    painter.circle_filled(p, DOT, c.surface);
                    painter.circle_stroke(p, DOT, Stroke::new(1.0, c.accent));
                }
            }
        }
        Shape::Rotation { .. } => {
            let handles = shape.handles();
            let at = |h: Handle| {
                handles
                    .iter()
                    .find(|(k, _)| *k == h)
                    .map(|&(_, p)| screen(m, p))
            };
            if let (Some(o), Some(a), Some(s)) =
                (at(Handle::Origin), at(Handle::Angle), at(Handle::Scale))
            {
                painter.line_segment([o, a], Stroke::new(1.5, c.accent));
                painter.line_segment([o, s], Stroke::new(1.5, c.accent.gamma_multiply(0.6)));
                painter.circle_filled(o, DOT_SELECTED, c.accent);
                painter.circle_stroke(o, DOT_SELECTED, Stroke::new(1.0, c.accent_text));
                painter.circle_filled(a, HANDLE, c.surface);
                painter.circle_stroke(a, HANDLE, Stroke::new(1.5, c.accent));
                let corner = Rect::from_center_size(s, vec2(HANDLE * 1.8, HANDLE * 1.8));
                painter.rect_filled(corner, 1.0, c.surface);
                painter.rect_stroke(corner, 1.0, Stroke::new(1.5, c.accent), StrokeKind::Inside);
            }
        }
    }
    if let Some((a, b)) = tool.rect() {
        let rect = Rect::from_two_pos(pos2(a[0], a[1]), pos2(b[0], b[1]));
        painter.rect_filled(rect, 0.0, c.accent.gamma_multiply(0.15));
        painter.rect_stroke(rect, 0.0, Stroke::new(1.0, c.accent), StrokeKind::Inside);
    }
}

/// Draws faint outlines/origins for inactive deformers so users can locate and
/// pick them even when no deformer is currently selected.
pub fn paint_inactive(painter: &Painter, theme: &Theme, m: &Mapper, shapes: &[Shape]) {
    let color = theme.colors.text_muted.gamma_multiply(0.45);
    for shape in shapes {
        match shape {
            Shape::Warp {
                rows,
                columns,
                bezier,
                ..
            } => {
                let points: Vec<Pos2> = shape.world_points().iter().map(|&p| screen(m, p)).collect();
                painter.extend(
                    grid_lines(&points, *rows, *columns, *bezier)
                        .into_iter()
                        .map(|l| Draw::line_segment(l, Stroke::new(1.0, color))),
                );
            }
            Shape::Rotation { .. } => {
                let handles = shape.handles();
                if let Some((_, o)) = handles.first() {
                    let p = screen(m, *o);
                    let r = 6.0;
                    painter.circle_stroke(p, 4.5, Stroke::new(1.2, color));
                    painter.line_segment(
                        [p - vec2(r, 0.0), p + vec2(r, 0.0)],
                        Stroke::new(1.2, color),
                    );
                    painter.line_segment(
                        [p - vec2(0.0, r), p + vec2(0.0, r)],
                        Stroke::new(1.2, color),
                    );
                }
            }
        }
    }
}

/// Draws a hover highlight around a deformer shape (grid or rotation origin).
pub fn paint_hover_shape(painter: &Painter, theme: &Theme, m: &Mapper, shape: &Shape) {
    let color = theme.colors.accent.gamma_multiply(0.85);
    match shape {
        Shape::Warp {
            rows,
            columns,
            bezier,
            ..
        } => {
            let points: Vec<Pos2> = shape.world_points().iter().map(|&p| screen(m, p)).collect();
            painter.extend(
                grid_lines(&points, *rows, *columns, *bezier)
                    .into_iter()
                    .map(|l| Draw::line_segment(l, Stroke::new(2.0, color))),
            );
        }
        Shape::Rotation { .. } => {
            if let Some((_, o)) = shape.handles().first() {
                let p = screen(m, *o);
                painter.circle_stroke(p, 7.0, Stroke::new(2.0, color));
            }
        }
    }
}

/// Compact inline options for the top context bar of the deformer tool.
pub fn options_inline(ui: &mut egui::Ui, tool: &mut DeformerTool) -> Option<&'static str> {
    let ctx = ui.ctx().clone();
    let t = |key: &str| tsukumoe_ui::tr(&ctx, key);
    let mut chosen = None;
    for (key, action) in [
        ("deformer-make-warp", "deformer.create-warp"),
        ("deformer-make-rotation", "deformer.create-rotation"),
    ] {
        let hint = t(&crate::actions::label_key(action));
        if tsukumoe_ui::button(ui, &t(key), tsukumoe_ui::Variant::Secondary)
            .on_hover_text(hint)
            .clicked()
        {
            chosen = Some(action);
        }
    }
    tsukumoe_ui::group_rule(ui);
    let range = 1..=32u32;
    let rows = ui
        .add(egui::DragValue::new(&mut tool.grid.0).range(range.clone()))
        .accessible_name(t("deformer-warp-rows"))
        .changed();
    ui.label("\u{d7}");
    let columns = ui
        .add(egui::DragValue::new(&mut tool.grid.1).range(range))
        .accessible_name(t("deformer-warp-columns"))
        .changed();
    if rows || columns {
        tool.grid_auto = false;
    }
    for n in [2, 4, 8] {
        let on = !tool.grid_auto && tool.grid == (n, n);
        let variant = if on {
            tsukumoe_ui::Variant::Primary
        } else {
            tsukumoe_ui::Variant::Ghost
        };
        if tsukumoe_ui::button(ui, &format!("{n}\u{d7}{n}"), variant).clicked() {
            tool.grid = (n, n);
            tool.grid_auto = false;
        }
    }
    let variant = if tool.grid_auto {
        tsukumoe_ui::Variant::Primary
    } else {
        tsukumoe_ui::Variant::Ghost
    };
    if tsukumoe_ui::button(ui, &t("mesh-edit-grid-auto"), variant).clicked() {
        tool.grid_auto = true;
    }
    chosen
}

/// The flyout of the deformer tool: rows and columns of the warp, and the
/// buttons that make a warp or a rotation deformer. Returns the action
/// clicked. The values live in the tool, not in the model.
pub fn options(ui: &mut egui::Ui, tool: &mut DeformerTool) -> Option<&'static str> {
    let ctx = ui.ctx().clone();
    let t = |key: &str| tsukumoe_ui::tr(&ctx, key);
    let mut chosen = None;
    super::overlay::boxed(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(t("deformer-warp-grid"));
            let range = 1..=32u32;
            let rows = ui
                .add(egui::DragValue::new(&mut tool.grid.0).range(range.clone()))
                .accessible_name(t("deformer-warp-rows"))
                .changed();
            ui.label("\u{d7}");
            let columns = ui
                .add(egui::DragValue::new(&mut tool.grid.1).range(range))
                .accessible_name(t("deformer-warp-columns"))
                .changed();
            if rows || columns {
                tool.grid_auto = false;
            }
        });
        ui.horizontal(|ui| {
            for n in [2, 4, 8] {
                let on = !tool.grid_auto && tool.grid == (n, n);
                let variant = if on {
                    tsukumoe_ui::Variant::Primary
                } else {
                    tsukumoe_ui::Variant::Ghost
                };
                if tsukumoe_ui::button(ui, &format!("{n}\u{d7}{n}"), variant).clicked() {
                    tool.grid = (n, n);
                    tool.grid_auto = false;
                }
            }
            let variant = if tool.grid_auto {
                tsukumoe_ui::Variant::Primary
            } else {
                tsukumoe_ui::Variant::Ghost
            };
            if tsukumoe_ui::button(ui, &t("mesh-edit-grid-auto"), variant).clicked() {
                tool.grid_auto = true;
            }
        });
        ui.horizontal(|ui| {
            for (key, action) in [
                ("deformer-make-warp", "deformer.create-warp"),
                ("deformer-make-rotation", "deformer.create-rotation"),
            ] {
                let hint = t(&crate::actions::label_key(action));
                if tsukumoe_ui::button(ui, &t(key), tsukumoe_ui::Variant::Secondary)
                    .on_hover_text(hint)
                    .clicked()
                {
                    chosen = Some(action);
                }
            }
        });
    });
    chosen
}
