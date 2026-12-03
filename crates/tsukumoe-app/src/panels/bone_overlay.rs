// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! What the bone tool draws over the viewport: tapered bones showing parent to
//! child direction, the rotation gizmo on the active bone, the weights of the
//! picked bone on the picked mesh as colours (with zero-weight vertices dimmed),
//! the brush ring, and the top context bar / brush flyout.

use egui::{Color32, Painter, Pos2, Shape as Draw, Stroke, pos2, vec2};
use tsukumoe_core::model::Model;
use tsukumoe_ui::{Icon, Theme, Variant, button, group_rule, tr};

use crate::bone_tool::{BoneTool, BrushKind, Joint, Mode};
use crate::mesh_tool::Mapper;
use crate::panels::pickers;
use crate::view::{Selection, ViewState};

const JOINT: f32 = 4.5;
const JOINT_ACTIVE: f32 = 6.5;
const VERTEX: f32 = 3.2;
const VERTEX_ZERO: f32 = 1.8;
const ROT_HANDLE: f32 = 5.5;

fn screen(m: &Mapper, p: [f32; 2]) -> Pos2 {
    let s = m.to_screen(p);
    pos2(s[0], s[1])
}

/// Blue at weight 0, through green and yellow, to red at 1.
pub fn heat_color(weight: f32) -> Color32 {
    let w = weight.clamp(0.0, 1.0);
    let (r, g, b) = if w < 0.5 {
        let t = w * 2.0;
        (0.0, t, 1.0 - t)
    } else {
        let t = (w - 0.5) * 2.0;
        (t, 1.0 - t * 0.5, 0.0)
    };
    Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
}

/// The bones: a tapered bone shape from each parent to child joint, a dot on
/// each joint, the picked bone larger and in the accent colour.
pub fn paint_bones(
    painter: &Painter,
    theme: &Theme,
    m: &Mapper,
    joints: &[Joint],
    active: Option<&str>,
    dragged: Option<(&str, [f32; 2])>,
) {
    let c = &theme.colors;
    let at = |j: &Joint| match dragged {
        Some((name, pointer)) if name == j.name => pos2(pointer[0], pointer[1]),
        _ => screen(m, j.at),
    };
    for joint in joints {
        let Some(parent) = joint
            .parent
            .as_deref()
            .and_then(|p| joints.iter().find(|j| j.name == p))
        else {
            continue;
        };
        let p0 = at(parent);
        let p1 = at(joint);
        let delta = p1 - p0;
        let len = delta.length();
        let active_edge =
            active == Some(parent.name.as_str()) || active == Some(joint.name.as_str());
        let stroke_color = if active_edge { c.accent } else { c.text };
        if len >= 8.0 {
            let dir = delta / len;
            let perp = vec2(-dir.y, dir.x);
            let half_w = (len * 0.08).clamp(3.0, 7.0);
            let shoulder = p0 + dir * (len * 0.18).min(14.0);
            let left = shoulder + perp * half_w;
            let right = shoulder - perp * half_w;
            let fill = stroke_color.gamma_multiply(if active_edge { 0.32 } else { 0.18 });
            painter.add(Draw::convex_polygon(
                vec![p0, left, p1, right],
                fill,
                Stroke::new(1.5, stroke_color),
            ));
        } else {
            painter.line_segment([p0, p1], Stroke::new(2.0, stroke_color));
        }
    }
    for joint in joints {
        let on = active == Some(joint.name.as_str());
        let (radius, fill) = if on {
            (JOINT_ACTIVE, c.accent)
        } else {
            (JOINT, c.text)
        };
        painter.circle(at(joint), radius, fill, Stroke::new(1.5, c.background));
    }
}

/// Draws the active bone's rotation arm and handle dot.
pub fn paint_rotation_handle(
    painter: &Painter,
    theme: &Theme,
    m: &Mapper,
    origin_world: [f32; 2],
    handle_world: [f32; 2],
) {
    let c = &theme.colors;
    let o = screen(m, origin_world);
    let h = screen(m, handle_world);
    painter.line_segment([o, h], Stroke::new(1.5, c.accent));
    painter.circle(h, ROT_HANDLE, c.surface, Stroke::new(1.8, c.accent));
}

/// The vertices of the picked mesh coloured by the weight of the picked bone,
/// over the triangle edges. Zero-weight vertices stay faint so the artwork stays visible.
pub fn paint_weights(
    painter: &Painter,
    theme: &Theme,
    m: &Mapper,
    vertices: &[[f32; 2]],
    edges: &[[u32; 2]],
    heat: &[f32],
) {
    let faint = Stroke::new(1.0, theme.colors.text.gamma_multiply(0.28));
    for [a, b] in edges {
        if let (Some(a), Some(b)) = (vertices.get(*a as usize), vertices.get(*b as usize)) {
            painter.line_segment([screen(m, *a), screen(m, *b)], faint);
        }
    }
    let zero_color = theme.colors.text_muted.gamma_multiply(0.35);
    for (v, &w) in vertices.iter().zip(heat) {
        if w < 0.005 {
            painter.circle_filled(screen(m, *v), VERTEX_ZERO, zero_color);
        } else {
            painter.circle_filled(screen(m, *v), VERTEX, heat_color(w));
        }
    }
}

/// The brush ring at the pointer.
pub fn paint_brush(painter: &Painter, theme: &Theme, at: Pos2, radius: f32) {
    painter.circle_stroke(at, radius, Stroke::new(1.5, theme.colors.accent));
}

/// One-shot actions emitted by the bone tool's top context bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextAction {
    NewRoot,
    AutoWeight,
    NormalizeWeights,
    ClearWeights,
}

/// Top context bar for the bone tool: mode switcher (`Edit | Add | Weights`),
/// searchable Mesh & Bone target pickers, and weight utility actions.
pub fn options_inline(
    ui: &mut egui::Ui,
    model: &Model,
    tool: &mut BoneTool,
    view: &mut ViewState,
) -> Option<ContextAction> {
    let ctx = ui.ctx().clone();
    let t = |key: &str| tr(&ctx, key);
    let mut action = None;
    for (mode, key) in [
        (Mode::Bones, "bone-mode-bones"),
        (Mode::Add, "bone-mode-add"),
        (Mode::Weights, "bone-mode-weights"),
    ] {
        let variant = if tool.mode == mode {
            Variant::Primary
        } else {
            Variant::Ghost
        };
        if button(ui, &t(key), variant).clicked() {
            tool.mode = mode;
            tool.cancel();
        }
    }
    if tool.mode == Mode::Add {
        group_rule(ui);
        if tsukumoe_ui::icon_text_button(ui, Icon::Plus, &t("bone-new-root"), Variant::Secondary)
            .clicked()
        {
            action = Some(ContextAction::NewRoot);
        }
    }
    group_rule(ui);
    // Target Mesh picker.
    let mesh_owned = pickers::mesh_items(model);
    let mesh_borrowed = pickers::borrow_items(&mesh_owned);
    let mesh_label = tool
        .mesh
        .as_deref()
        .unwrap_or_else(|| "\u{2014}");
    let mut picked_mesh = tool.mesh.clone().unwrap_or_default();
    ui.label(egui::RichText::new(t("bone-pick-mesh")).small());
    if tsukumoe_ui::picker(
        ui,
        "bone-ctx-mesh",
        &t("bone-pick-mesh"),
        mesh_label,
        &mut picked_mesh,
        &mesh_borrowed,
    )
    .changed()
        && !picked_mesh.is_empty()
    {
        tool.mesh = Some(picked_mesh.clone());
        if tool.mode != Mode::Weights {
            view.select_only(Selection::Mesh(picked_mesh));
        }
    }
    // Target Bone picker.
    let bone_owned = pickers::bone_items(model);
    let bone_borrowed = pickers::borrow_items(&bone_owned);
    let bone_label = tool
        .bone
        .as_deref()
        .unwrap_or_else(|| "\u{2014}");
    let mut picked_bone = tool.bone.clone().unwrap_or_default();
    ui.label(egui::RichText::new(t("bone-pick-bone")).small());
    if tsukumoe_ui::picker(
        ui,
        "bone-ctx-bone",
        &t("bone-pick-bone"),
        bone_label,
        &mut picked_bone,
        &bone_borrowed,
    )
    .changed()
        && !picked_bone.is_empty()
    {
        tool.bone = Some(picked_bone.clone());
        view.select_only(Selection::Bone(picked_bone));
    }
    if tool.mode == Mode::Weights {
        group_rule(ui);
        let has_mesh = tool.mesh.is_some();
        let has_bones = model.bones().iter().next().is_some();
        ui.add_enabled_ui(has_mesh && has_bones, |ui| {
            if button(ui, &t("bone-auto-weight"), Variant::Secondary).clicked() {
                action = Some(ContextAction::AutoWeight);
            }
        });
        ui.add_enabled_ui(has_mesh, |ui| {
            if button(ui, &t("bone-normalize"), Variant::Ghost).clicked() {
                action = Some(ContextAction::NormalizeWeights);
            }
            if button(ui, &t("bone-clear-weights"), Variant::Ghost).clicked() {
                action = Some(ContextAction::ClearWeights);
            }
        });
    }
    action
}

/// Brush options flyout shown only while in `Mode::Weights`.
pub fn brush_options(ui: &mut egui::Ui, tool: &mut BoneTool) {
    let ctx = ui.ctx().clone();
    let t = |key: &str| tr(&ctx, key);
    super::overlay::boxed(ui, |ui| {
        ui.horizontal(|ui| {
            for (kind, key) in [
                (BrushKind::Add, "bone-brush-add"),
                (BrushKind::Subtract, "bone-brush-subtract"),
                (BrushKind::Smooth, "bone-brush-smooth"),
            ] {
                let variant = if tool.brush.kind == kind {
                    Variant::Primary
                } else {
                    Variant::Ghost
                };
                if button(ui, &t(key), variant).clicked() {
                    tool.brush.kind = kind;
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label(t("bone-brush-radius"));
            ui.add(egui::Slider::new(&mut tool.brush.radius, 8.0..=200.0).show_value(false))
                .accessible_name(t("bone-brush-radius"));
            ui.label(format!("{:.0}px", tool.brush.radius));
        });
        ui.horizontal(|ui| {
            ui.label(t("bone-brush-strength"));
            ui.add(egui::Slider::new(&mut tool.brush.strength, 0.05..=1.0).show_value(false))
                .accessible_name(t("bone-brush-strength"));
            ui.label(format!("{:.0}%", tool.brush.strength * 100.0));
        });
    });
}
