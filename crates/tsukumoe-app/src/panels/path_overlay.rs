// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Viewport overlay and top context bar for the Deform Path tool.

use egui::{Painter, Pos2, Stroke, pos2};
use tsukumoe_core::deformer_space::Space;
use tsukumoe_ui::{Icon, Theme, Variant, button, group_rule, hint, tr};

use crate::deform_path::{DeformPaths, PathMode, PathTarget, PathTool, eval_curve, sample_curve};
use crate::mesh_tool::Mapper;

const DOT: f32 = 4.0;
const DOT_SELECTED: f32 = 5.5;
const DOT_INACTIVE: f32 = 3.2;

fn screen(space: &Space, mapper: &Mapper, p: [f32; 2]) -> Pos2 {
    let s = mapper.to_screen(space.point_to_world(p));
    pos2(s[0], s[1])
}

/// Paints all deform paths belonging to `target`, with live preview when dragging.
pub fn paint(
    painter: &Painter,
    theme: &Theme,
    space: &Space,
    mapper: &Mapper,
    paths: &DeformPaths,
    target: &PathTarget,
    tool: &PathTool,
) {
    let c = &theme.colors;
    let preview = tool.preview_path_points(space, mapper);

    for path in paths.for_target(target) {
        let is_active = tool.active_path == Some(path.id);
        let pts = match &preview {
            Some((id, pts)) if *id == path.id => pts.as_slice(),
            _ => path.points.as_slice(),
        };

        // Optional width-envelope visualization on the active path.
        if is_active && path.width > 0.0 && pts.len() >= 2 {
            let steps = (pts.len() - 1) * 12;
            let mut left = Vec::with_capacity(steps + 1);
            let mut right = Vec::with_capacity(steps + 1);
            for i in 0..=steps {
                let u = i as f64 / 12.0;
                if let Some((pos, tan)) = eval_curve(pts, u) {
                    let nx = -tan[1] * f64::from(path.width);
                    let ny = tan[0] * f64::from(path.width);
                    left.push(screen(
                        space,
                        mapper,
                        [(pos[0] + nx) as f32, (pos[1] + ny) as f32],
                    ));
                    right.push(screen(
                        space,
                        mapper,
                        [(pos[0] - nx) as f32, (pos[1] - ny) as f32],
                    ));
                }
            }
            let band_stroke = Stroke::new(1.0, c.accent.gamma_multiply(0.35));
            for seg in left.windows(2) {
                painter.line_segment([seg[0], seg[1]], band_stroke);
            }
            for seg in right.windows(2) {
                painter.line_segment([seg[0], seg[1]], band_stroke);
            }
        }

        // Sampled Catmull-Rom curve.
        if pts.len() >= 2 {
            let samples = sample_curve(pts, 16);
            let stroke = if is_active {
                Stroke::new(2.2, c.accent)
            } else {
                Stroke::new(1.4, c.text.gamma_multiply(0.55))
            };
            let screen_pts: Vec<Pos2> = samples
                .iter()
                .map(|(_, p)| screen(space, mapper, *p))
                .collect();
            for seg in screen_pts.windows(2) {
                painter.line_segment([seg[0], seg[1]], stroke);
            }
        }

        // Control point handles.
        for (i, &p) in pts.iter().enumerate() {
            let at = screen(space, mapper, p);
            if is_active {
                let selected = tool.selected_points.contains(&i);
                let (radius, fill, stroke) = if selected {
                    (DOT_SELECTED, c.accent, Stroke::new(1.8, c.background))
                } else {
                    (DOT, c.surface, Stroke::new(1.8, c.accent))
                };
                painter.circle(at, radius, fill, stroke);
            } else {
                painter.circle(
                    at,
                    DOT_INACTIVE,
                    c.surface,
                    Stroke::new(1.2, c.text.gamma_multiply(0.6)),
                );
            }
        }
    }
}

/// Top context bar options for the Deform Path tool.
/// Returns `true` when `paths` was mutated (so the caller can touch view / persist).
pub fn options_inline(
    ui: &mut egui::Ui,
    paths: &mut DeformPaths,
    tool: &mut PathTool,
    target: Option<&PathTarget>,
) -> bool {
    let ctx = ui.ctx().clone();
    let mut changed = false;

    for (mode, key) in [
        (PathMode::Edit, "path-mode-edit"),
        (PathMode::Add, "path-mode-add"),
    ] {
        let variant = if tool.mode == mode {
            Variant::Primary
        } else {
            Variant::Ghost
        };
        if button(ui, &tr(&ctx, key), variant).clicked() {
            tool.mode = mode;
        }
    }

    group_rule(ui);

    // Influence width for the active path (or default width when none is active).
    ui.label(tr(&ctx, "path-width"));
    let active_width = tool
        .active_path
        .and_then(|id| paths.get(id))
        .map(|p| p.width);
    let mut width = active_width.unwrap_or(tool.default_width);
    let drag = egui::DragValue::new(&mut width)
        .range(0.0..=500.0)
        .speed(0.5)
        .max_decimals(1)
        .custom_formatter(|v, _| {
            if v <= 0.0 {
                tr(&ctx, "path-width-all")
            } else {
                format!("{v:.1}")
            }
        });
    if ui.add_sized([68.0, Theme::get(&ctx).metrics.control], drag).changed() {
        width = width.max(0.0);
        if let Some(id) = tool.active_path
            && let Some(path) = paths.get_mut(id)
        {
            path.width = width;
            changed = true;
        } else {
            tool.default_width = width;
        }
    }

    group_rule(ui);

    if button(ui, &tr(&ctx, "path-new"), Variant::Ghost).clicked() {
        tool.active_path = None;
        tool.selected_points.clear();
        tool.mode = PathMode::Add;
    }

    let can_delete = tool.active_path.is_some();
    if ui
        .add_enabled_ui(can_delete, |ui| {
            button(ui, &tr(&ctx, "path-delete"), Variant::Ghost)
        })
        .inner
        .clicked()
        && let Some(id) = tool.active_path.take()
    {
        tool.selected_points.clear();
        if paths.remove(id) {
            changed = true;
        }
    }

    if let Some(target) = target {
        group_rule(ui);
        let icon = match target {
            PathTarget::Mesh { .. } => Icon::Mesh,
            PathTarget::Warp { .. } => Icon::Grid,
        };
        let color = Theme::get(&ctx).colors.text_muted;
        tsukumoe_ui::icon(ui, icon, color);
        hint(ui, target.name());
    }

    changed
}
