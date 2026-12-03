// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The inspector: the selected element's properties. Parameter ranges and part
//! opacity can be edited; each finished edit is one `Command` handed back to
//! the caller (and so to the dispatcher). Everything else is read-only here;
//! editing tools come in later units.

use egui::{Id, Ui};
use tsukumoe_core::command::{Command, RotationBase};
use tsukumoe_core::elements::ParameterId;
use tsukumoe_core::model::Model;
use tsukumoe_ui::{
    Arg, Icon, Variant, button, checkbox, form_row, hint, icon_button, number_or, section_header,
    tr, tr_args,
};

use crate::deformer_ops::Target;
use crate::deformer_tool::DeformerTool;
use crate::panels::pickers;
use crate::param_ops;
use crate::view::Selection;

/// A numeric field that edits a local copy while it is dragged or typed into,
/// and returns the value once when the edit ends and differs from `original`.
fn commit_field(
    ui: &mut Ui,
    key: &str,
    original: f32,
    range: std::ops::RangeInclusive<f32>,
    speed: f64,
    name: &str,
    default: Option<f32>,
) -> Option<f32> {
    let id = Id::unique(("inspector", key));
    let mut value = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(original);
    let response = number_or(ui, &mut value, range, speed, name, default);
    if response.changed() {
        ui.data_mut(|d| d.insert_temp(id, value));
    }
    let ended = response.drag_stopped() || response.lost_focus();
    if ended {
        ui.data_mut(|d| d.remove::<f32>(id));
        if value != original {
            return Some(value);
        }
    }
    None
}

/// A read-only row of the form: the name, then the value in the muted tone.
fn info_row(ui: &mut Ui, name: &str, value: &str) {
    form_row(ui, name, |ui| {
        ui.add(
            egui::Label::new(
                egui::RichText::new(value)
                    .color(tsukumoe_ui::Theme::get(ui.ctx()).colors.text_muted),
            )
            .truncate(),
        )
        .on_hover_text(value);
    });
}

/// A numeric field whose every change is reported at once: `Some((value, ended))`
/// when it changed (`value` is `Some`) or an edit ended without a further
/// change (`value` is `None`).
fn live_field(
    ui: &mut Ui,
    original: f32,
    range: std::ops::RangeInclusive<f32>,
    speed: f64,
    name: &str,
    default: Option<f32>,
) -> Option<(Option<f32>, bool)> {
    let mut value = original;
    let response = number_or(ui, &mut value, range, speed, name, default);
    let ended = response.drag_stopped() || response.lost_focus();
    let changed = response.changed() && value != original;
    (changed || ended).then_some((changed.then_some(value), ended))
}

/// A color button (RGB, 0 to 1) that opens a color picker. The color is reported
/// as it is dragged, `Some((color, ended))` like [`live_field`]; `ended` is set when
/// the pointer is released (or Enter / Escape is pressed) after a change.
fn color_row(
    ui: &mut Ui,
    ctx: &egui::Context,
    mesh: &str,
    key: &str,
    current: [f32; 3],
) -> Option<(Option<[f32; 3]>, bool)> {
    let id = Id::unique(("inspector-color", mesh, key));
    let mut out = None;
    let label = tr(ctx, key);
    form_row(ui, &label, |ui| {
        let mut rgb = [
            current[0].clamp(0.0, 1.0),
            current[1].clamp(0.0, 1.0),
            current[2].clamp(0.0, 1.0),
        ];
        let response = tsukumoe_ui::color_picker_rgb(ui, &mut rgb, &label);
        let picking = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
        let changed = response.changed() && rgb != current;
        let settled = picking
            && ui.input(|i| {
                i.pointer.any_released()
                    || i.key_pressed(egui::Key::Enter)
                    || i.key_pressed(egui::Key::Escape)
            });
        ui.data_mut(|d| d.insert_temp(id, (picking || changed) && !settled));
        if changed || settled {
            out = Some((changed.then_some(rgb), settled));
        }
    });
    out
}

/// The buttons that move a mesh among the meshes of its part.
fn order_buttons(
    ui: &mut Ui,
    ctx: &egui::Context,
    model: &Model,
    mesh: &str,
    at: &dyn Fn(ParameterId) -> f32,
) -> Option<Command> {
    use crate::draw_style::{Place, reorder};
    let mut out = None;
    form_row(ui, &tr(ctx, "inspector-order-move"), |ui| {
        for (place, key, icon) in [
            (Place::Front, "inspector-order-front", Icon::ChevronsUp),
            (Place::Forward, "inspector-order-forward", Icon::ChevronUp),
            (
                Place::Backward,
                "inspector-order-backward",
                Icon::ChevronDown,
            ),
            (Place::Back, "inspector-order-back", Icon::ChevronsDown),
        ] {
            let movable = reorder(model, mesh, place, at);
            ui.add_enabled_ui(movable.is_some(), |ui| {
                if icon_button(ui, icon, &tr(ctx, key), tsukumoe_ui::Variant::Ghost).clicked() {
                    out = movable;
                }
            });
        }
    });
    out
}

/// Editable "Part" (or "Parent part") row backed by a searchable hierarchy picker,
/// with an optional jump-to-parent button.
#[allow(clippy::too_many_arguments)]
fn part_row(
    ui: &mut Ui,
    ctx: &egui::Context,
    model: &Model,
    id_salt: (&str, &str),
    label_key: &str,
    current: Option<String>,
    display_override: Option<&str>,
    exclude: Option<tsukumoe_core::elements::PartId>,
    allow_none: bool,
    jump_to: Option<Selection>,
    targets: Vec<Selection>,
    requests: &mut Requests,
) {
    let label = tr(ctx, label_key);
    let none_label = tr(ctx, "inspector-none-value");
    let owned = pickers::part_items(model, exclude, allow_none.then_some(none_label.as_str()));
    let borrowed = pickers::borrow_items(&owned);
    let shown = display_override
        .map(str::to_owned)
        .unwrap_or_else(|| current.clone().unwrap_or_else(|| none_label.clone()));
    let mut picked = current.clone();
    form_row(ui, &label, |ui| {
        if let Some(target_sel) = jump_to {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_button(
                    ui,
                    Icon::Locate,
                    &tr(ctx, "inspector-jump-parent"),
                    Variant::Ghost,
                )
                .clicked()
                {
                    requests.select = Some(target_sel);
                }
                if tsukumoe_ui::picker(ui, id_salt, &label, &shown, &mut picked, &borrowed)
                    .changed()
                {
                    requests.set_part = Some((targets, picked.clone()));
                }
            });
        } else if tsukumoe_ui::picker(ui, id_salt, &label, &shown, &mut picked, &borrowed).changed()
        {
            requests.set_part = Some((targets, picked));
        }
    });
}

/// Editable "Parent deformer" row backed by a searchable hierarchy picker,
/// excluding `exclude` and their descendants, with a jump button when set.
#[allow(clippy::too_many_arguments)]
fn parent_deformer_row(
    ui: &mut Ui,
    ctx: &egui::Context,
    model: &Model,
    id_salt: (&str, &str),
    current: Option<tsukumoe_core::rig::DeformerRef>,
    display_override: Option<&str>,
    exclude: &[tsukumoe_core::rig::DeformerRef],
    targets: Vec<Target>,
    requests: &mut Requests,
) {
    let label = tr(ctx, "inspector-parent");
    let none_label = tr(ctx, "inspector-none-value");
    let owned = pickers::deformer_items(model, exclude, Some(none_label.as_str()));
    let borrowed = pickers::borrow_items(&owned);
    let current_name = current.and_then(|r| crate::deformer_tool::name_of(model, r));
    let shown = display_override
        .map(str::to_owned)
        .unwrap_or_else(|| current_name.clone().unwrap_or_else(|| none_label.clone()));
    let jump_to = current.and_then(|r| {
        let n = crate::deformer_tool::name_of(model, r)?;
        Some(match r {
            tsukumoe_core::rig::DeformerRef::Warp(_) => Selection::Warp(n),
            tsukumoe_core::rig::DeformerRef::Rotation(_) => Selection::Rotation(n),
        })
    });
    let mut picked = current_name;
    form_row(ui, &label, |ui| {
        if let Some(target_sel) = jump_to {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_button(
                    ui,
                    Icon::Locate,
                    &tr(ctx, "inspector-jump-parent"),
                    Variant::Ghost,
                )
                .clicked()
                {
                    requests.select = Some(target_sel);
                }
                if tsukumoe_ui::picker(ui, id_salt, &label, &shown, &mut picked, &borrowed)
                    .changed()
                {
                    requests.reparent = Some((targets, picked.clone()));
                }
            });
        } else if tsukumoe_ui::picker(ui, id_salt, &label, &shown, &mut picked, &borrowed).changed()
        {
            requests.reparent = Some((targets, picked));
        }
    });
}

/// The masks of a mesh: each with a button to take it off (pinned to the right so
/// long names never push it out), a clickable label to jump to the mask mesh, a
/// searchable multi-select checkbox picker, and the invert switch.
fn mask_rows(
    ui: &mut Ui,
    ctx: &egui::Context,
    model: &Model,
    mesh: &str,
    requests: &mut Requests,
) -> Option<Command> {
    let m = model.meshes().get(model.meshes().find(mesh)?)?;
    let names: Vec<String> = m
        .masks
        .iter()
        .filter_map(|&id| model.meshes().name(id).map(str::to_owned))
        .collect();
    let set = |masks: Vec<String>, inverted: bool| Command::SetMeshMasks {
        name: mesh.to_owned(),
        masks,
        inverted,
    };
    let mut out = None;
    section_header(ui, &tr(ctx, "inspector-masks"));
    if names.is_empty() {
        hint(ui, tr(ctx, "inspector-masks-none"));
    }
    for (i, mask) in names.iter().enumerate() {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if tsukumoe_ui::icon_button(
                ui,
                tsukumoe_ui::Icon::Close,
                &tr(ctx, "inspector-mask-remove"),
                tsukumoe_ui::Variant::Ghost,
            )
            .clicked()
            {
                let mut rest = names.clone();
                rest.remove(i);
                out = Some(set(rest, m.mask_inverted));
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let r = ui
                    .add(
                        egui::Label::new(mask.clone())
                            .truncate()
                            .sense(egui::Sense::click()),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(format!("{mask} — {}", tr(ctx, "inspector-jump-mask")));
                if r.clicked() {
                    requests.select = Some(Selection::Mesh(mask.clone()));
                }
            });
        });
    }
    let owned = pickers::mask_items(model, &[mesh.to_owned()]);
    if !owned.is_empty() {
        let borrowed = pickers::borrow_items(&owned);
        let btn_label = tr(ctx, "inspector-masks-edit");
        if let Some((chosen, checked)) = tsukumoe_ui::multi_picker(
            ui,
            ("mask-multi", mesh),
            &btn_label,
            &tr(ctx, "inspector-masks"),
            &borrowed,
            &|name| names.iter().any(|n| n == name),
        ) {
            let mut all = names.clone();
            if checked {
                if !all.contains(&chosen) {
                    all.push(chosen);
                }
            } else {
                all.retain(|n| n != &chosen);
            }
            out = Some(set(all, m.mask_inverted));
        }
    }
    if !names.is_empty() {
        let mut inverted = m.mask_inverted;
        if checkbox(ui, &mut inverted, &tr(ctx, "inspector-mask-inverted")).changed() {
            out = Some(set(names, inverted));
        }
    }
    out
}

/// The icon button that puts a deformer's base shape back to its initial state.
/// The blend mode of a mesh, chosen from a list; a change is one `SetMeshBlendMode`.
fn blend_row(
    ui: &mut Ui,
    ctx: &egui::Context,
    mesh: &str,
    current: tsukumoe_core::rig::BlendMode,
) -> Option<Command> {
    use tsukumoe_core::rig::BlendMode;
    let label = |m: BlendMode| {
        tr(
            ctx,
            match m {
                BlendMode::Normal => "blend-normal",
                BlendMode::Additive => "blend-additive",
                BlendMode::Multiply => "blend-multiply",
            },
        )
    };
    let options = [
        (BlendMode::Normal, label(BlendMode::Normal)),
        (BlendMode::Additive, label(BlendMode::Additive)),
        (BlendMode::Multiply, label(BlendMode::Multiply)),
    ];
    let borrowed: Vec<(BlendMode, &str)> =
        options.iter().map(|(m, s)| (*m, s.as_str())).collect();
    let name = tr(ctx, "inspector-blend-mode");
    let mut value = current;
    let mut changed = false;
    form_row(ui, &name, |ui| {
        changed = tsukumoe_ui::select(ui, ("blend-mode", mesh), &name, &mut value, &borrowed)
            .changed();
    });
    (changed && value != current).then(|| Command::SetMeshBlendMode {
        name: mesh.to_owned(),
        blend_mode: value,
    })
}

fn reset_button(ui: &mut Ui, ctx: &egui::Context) -> bool {
    tsukumoe_ui::icon_button(
        ui,
        tsukumoe_ui::Icon::RotateCcw,
        &tr(ctx, "deformer-reset"),
        tsukumoe_ui::Variant::Ghost,
    )
    .clicked()
}

/// The field of a rotation deformer's base shape an inspector row edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RotationField {
    OriginX,
    OriginY,
    Angle,
    Scale,
    ReflectX,
    ReflectY,
}

/// `base` with `field` set to `value` (a flag is on above 0.5).
pub fn with_field(mut base: RotationBase, field: RotationField, value: f32) -> RotationBase {
    match field {
        RotationField::OriginX => base.origin[0] = value,
        RotationField::OriginY => base.origin[1] = value,
        RotationField::Angle => base.angle_degrees = value,
        RotationField::Scale => base.scale = value,
        RotationField::ReflectX => base.reflect_x = value > 0.5,
        RotationField::ReflectY => base.reflect_y = value > 0.5,
    }
    base
}

pub fn show(
    ui: &mut Ui,
    model: &Model,
    selection: Option<&Selection>,
    deformer: Option<&DeformerTool>,
) -> Option<Command> {
    show_with(ui, model, selection, deformer, &mut Requests::default())
}

/// A value being edited live: the editor applies each change at once and
/// replaces the previous step of the same edit, so the whole drag is one undo
/// step. `ended` is set on the change that finishes it (release, Enter, leaving
/// the field).
#[derive(Debug, Clone, PartialEq)]
pub struct Live {
    pub key: String,
    pub ended: bool,
}

/// What the inspector asks of the editor besides a plain command.
#[derive(Debug, Default, PartialEq)]
pub struct Requests {
    /// The command is one moment of an edit under way (see [`Live`]).
    pub live: Option<Live>,
    /// The reset button of a deformer was pressed.
    pub reset: bool,
    /// The origin of a rotation was edited: move its axis only (what hangs
    /// from it keeps its place), to this point.
    pub move_axis: Option<(String, [f32; 2])>,
    /// The opacity of a deformer's keyform was edited: the deformer and the value.
    pub opacity: Option<(String, f32)>,
    /// The "Fit to children" button of a warp deformer was pressed.
    pub fit_warp: Option<String>,
    /// Reparent elements under a deformer (or `None` to clear their parent).
    pub reparent: Option<(Vec<Target>, Option<String>)>,
    /// Move elements into a part (or change a part's parent part).
    pub set_part: Option<(Vec<Selection>, Option<String>)>,
    /// Jump the editor selection to another element (parent deformer / mask source).
    pub select: Option<Selection>,
    /// Number of texture pages in the open project (input from host; 0 = fallback to model max).
    pub texture_count: usize,
    /// Current lock state of the primary/selected element(s) (input from host).
    pub locked_state: Option<bool>,
    /// Set lock state on one or more elements (output to host).
    pub set_locked: Option<(Vec<Selection>, bool)>,
}

/// [`show`], also telling in `requests` what needs the editor: the reset
/// button of a deformer, and an edit of a rotation's origin.
pub fn show_with(
    ui: &mut Ui,
    model: &Model,
    selection: Option<&Selection>,
    deformer: Option<&DeformerTool>,
    requests: &mut Requests,
) -> Option<Command> {
    let defaults = |id: ParameterId| model.parameters().get(id).map_or(0.0, |p| p.default);
    show_at(ui, model, selection, deformer, requests, &defaults)
}

/// [`show_at`] extended with multi-mesh bulk editing when two or more meshes are selected.
pub fn show_selected(
    ui: &mut Ui,
    model: &Model,
    selected: &[Selection],
    primary: Option<&Selection>,
    deformer: Option<&DeformerTool>,
    requests: &mut Requests,
    at: &dyn Fn(ParameterId) -> f32,
) -> Option<Command> {
    let meshes: Vec<String> = selected
        .iter()
        .filter_map(|s| match s {
            Selection::Mesh(n) if model.meshes().find(n).is_some() => Some(n.clone()),
            _ => None,
        })
        .collect();
    if meshes.len() >= 2 && meshes.len() == selected.len() {
        let mut command = None;
        egui::ScrollArea::vertical()
            .id_salt("inspector-scroll")
            .auto_shrink(false)
            .show(ui, |ui| {
                command = show_multi_meshes(ui, model, &meshes, requests, at);
            });
        return command;
    }
    if selected.len() >= 2 {
        let mut command = None;
        egui::ScrollArea::vertical()
            .id_salt("inspector-scroll")
            .auto_shrink(false)
            .show(ui, |ui| {
                command = show_multi_mixed(ui, model, selected, requests);
            });
        return command;
    }
    show_at(ui, model, primary, deformer, requests, at)
}

/// Bulk inspector shown when two or more items of mixed kinds (or multiple deformers/parts) are selected.
fn show_multi_mixed(
    ui: &mut Ui,
    model: &Model,
    selected: &[Selection],
    requests: &mut Requests,
) -> Option<Command> {
    let ctx = ui.ctx().clone();
    section_header(
        ui,
        &tr_args(
            &ctx,
            "tree-selected-count",
            &[("count", Arg::from(selected.len()))],
        ),
    );
    let mut command = None;
    let mixed_label = tr(&ctx, "inspector-masks-mixed");

    // Bulk Part picker when all selected items can belong to a part.
    let part_items: Vec<Selection> = selected
        .iter()
        .filter(|s| {
            matches!(
                s,
                Selection::Part(_)
                    | Selection::Mesh(_)
                    | Selection::Warp(_)
                    | Selection::Rotation(_)
            )
        })
        .cloned()
        .collect();
    if !part_items.is_empty() {
        let allow_none = part_items.iter().all(|s| matches!(s, Selection::Part(_)));
        part_row(
            ui,
            &ctx,
            model,
            ("multi-mixed-part", "bulk"),
            "inspector-part",
            None,
            Some(mixed_label.as_str()),
            None,
            allow_none,
            None,
            part_items,
            requests,
        );
    }

    // Bulk Parent deformer picker for meshes and deformers in the selection.
    let deformer_targets: Vec<Target> = selected
        .iter()
        .filter_map(|s| match s {
            Selection::Mesh(n) => Some(Target::Mesh(n.clone())),
            Selection::Warp(n) | Selection::Rotation(n) => Some(Target::Deformer(n.clone())),
            _ => None,
        })
        .collect();
    if !deformer_targets.is_empty() {
        let exclude: Vec<tsukumoe_core::rig::DeformerRef> = deformer_targets
            .iter()
            .filter_map(|t| match t {
                Target::Deformer(n) => crate::deformer_ops::deformer_ref(model, n),
                Target::Mesh(_) => None,
            })
            .collect();
        parent_deformer_row(
            ui,
            &ctx,
            model,
            ("multi-mixed-parent", "bulk"),
            None,
            Some(mixed_label.as_str()),
            &exclude,
            deformer_targets,
            requests,
        );
    }

    // Bulk visibility for any Parts or Meshes in the selection.
    let has_visible = selected
        .iter()
        .any(|s| matches!(s, Selection::Part(_) | Selection::Mesh(_)));
    if has_visible {
        ui.horizontal(|ui| {
            if button(ui, &tr(&ctx, "inspector-bulk-show"), Variant::Secondary).clicked() {
                let commands: Vec<Command> = selected
                    .iter()
                    .filter_map(|s| match s {
                        Selection::Part(name) => Some(Command::SetPartVisible {
                            name: name.clone(),
                            visible: true,
                        }),
                        Selection::Mesh(name) => Some(Command::SetMeshVisible {
                            name: name.clone(),
                            visible: true,
                        }),
                        _ => None,
                    })
                    .collect();
                if !commands.is_empty() {
                    command = Some(Command::Batch { commands });
                }
            }
            if button(ui, &tr(&ctx, "inspector-bulk-hide"), Variant::Secondary).clicked() {
                let commands: Vec<Command> = selected
                    .iter()
                    .filter_map(|s| match s {
                        Selection::Part(name) => Some(Command::SetPartVisible {
                            name: name.clone(),
                            visible: false,
                        }),
                        Selection::Mesh(name) => Some(Command::SetMeshVisible {
                            name: name.clone(),
                            visible: false,
                        }),
                        _ => None,
                    })
                    .collect();
                if !commands.is_empty() {
                    command = Some(Command::Batch { commands });
                }
            }
        });
    }

    // Bulk Lock / Unlock.
    ui.horizontal(|ui| {
        if button(ui, &tr(&ctx, "inspector-bulk-lock"), Variant::Secondary).clicked() {
            requests.set_locked = Some((selected.to_vec(), true));
        }
        if button(ui, &tr(&ctx, "inspector-bulk-unlock"), Variant::Secondary).clicked() {
            requests.set_locked = Some((selected.to_vec(), false));
        }
    });

    // Bulk Reset for deformers.
    if selected
        .iter()
        .any(|s| matches!(s, Selection::Warp(_) | Selection::Rotation(_)))
        && button(ui, &tr(&ctx, "deformer-reset"), Variant::Secondary).clicked()
    {
        requests.reset = true;
    }

    command
}

fn show_multi_meshes(
    ui: &mut Ui,
    model: &Model,
    meshes: &[String],
    requests: &mut Requests,
    at: &dyn Fn(ParameterId) -> f32,
) -> Option<Command> {
    use tsukumoe_core::rig::BlendMode;
    let ctx = ui.ctx().clone();
    let count = meshes.len();
    section_header(
        ui,
        &tr_args(
            &ctx,
            "inspector-multi-meshes",
            &[("count", Arg::from(count))],
        ),
    );
    let mut command = None;
    let first = meshes
        .first()
        .and_then(|n| model.meshes().find(n).and_then(|id| model.meshes().get(id)))?;
    // Bulk Part picker.
    let mixed_label = tr(&ctx, "inspector-masks-mixed");
    let first_part = model.parts().name(first.part).map(str::to_owned);
    let same_part = meshes.iter().all(|n| {
        model
            .meshes()
            .find(n)
            .and_then(|id| model.meshes().get(id))
            .is_some_and(|m| m.part == first.part)
    });
    part_row(
        ui,
        &ctx,
        model,
        ("multi-mesh-part", "bulk"),
        "inspector-part",
        if same_part { first_part } else { None },
        (!same_part).then_some(mixed_label.as_str()),
        None,
        false,
        None,
        meshes.iter().cloned().map(Selection::Mesh).collect(),
        requests,
    );
    // Bulk Parent deformer picker.
    let same_parent = meshes.iter().all(|n| {
        model
            .meshes()
            .find(n)
            .and_then(|id| model.meshes().get(id))
            .is_some_and(|m| m.parent == first.parent)
    });
    parent_deformer_row(
        ui,
        &ctx,
        model,
        ("multi-mesh-parent", "bulk"),
        if same_parent { first.parent } else { None },
        (!same_parent).then_some(mixed_label.as_str()),
        &[],
        meshes.iter().cloned().map(Target::Mesh).collect(),
        requests,
    );
    let (opacity, _) = crate::keyed::mesh_attrs(model, &meshes[0], at)
        .unwrap_or((first.opacity, first.draw_order));
    let same_opacity = meshes.iter().all(|n| {
        model
            .meshes()
            .find(n)
            .and_then(|id| model.meshes().get(id))
            .is_some_and(|m| {
                let (op, _) =
                    crate::keyed::mesh_attrs(model, n, at).unwrap_or((m.opacity, m.draw_order));
                (op - opacity).abs() < 1e-4
            })
    });
    form_row(ui, &tr(&ctx, "inspector-opacity"), |ui| {
        ui.horizontal(|ui| {
            if let Some((v, ended)) = live_field(
                ui,
                opacity,
                0.0..=1.0,
                0.005,
                &tr(&ctx, "inspector-opacity"),
                Some(1.0),
            ) {
                requests.live = Some(Live {
                    key: "multi-mesh/opacity".into(),
                    ended,
                });
                if let Some(opacity) = v {
                    let commands = meshes
                        .iter()
                        .map(|name| Command::SetMeshOpacity {
                            name: name.clone(),
                            opacity,
                        })
                        .collect();
                    command = Some(Command::Batch { commands });
                }
            }
            if !same_opacity {
                hint(ui, mixed_label.clone());
            }
        });
    });
    let same_blend = meshes.iter().all(|n| {
        model
            .meshes()
            .find(n)
            .and_then(|id| model.meshes().get(id))
            .is_some_and(|m| m.blend_mode == first.blend_mode)
    });
    let mut blend = same_blend.then_some(first.blend_mode);
    form_row(ui, &tr(&ctx, "inspector-blend-mode"), |ui| {
        let label = |m: BlendMode| {
            tr(
                &ctx,
                match m {
                    BlendMode::Normal => "blend-normal",
                    BlendMode::Additive => "blend-additive",
                    BlendMode::Multiply => "blend-multiply",
                },
            )
        };
        let mut options = vec![
            (Some(BlendMode::Normal), label(BlendMode::Normal)),
            (Some(BlendMode::Additive), label(BlendMode::Additive)),
            (Some(BlendMode::Multiply), label(BlendMode::Multiply)),
        ];
        if !same_blend {
            options.insert(0, (None, mixed_label.clone()));
        }
        let borrowed: Vec<(Option<BlendMode>, &str)> =
            options.iter().map(|(m, s)| (*m, s.as_str())).collect();
        if tsukumoe_ui::select(
            ui,
            "multi-mesh-blend",
            &tr(&ctx, "inspector-blend-mode"),
            &mut blend,
            &borrowed,
        )
        .changed()
            && let Some(blend_mode) = blend
        {
            let commands = meshes
                .iter()
                .map(|name| Command::SetMeshBlendMode {
                    name: name.clone(),
                    blend_mode,
                })
                .collect();
            command = Some(Command::Batch { commands });
        }
    });
    let all_double = meshes.iter().all(|n| {
        model
            .meshes()
            .find(n)
            .and_then(|id| model.meshes().get(id))
            .is_some_and(|m| m.double_sided)
    });
    let any_double = meshes.iter().any(|n| {
        model
            .meshes()
            .find(n)
            .and_then(|id| model.meshes().get(id))
            .is_some_and(|m| m.double_sided)
    });
    let mut double_sided = all_double;
    form_row(ui, &tr(&ctx, "inspector-double-sided"), |ui| {
        ui.horizontal(|ui| {
            if checkbox(ui, &mut double_sided, &tr(&ctx, "inspector-double-sided")).changed() {
                let commands = meshes
                    .iter()
                    .map(|name| Command::SetMeshDoubleSided {
                        name: name.clone(),
                        double_sided,
                    })
                    .collect();
                command = Some(Command::Batch { commands });
            }
            if any_double && !all_double {
                hint(ui, mixed_label.clone());
            }
        });
    });
    form_row(ui, &tr(&ctx, "inspector-bulk-draw-order"), |ui| {
        ui.horizontal(|ui| {
            for delta in [-10.0_f32, -1.0, 1.0, 10.0] {
                let text = if delta > 0.0 {
                    format!("+{delta:.0}")
                } else {
                    format!("{delta:.0}")
                };
                if ui.small_button(text).clicked() {
                    let commands = meshes
                        .iter()
                        .filter_map(|name| {
                            let m = model.meshes().get(model.meshes().find(name)?)?;
                            let (_, cur) = crate::keyed::mesh_attrs(model, name, at)
                                .unwrap_or((m.opacity, m.draw_order));
                            Some(Command::SetMeshDrawOrder {
                                name: name.clone(),
                                draw_order: cur + delta,
                            })
                        })
                        .collect();
                    command = Some(Command::Batch { commands });
                }
            }
        });
    });
    ui.horizontal(|ui| {
        if button(ui, &tr(&ctx, "inspector-bulk-show"), Variant::Secondary).clicked() {
            let commands = meshes
                .iter()
                .map(|name| Command::SetMeshVisible {
                    name: name.clone(),
                    visible: true,
                })
                .collect();
            command = Some(Command::Batch { commands });
        }
        if button(ui, &tr(&ctx, "inspector-bulk-hide"), Variant::Secondary).clicked() {
            let commands = meshes
                .iter()
                .map(|name| Command::SetMeshVisible {
                    name: name.clone(),
                    visible: false,
                })
                .collect();
            command = Some(Command::Batch { commands });
        }
    });
    // Bulk Clipping Masks multi-picker.
    let mask_owned = pickers::mask_items(model, meshes);
    if !mask_owned.is_empty() {
        section_header(ui, &tr(&ctx, "inspector-masks"));
        let borrowed = pickers::borrow_items(&mask_owned);
        if let Some((chosen, checked)) = tsukumoe_ui::multi_picker(
            ui,
            ("multi-mesh-masks", "bulk"),
            &tr(&ctx, "inspector-masks-edit"),
            &tr(&ctx, "inspector-masks"),
            &borrowed,
            &|mask_name| {
                let Some(mask_id) = model.meshes().find(mask_name) else {
                    return false;
                };
                meshes.iter().all(|n| {
                    model
                        .meshes()
                        .find(n)
                        .and_then(|id| model.meshes().get(id))
                        .is_some_and(|m| m.masks.contains(&mask_id))
                })
            },
        ) {
            let commands: Vec<Command> = meshes
                .iter()
                .filter_map(|name| {
                    let m = model.meshes().get(model.meshes().find(name)?)?;
                    let mut masks: Vec<String> = m
                        .masks
                        .iter()
                        .filter_map(|&id| model.meshes().name(id).map(str::to_owned))
                        .collect();
                    if checked {
                        if !masks.contains(&chosen) {
                            masks.push(chosen.clone());
                        }
                    } else {
                        masks.retain(|n| n != &chosen);
                    }
                    Some(Command::SetMeshMasks {
                        name: name.clone(),
                        masks,
                        inverted: m.mask_inverted,
                    })
                })
                .collect();
            if !commands.is_empty() {
                command = Some(Command::Batch { commands });
            }
        }
    }
    command
}

/// [`show_with`] with the parameters at the values `at` says: the opacity and
/// draw order of an element with keyforms are those it has there. An edit is
/// the base-shape command; the editor aims it at the keyform the sliders are on.
pub fn show_at(
    ui: &mut Ui,
    model: &Model,
    selection: Option<&Selection>,
    deformer: Option<&DeformerTool>,
    requests: &mut Requests,
    at: &dyn Fn(ParameterId) -> f32,
) -> Option<Command> {
    let ctx = ui.ctx().clone();
    let Some(selection) = selection else {
        hint(ui, tr(&ctx, "inspector-none"));
        return None;
    };
    let mut command = None;
    egui::ScrollArea::vertical()
        .id_salt("inspector-scroll")
        .auto_shrink(false)
        .show(ui, |ui| {
            command = show_at_inner(ui, ctx.clone(), model, selection, deformer, requests, at);
        });
    command
}

fn show_at_inner(
    ui: &mut Ui,
    ctx: egui::Context,
    model: &Model,
    selection: &Selection,
    deformer: Option<&DeformerTool>,
    requests: &mut Requests,
    at: &dyn Fn(ParameterId) -> f32,
) -> Option<Command> {
    let mut command = None;
    match selection {
        Selection::Bone(name) => {
            let id = model.bones().find(name)?;
            section_header(ui, name);
            if let Some(parent) = model
                .bones()
                .get(id)?
                .parent
                .and_then(|p| model.bones().name(p))
            {
                hint(ui, parent.to_owned());
            }
        }
        Selection::Glue(name) => {
            let g = model
                .glues()
                .find(name)
                .and_then(|id| model.glues().get(id))?;
            section_header(ui, name);
            let mesh = |id| model.meshes().name(id).unwrap_or("?");
            hint(ui, format!("{} / {}", mesh(g.mesh_a), mesh(g.mesh_b)));
            hint(
                ui,
                format!("{}: {}", tr(&ctx, "inspector-glue-nodes"), g.nodes.len()),
            );
            let intensity = crate::keyed::glue_intensity(model, name, at).unwrap_or(g.intensity);
            form_row(ui, &tr(&ctx, "inspector-glue-intensity"), |ui| {
                if let Some((v, ended)) = live_field(
                    ui,
                    intensity,
                    0.0..=1.0,
                    0.005,
                    &tr(&ctx, "inspector-glue-intensity"),
                    None,
                ) {
                    requests.live = Some(Live {
                        key: format!("{name}/glue-intensity"),
                        ended,
                    });
                    if let Some(v) = v {
                        command = Some(Command::SetGlueIntensity {
                            name: name.clone(),
                            intensity: v,
                        });
                    }
                }
            });
            if !g.nodes.is_empty() {
                form_row(ui, &tr(&ctx, "inspector-glue-weights"), |ui| {
                    let count = g.nodes.len();
                    let make_nodes = |weight_at: &dyn Fn(usize, f32) -> f32| {
                        g.nodes
                            .iter()
                            .enumerate()
                            .map(|(i, n)| tsukumoe_core::rig::GlueNode {
                                index_a: n.index_a,
                                index_b: n.index_b,
                                weight: weight_at(i, n.weight).clamp(0.0, 1.0),
                            })
                            .collect()
                    };
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .small_button(tr(&ctx, "inspector-glue-weight-even"))
                            .clicked()
                        {
                            command = Some(Command::SetGlueNodes {
                                name: name.clone(),
                                nodes: make_nodes(&|_, _| 0.5),
                            });
                        }
                        if ui
                            .small_button(tr(&ctx, "inspector-glue-weight-ramp-a"))
                            .clicked()
                        {
                            let denom = (count.saturating_sub(1)).max(1) as f32;
                            command = Some(Command::SetGlueNodes {
                                name: name.clone(),
                                nodes: make_nodes(&|i, _| {
                                    if count <= 1 { 0.5 } else { i as f32 / denom }
                                }),
                            });
                        }
                        if ui
                            .small_button(tr(&ctx, "inspector-glue-weight-ramp-b"))
                            .clicked()
                        {
                            let denom = (count.saturating_sub(1)).max(1) as f32;
                            command = Some(Command::SetGlueNodes {
                                name: name.clone(),
                                nodes: make_nodes(&|i, _| {
                                    if count <= 1 {
                                        0.5
                                    } else {
                                        1.0 - (i as f32 / denom)
                                    }
                                }),
                            });
                        }
                        if ui
                            .small_button(tr(&ctx, "inspector-glue-weight-invert"))
                            .clicked()
                        {
                            command = Some(Command::SetGlueNodes {
                                name: name.clone(),
                                nodes: make_nodes(&|_, w| 1.0 - w),
                            });
                        }
                    });
                });
                egui::ScrollArea::vertical()
                    .id_salt(("inspector-glue-nodes", name))
                    .max_height(200.0)
                    .show(ui, |ui| {
                        for (idx, node) in g.nodes.iter().enumerate() {
                            let label = format!("#{idx} ({}↔{})", node.index_a, node.index_b);
                            form_row(ui, &label, |ui| {
                                if let Some((v, ended)) =
                                    live_field(ui, node.weight, 0.0..=1.0, 0.01, &label, Some(0.5))
                                {
                                    requests.live = Some(Live {
                                        key: format!("{name}/glue-node-{idx}"),
                                        ended,
                                    });
                                    if let Some(v) = v {
                                        let mut nodes = g.nodes.clone();
                                        nodes[idx].weight = v;
                                        command = Some(Command::SetGlueNodes {
                                            name: name.clone(),
                                            nodes,
                                        });
                                    }
                                }
                            });
                        }
                    });
            }
        }
        Selection::Part(name) => {
            let part_id = model.parts().find(name)?;
            let p = model.parts().get(part_id)?;
            section_header(ui, name);
            let parent_name = p.parent.and_then(|pid| model.parts().name(pid).map(str::to_owned));
            part_row(
                ui,
                &ctx,
                model,
                ("part-parent", name),
                "tree-set-parent-part",
                parent_name.clone(),
                None,
                Some(part_id),
                true,
                parent_name.map(Selection::Part),
                vec![Selection::Part(name.clone())],
                requests,
            );
            let mut vis = p.visible;
            ui.horizontal(|ui| {
                if checkbox(ui, &mut vis, &tr(&ctx, "inspector-visible")).changed() {
                    command = Some(Command::SetPartVisible {
                        name: name.clone(),
                        visible: vis,
                    });
                }
                if let Some(mut locked) = requests.locked_state
                    && checkbox(ui, &mut locked, &tr(&ctx, "inspector-locked")).changed()
                {
                    requests.set_locked = Some((vec![Selection::Part(name.clone())], locked));
                }
            });
            form_row(ui, &tr(&ctx, "inspector-opacity"), |ui| {
                if let Some((v, ended)) = live_field(
                    ui,
                    p.opacity,
                    0.0..=1.0,
                    0.005,
                    &tr(&ctx, "inspector-opacity"),
                    Some(1.0),
                ) {
                    requests.live = Some(Live {
                        key: format!("{name}/opacity"),
                        ended,
                    });
                    if let Some(v) = v {
                        command = Some(Command::SetPartOpacity {
                            name: name.clone(),
                            opacity: v,
                        });
                    }
                }
            });
        }
        Selection::Mesh(name) => {
            let id = model.meshes().find(name)?;
            let mesh = model.meshes().get(id)?;
            section_header(ui, name);
            let part = model.parts().name(mesh.part).map(str::to_owned);
            part_row(
                ui,
                &ctx,
                model,
                ("mesh-part", name),
                "inspector-part",
                part.clone(),
                None,
                None,
                false,
                part.map(Selection::Part),
                vec![Selection::Mesh(name.clone())],
                requests,
            );
            parent_deformer_row(
                ui,
                &ctx,
                model,
                ("mesh-parent", name),
                mesh.parent,
                None,
                &[],
                vec![Target::Mesh(name.clone())],
                requests,
            );
            if let Some(binding) = param_ops::binding_of(
                model,
                &tsukumoe_core::command::ElementRef::Mesh { name: name.clone() },
            ) {
                let axes: Vec<&str> = binding
                    .axes()
                    .iter()
                    .filter_map(|a| model.parameters().name(a.parameter))
                    .collect();
                info_row(ui, &tr(&ctx, "inspector-bound"), &axes.join(", "));
            }
            info_row(
                ui,
                &tr(&ctx, "inspector-vertices"),
                &mesh.positions.len().to_string(),
            );
            info_row(
                ui,
                &tr(&ctx, "inspector-triangles"),
                &(mesh.indices.len() / 3).to_string(),
            );
            let (opacity, draw_order) = crate::keyed::mesh_attrs(model, name, at)
                .unwrap_or((mesh.opacity, mesh.draw_order));
            let mut vis = mesh.visible;
            ui.horizontal(|ui| {
                if checkbox(ui, &mut vis, &tr(&ctx, "inspector-visible")).changed() {
                    command = Some(Command::SetMeshVisible {
                        name: name.clone(),
                        visible: vis,
                    });
                }
                if let Some(mut locked) = requests.locked_state
                    && checkbox(ui, &mut locked, &tr(&ctx, "inspector-locked")).changed()
                {
                    requests.set_locked = Some((vec![Selection::Mesh(name.clone())], locked));
                }
            });
            form_row(ui, &tr(&ctx, "inspector-opacity"), |ui| {
                if let Some((v, ended)) = live_field(
                    ui,
                    opacity,
                    0.0..=1.0,
                    0.005,
                    &tr(&ctx, "inspector-opacity"),
                    Some(1.0),
                ) {
                    requests.live = Some(Live {
                        key: format!("{name}/mesh-opacity"),
                        ended,
                    });
                    if let Some(v) = v {
                        command = Some(Command::SetMeshOpacity {
                            name: name.clone(),
                            opacity: v,
                        });
                    }
                }
            });
            form_row(ui, &tr(&ctx, "inspector-draw-order"), |ui| {
                let max_order = 1000.0_f32.max(draw_order + 200.0);
                if let Some((v, ended)) = live_field(
                    ui,
                    draw_order,
                    0.0..=max_order,
                    1.0,
                    &tr(&ctx, "inspector-draw-order"),
                    None,
                ) {
                    requests.live = Some(Live {
                        key: format!("{name}/draw-order"),
                        ended,
                    });
                    if let Some(v) = v {
                        command = Some(Command::SetMeshDrawOrder {
                            name: name.clone(),
                            draw_order: v,
                        });
                    }
                }
            });
            if let Some(c) = order_buttons(ui, &ctx, model, name, at) {
                command = Some(c);
            }
            let (multiply, screen) = crate::keyed::mesh_colors(model, name, at)
                .unwrap_or((mesh.multiply_color, mesh.screen_color));
            for (key, current, multiply_row) in [
                ("inspector-multiply-color", multiply, true),
                ("inspector-screen-color", screen, false),
            ] {
                if let Some((rgb, ended)) = color_row(ui, &ctx, name, key, current) {
                    requests.live = Some(Live {
                        key: format!("{name}/{key}"),
                        ended,
                    });
                    if let Some(rgb) = rgb {
                        let (multiply_color, screen_color) = if multiply_row {
                            (rgb, screen)
                        } else {
                            (multiply, rgb)
                        };
                        command = Some(Command::SetMeshColors {
                            name: name.clone(),
                            multiply_color,
                            screen_color,
                        });
                    }
                }
            }
            if let Some(c) = blend_row(ui, &ctx, name, mesh.blend_mode) {
                command = Some(c);
            }
            let mut ds = mesh.double_sided;
            if checkbox(ui, &mut ds, &tr(&ctx, "inspector-double-sided")).changed() {
                command = Some(Command::SetMeshDoubleSided {
                    name: name.clone(),
                    double_sided: ds,
                });
            }
            form_row(ui, &tr(&ctx, "inspector-texture"), |ui| {
                let model_max = model
                    .meshes()
                    .iter()
                    .map(|(_, _, m)| m.texture)
                    .max()
                    .unwrap_or(0);
                let max_tex = if requests.texture_count > 0 {
                    (requests.texture_count as u32 - 1).max(mesh.texture)
                } else {
                    model_max.max(mesh.texture)
                };
                let draft_id = Id::unique(("inspector-tex", name));
                let mut tex = ui.data(|d| d.get_temp::<u32>(draft_id)).unwrap_or(mesh.texture);
                let r = ui
                    .add(
                        egui::DragValue::new(&mut tex)
                            .range(0..=max_tex)
                            .clamp_existing_to_range(false),
                    )
                    .accessible_name(tr(&ctx, "inspector-texture"));
                if r.changed() {
                    ui.data_mut(|d| d.insert_temp(draft_id, tex));
                }
                if r.drag_stopped() || r.lost_focus() {
                    ui.data_mut(|d| d.remove::<u32>(draft_id));
                    if tex != mesh.texture {
                        command = Some(Command::SetMeshTexture {
                            name: name.clone(),
                            texture: tex,
                        });
                    }
                }
            });
            if let Some(c) = mask_rows(ui, &ctx, model, name, requests) {
                command = Some(c);
            }
        }
        Selection::Warp(name) => {
            let id = model.warps().find(name)?;
            let w = model.warps().get(id)?;
            section_header(ui, name);
            let part = model.parts().name(w.part).map(str::to_owned);
            part_row(
                ui,
                &ctx,
                model,
                ("warp-part", name),
                "inspector-part",
                part.clone(),
                None,
                None,
                false,
                part.map(Selection::Part),
                vec![Selection::Warp(name.clone())],
                requests,
            );
            parent_deformer_row(
                ui,
                &ctx,
                model,
                ("warp-parent", name),
                w.parent,
                None,
                &[tsukumoe_core::rig::DeformerRef::Warp(id)],
                vec![Target::Deformer(name.clone())],
                requests,
            );
            ui.horizontal(|ui| {
                if reset_button(ui, &ctx) {
                    requests.reset = true;
                }
                if let Some(mut locked) = requests.locked_state
                    && checkbox(ui, &mut locked, &tr(&ctx, "inspector-locked")).changed()
                {
                    requests.set_locked = Some((vec![Selection::Warp(name.clone())], locked));
                }
            });
            if let Some(opacity) = crate::keyed::deformer_opacity(model, name, at) {
                form_row(ui, &tr(&ctx, "inspector-opacity"), |ui| {
                    if let Some(v) = commit_field(
                        ui,
                        &format!("{name}/deformer-opacity"),
                        opacity,
                        0.0..=1.0,
                        0.005,
                        &tr(&ctx, "inspector-opacity"),
                        Some(1.0),
                    ) {
                        requests.opacity = Some((name.clone(), v));
                    }
                });
            }
            form_row(ui, &tr(&ctx, "inspector-grid"), |ui| {
                let rows_id = Id::unique(("inspector-warp-rows", name));
                let cols_id = Id::unique(("inspector-warp-cols", name));
                let mut rows = ui.data(|d| d.get_temp::<u32>(rows_id)).unwrap_or(w.rows);
                let mut cols = ui.data(|d| d.get_temp::<u32>(cols_id)).unwrap_or(w.columns);
                let r = ui
                    .add(
                        egui::DragValue::new(&mut rows)
                            .range(1..=32u32.max(w.rows))
                            .clamp_existing_to_range(false),
                    )
                    .accessible_name(tr(&ctx, "deformer-warp-rows"));
                ui.label("\u{d7}");
                let c = ui
                    .add(
                        egui::DragValue::new(&mut cols)
                            .range(1..=32u32.max(w.columns))
                            .clamp_existing_to_range(false),
                    )
                    .accessible_name(tr(&ctx, "deformer-warp-columns"));
                if r.changed() {
                    ui.data_mut(|d| d.insert_temp(rows_id, rows));
                }
                if c.changed() {
                    ui.data_mut(|d| d.insert_temp(cols_id, cols));
                }
                if r.drag_stopped() || r.lost_focus() || c.drag_stopped() || c.lost_focus() {
                    ui.data_mut(|d| {
                        d.remove::<u32>(rows_id);
                        d.remove::<u32>(cols_id);
                    });
                    if rows != w.rows || cols != w.columns {
                        command = Some(Command::SetWarpGridSize {
                            name: name.clone(),
                            rows,
                            columns: cols,
                        });
                    }
                }
            });
            let oob = crate::deformer_ops::children_out_of_bounds(model, name);
            if oob > 0 {
                tsukumoe_ui::badge(
                    ui,
                    &tsukumoe_ui::tr_args(
                        &ctx,
                        "inspector-warp-oob",
                        &[("count", tsukumoe_ui::Arg::from(oob))],
                    ),
                    tsukumoe_ui::Tone::Warning,
                );
            }
            if w.keyforms.is_none()
                && tsukumoe_ui::button(
                    ui,
                    &tr(&ctx, "inspector-warp-fit"),
                    tsukumoe_ui::Variant::Secondary,
                )
                .clicked()
            {
                requests.fit_warp = Some(name.clone());
            }
            let mut bezier = w.bezier;
            if checkbox(ui, &mut bezier, &tr(&ctx, "inspector-bezier")).changed() {
                command = Some(Command::SetWarpBezier {
                    name: name.clone(),
                    bezier,
                });
            }
            // The selected control points, in the parent's space (the stored base).
            let total_points = deformer
                .filter(|t| t.deformer() == Some(name.as_str()))
                .map_or(0, |t| t.points().len());
            let selected: Vec<u32> = deformer
                .filter(|t| t.deformer() == Some(name.as_str()))
                .map(|t| t.points().iter().copied().take(8).collect())
                .unwrap_or_default();
            let shape =
                crate::keyed::warp_stored(model, name, at).unwrap_or_else(|| w.base_points.clone());
            for i in selected {
                let Some(&p) = shape.get(i as usize) else {
                    continue;
                };
                let pt_label = tr(&ctx, "inspector-point");
                form_row(ui, &format!("{pt_label} {i}"), |ui| {
                    ui.columns(2, |cols| {
                        for (axis, axis_name, original) in
                            [(0usize, "X", p[0]), (1, "Y", p[1])]
                        {
                            let key = format!("{name}/point{i}/{axis}");
                            let acc = format!("{pt_label} {i} {axis_name}");
                            if let Some(v) = commit_field(
                                &mut cols[axis],
                                &key,
                                original,
                                f32::MIN..=f32::MAX,
                                0.01,
                                &acc,
                                None,
                            ) {
                                let mut points = shape.clone();
                                points[i as usize][axis] = v;
                                command = Some(Command::SetWarpBasePoints {
                                    name: name.clone(),
                                    points,
                                });
                            }
                        }
                    });
                });
            }
            if total_points > 8 {
                hint(
                    ui,
                    tr_args(
                        &ctx,
                        "inspector-points-more",
                        &[("count", Arg::from(total_points - 8))],
                    ),
                );
            }
        }
        Selection::Rotation(name) => {
            let id = model.rotations().find(name)?;
            let r = model.rotations().get(id)?;
            section_header(ui, name);
            let part = model.parts().name(r.part).map(str::to_owned);
            part_row(
                ui,
                &ctx,
                model,
                ("rot-part", name),
                "inspector-part",
                part.clone(),
                None,
                None,
                false,
                part.map(Selection::Part),
                vec![Selection::Rotation(name.clone())],
                requests,
            );
            parent_deformer_row(
                ui,
                &ctx,
                model,
                ("rot-parent", name),
                r.parent,
                None,
                &[tsukumoe_core::rig::DeformerRef::Rotation(id)],
                vec![Target::Deformer(name.clone())],
                requests,
            );
            ui.horizontal(|ui| {
                if reset_button(ui, &ctx) {
                    requests.reset = true;
                }
                if let Some(mut locked) = requests.locked_state
                    && checkbox(ui, &mut locked, &tr(&ctx, "inspector-locked")).changed()
                {
                    requests.set_locked = Some((vec![Selection::Rotation(name.clone())], locked));
                }
            });
            if let Some(opacity) = crate::keyed::deformer_opacity(model, name, at) {
                form_row(ui, &tr(&ctx, "inspector-opacity"), |ui| {
                    if let Some(v) = commit_field(
                        ui,
                        &format!("{name}/deformer-opacity"),
                        opacity,
                        0.0..=1.0,
                        0.005,
                        &tr(&ctx, "inspector-opacity"),
                        Some(1.0),
                    ) {
                        requests.opacity = Some((name.clone(), v));
                    }
                });
            } else {
                form_row(ui, &tr(&ctx, "inspector-opacity"), |ui| {
                    if let Some((v, ended)) = live_field(
                        ui,
                        r.base.opacity,
                        0.0..=1.0,
                        0.005,
                        &tr(&ctx, "inspector-opacity"),
                        Some(1.0),
                    ) {
                        requests.live = Some(Live {
                            key: format!("{name}/rot-base-opacity"),
                            ended,
                        });
                        if let Some(v) = v {
                            command = Some(Command::SetRotationOpacity {
                                name: name.clone(),
                                opacity: v,
                            });
                        }
                    }
                });
            }
            let base =
                RotationBase::of(&crate::keyed::rotation_stored(model, name, at).unwrap_or(r.base));
            for (key, field, original) in [
                ("inspector-origin-x", RotationField::OriginX, base.origin[0]),
                ("inspector-origin-y", RotationField::OriginY, base.origin[1]),
            ] {
                form_row(ui, &tr(&ctx, key), |ui| {
                    if let Some(v) = commit_field(
                        ui,
                        &format!("{name}/{key}"),
                        original,
                        f32::MIN..=f32::MAX,
                        0.01,
                        &tr(&ctx, key),
                        None,
                    ) {
                        let moved = with_field(base, field, v);
                        requests.move_axis = Some((name.clone(), moved.origin));
                    }
                });
            }
            for (key, field, original, range, speed, default) in [
                (
                    "inspector-angle",
                    RotationField::Angle,
                    base.angle_degrees,
                    -3600.0..=3600.0,
                    0.5,
                    Some(0.0),
                ),
                (
                    "inspector-scale",
                    RotationField::Scale,
                    base.scale,
                    0.01..=100.0,
                    0.01,
                    Some(1.0),
                ),
            ] {
                form_row(ui, &tr(&ctx, key), |ui| {
                    if let Some((v, ended)) =
                        live_field(ui, original, range, speed, &tr(&ctx, key), default)
                    {
                        requests.live = Some(Live {
                            key: format!("{name}/{key}"),
                            ended,
                        });
                        if let Some(v) = v {
                            command = Some(Command::SetRotationBase {
                                name: name.clone(),
                                base: with_field(base, field, v),
                            });
                        }
                    }
                });
            }
            for (key, field, on) in [
                (
                    "inspector-reflect-x",
                    RotationField::ReflectX,
                    base.reflect_x,
                ),
                (
                    "inspector-reflect-y",
                    RotationField::ReflectY,
                    base.reflect_y,
                ),
            ] {
                let mut flag = on;
                if checkbox(ui, &mut flag, &tr(&ctx, key)).changed() {
                    command = Some(Command::SetRotationBase {
                        name: name.clone(),
                        base: with_field(base, field, f32::from(u8::from(flag))),
                    });
                }
            }
        }
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;

    fn model() -> Model {
        let mut m = Model::new();
        m.apply(Command::AddParameter {
            name: "P".into(),
            min: 0.0,
            max: 1.0,
            default: 0.0,
            repeat: false,
        })
        .unwrap();
        m
    }

    #[test]
    fn nothing_selected_and_a_selected_parameter_render_without_commands() {
        let m = model();
        for selection in [None, Some(Selection::Part("gone".into()))] {
            let mut out = None;
            let mut h = Harness::new_ui(|ui| {
                tsukumoe_ui::init(ui.ctx());
                out = show(ui, &m, selection.as_ref(), None);
            });
            h.run();
            drop(h);
            assert!(out.is_none());
        }
    }

    fn deformer_model() -> Model {
        let mut m = Model::new();
        for command in [
            Command::AddPart {
                name: "P".into(),
                parent: None,
            },
            Command::AddWarpDeformer {
                name: "W".into(),
                part: "P".into(),
                parent: None,
                rows: 1,
                columns: 1,
                base_points: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            },
            Command::AddRotationDeformer {
                name: "R".into(),
                part: "P".into(),
                parent: None,
                base: RotationBase {
                    origin: [1.0, 2.0],
                    angle_degrees: 10.0,
                    scale: 1.5,
                    reflect_x: false,
                    reflect_y: false,
                },
            },
        ] {
            m.apply(command).unwrap();
        }
        m
    }

    #[test]
    fn choosing_a_blend_mode_sends_set_mesh_blend_mode() {
        use egui_kittest::kittest::Queryable;
        let mut m = Model::new();
        let tri = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        m.apply(Command::AddPart {
            name: "P".into(),
            parent: None,
        })
        .unwrap();
        m.apply(Command::AddMesh {
            name: "A".into(),
            part: "P".into(),
            positions: tri.clone(),
            uvs: tri,
            indices: vec![0, 1, 2],
        })
        .unwrap();
        let mut h = Harness::builder()
            .with_size(egui::vec2(300.0, 400.0))
            .build_ui_state(
                |ui, state: &mut (Model, Selection, Vec<Command>)| {
                    tsukumoe_ui::init(ui.ctx());
                    tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::En);
                    if let Some(c) = show(ui, &state.0, Some(&state.1), None) {
                        state.2.push(c);
                    }
                },
                (m, Selection::Mesh("A".into()), Vec::new()),
            );
        h.run();
        h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Blend mode")
            .click();
        h.run();
        h.get_by_label("Multiply").click();
        h.run();
        assert!(
            matches!(
                h.state().2.as_slice(),
                [Command::SetMeshBlendMode {
                    blend_mode: tsukumoe_core::rig::BlendMode::Multiply,
                    ..
                }]
            ),
            "{:?}",
            h.state().2
        );
    }

    #[test]
    fn typing_a_mesh_opacity_sends_set_mesh_opacity() {
        use egui_kittest::kittest::Queryable;
        let mut m = Model::new();
        let tri = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        for c in [
            Command::AddPart {
                name: "P".into(),
                parent: None,
            },
            Command::AddMesh {
                name: "A".into(),
                part: "P".into(),
                positions: tri.clone(),
                uvs: tri,
                indices: vec![0, 1, 2],
            },
        ] {
            m.apply(c).unwrap();
        }
        let mut h = Harness::builder()
            .with_size(egui::vec2(300.0, 400.0))
            .build_ui_state(
                |ui, state: &mut (Model, Selection, Vec<Command>)| {
                    tsukumoe_ui::init(ui.ctx());
                    tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::En);
                    if let Some(c) = show(ui, &state.0, Some(&state.1), None) {
                        state.2.push(c);
                    }
                },
                (m, Selection::Mesh("A".into()), Vec::new()),
            );
        h.run();
        let field = h.get_by_role_and_label(egui::accesskit::Role::SpinButton, "Opacity");
        field.click();
        h.run();
        h.get_by_role_and_label(egui::accesskit::Role::SpinButton, "Opacity")
            .type_text("0.3");
        h.run();
        h.key_press(egui::Key::Enter);
        h.run();
        assert!(
            matches!(h.state().2.as_slice(), [Command::SetMeshOpacity { opacity, .. }] if (*opacity - 0.3).abs() < 1e-4),
            "{:?}",
            h.state().2
        );
    }

    #[test]
    fn dragging_a_mesh_opacity_sends_set_mesh_opacity_when_released() {
        use egui_kittest::kittest::Queryable;
        let mut m = Model::new();
        let tri = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        for c in [
            Command::AddPart {
                name: "P".into(),
                parent: None,
            },
            Command::AddMesh {
                name: "A".into(),
                part: "P".into(),
                positions: tri.clone(),
                uvs: tri,
                indices: vec![0, 1, 2],
            },
        ] {
            m.apply(c).unwrap();
        }
        let mut h = Harness::builder()
            .with_size(egui::vec2(300.0, 400.0))
            .build_ui_state(
                |ui, state: &mut (Model, Selection, Vec<Command>)| {
                    tsukumoe_ui::init(ui.ctx());
                    tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::En);
                    if let Some(c) = show(ui, &state.0, Some(&state.1), None) {
                        state.2.push(c);
                    }
                },
                (m, Selection::Mesh("A".into()), Vec::new()),
            );
        h.run();
        let rect = h
            .get_by_role_and_label(egui::accesskit::Role::SpinButton, "Opacity")
            .rect();
        let from = rect.center();
        h.event(egui::Event::PointerMoved(from));
        h.run();
        h.event(egui::Event::PointerButton {
            pos: from,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        h.run();
        for step in 1..=10 {
            h.event(egui::Event::PointerMoved(
                from - egui::vec2(8.0 * step as f32, 0.0),
            ));
            h.run();
        }
        h.event(egui::Event::PointerButton {
            pos: from - egui::vec2(80.0, 0.0),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        h.run();
        // Each change is sent while dragging; the last one is below the start.
        let sent = &h.state().2;
        assert!(sent.len() > 1, "{sent:?}");
        assert!(
            matches!(sent.last(), Some(Command::SetMeshOpacity { opacity, .. }) if *opacity < 1.0),
            "{sent:?}"
        );
    }

    #[test]
    fn each_rotation_field_changes_only_itself() {
        let base = RotationBase {
            origin: [1.0, 2.0],
            angle_degrees: 10.0,
            scale: 1.5,
            reflect_x: false,
            reflect_y: false,
        };
        assert_eq!(
            with_field(base, RotationField::OriginX, 5.0).origin,
            [5.0, 2.0]
        );
        assert_eq!(
            with_field(base, RotationField::OriginY, 5.0).origin,
            [1.0, 5.0]
        );
        assert_eq!(
            with_field(base, RotationField::Angle, 45.0).angle_degrees,
            45.0
        );
        assert_eq!(with_field(base, RotationField::Scale, 2.0).scale, 2.0);
        assert!(with_field(base, RotationField::ReflectX, 1.0).reflect_x);
        assert!(!with_field(base, RotationField::ReflectY, 0.0).reflect_y);
        assert_eq!(with_field(base, RotationField::Angle, 10.0), base);
    }

    #[test]
    fn a_reflect_box_sends_the_new_base_and_a_warp_shows_its_points() {
        use egui_kittest::kittest::Queryable;
        let m = deformer_model();
        let mut h = Harness::builder()
            .with_size(egui::vec2(300.0, 300.0))
            .build_ui_state(
                |ui, state: &mut (Model, Selection, Option<Command>)| {
                    tsukumoe_ui::init(ui.ctx());
                    tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::En);
                    if let Some(c) = show(ui, &state.0, Some(&state.1), None) {
                        state.2 = Some(c);
                    }
                },
                (m, Selection::Rotation("R".into()), None),
            );
        h.run();
        h.get_by_label("Reflect X").click();
        h.run();
        let Some(Command::SetRotationBase { name, base }) = h.state().2.clone() else {
            panic!("the box sends SetRotationBase");
        };
        assert_eq!(name, "R");
        assert!(base.reflect_x && base.angle_degrees == 10.0 && base.origin == [1.0, 2.0]);
        // The warp shows editable grid division controls and the fit button.
        h.state_mut().1 = Selection::Warp("W".into());
        h.run();
        h.get_by_role_and_label(egui::accesskit::Role::SpinButton, "Warp rows");
        h.get_by_role_and_label(egui::accesskit::Role::SpinButton, "Warp columns");
        h.get_by_label("Fit to children");
    }

    #[test]
    fn the_reset_button_of_a_deformer_is_reported_and_other_selections_have_none() {
        use egui_kittest::kittest::Queryable;
        let m = deformer_model();
        let mut h = Harness::builder()
            .with_size(egui::vec2(300.0, 300.0))
            .build_ui_state(
                |ui, state: &mut (Model, Selection, bool)| {
                    tsukumoe_ui::init(ui.ctx());
                    tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::En);
                    let mut requests = Requests::default();
                    show_with(ui, &state.0, Some(&state.1), None, &mut requests);
                    state.2 |= requests.reset;
                },
                (m, Selection::Rotation("R".into()), false),
            );
        h.run();
        h.get_by_label("Reset").click();
        h.run();
        assert!(h.state().2);
        h.state_mut().2 = false;
        h.state_mut().1 = Selection::Warp("W".into());
        h.run();
        h.get_by_label("Reset").click();
        h.run();
        assert!(h.state().2);
        h.state_mut().2 = false;
        h.state_mut().1 = Selection::Part("P".into());
        h.run();
        assert!(h.query_by_label("Reset").is_none());
    }

    #[test]
    fn editing_the_origin_asks_for_an_axis_move_not_a_plain_command() {
        use egui_kittest::kittest::Queryable;
        let m = deformer_model();
        let mut h = Harness::builder()
            .with_size(egui::vec2(300.0, 300.0))
            .build_ui_state(
                |ui, state: &mut (Model, Selection, Requests, Option<Command>)| {
                    tsukumoe_ui::init(ui.ctx());
                    tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::En);
                    let mut requests = Requests::default();
                    let command = show_with(ui, &state.0, Some(&state.1), None, &mut requests);
                    if requests.move_axis.is_some() {
                        state.2 = requests;
                    }
                    if command.is_some() {
                        state.3 = command;
                    }
                },
                (
                    m,
                    Selection::Rotation("R".into()),
                    Requests::default(),
                    None,
                ),
            );
        h.run();
        h.get_all_by_label("Origin X").last().unwrap().click();
        h.run();
        h.get_all_by_label("Origin X")
            .last()
            .unwrap()
            .type_text("8");
        h.key_press(egui::Key::Enter);
        h.run();
        h.run();
        assert_eq!(h.state().2.move_axis, Some(("R".to_owned(), [8.0, 2.0])));
        assert!(
            h.state().3.is_none(),
            "no plain SetRotationBase for the origin"
        );
        // The angle is a plain edit.
        h.state_mut().2 = Requests::default();
        h.get_all_by_label("Angle").last().unwrap().click();
        h.run();
        h.get_all_by_label("Angle").last().unwrap().type_text("45");
        h.key_press(egui::Key::Enter);
        h.run();
        h.run();
        assert!(matches!(h.state().3, Some(Command::SetRotationBase { .. })));
        assert!(h.state().2.move_axis.is_none());
    }

    #[test]
    fn selecting_high_texture_or_draw_order_mesh_emits_no_command() {
        let mut m = Model::new();
        m.apply(Command::AddPart {
            name: "P".into(),
            parent: None,
        })
        .unwrap();
        let tri = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        m.apply(Command::AddMesh {
            name: "Layer120".into(),
            part: "P".into(),
            positions: tri.clone(),
            uvs: tri,
            indices: vec![0, 1, 2],
        })
        .unwrap();
        m.apply(Command::SetMeshTexture {
            name: "Layer120".into(),
            texture: 120,
        })
        .unwrap();
        m.apply(Command::SetMeshDrawOrder {
            name: "Layer120".into(),
            draw_order: 1500.0,
        })
        .unwrap();
        let mut h = Harness::builder()
            .with_size(egui::vec2(320.0, 480.0))
            .build_ui_state(
                |ui, state: &mut (Model, Vec<Command>)| {
                    tsukumoe_ui::init(ui.ctx());
                    tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::En);
                    let mut requests = Requests::default();
                    if let Some(cmd) = show_with(
                        ui,
                        &state.0,
                        Some(&Selection::Mesh("Layer120".into())),
                        None,
                        &mut requests,
                    ) {
                        state.1.push(cmd);
                    }
                },
                (m, Vec::new()),
            );
        h.run();
        h.run();
        assert!(
            h.state().1.is_empty(),
            "displaying inspector must never silently clamp texture/draw_order: {:?}",
            h.state().1
        );
    }

    #[test]
    fn inspector_edits_parent_and_multi_masks() {
        use egui_kittest::kittest::Queryable;
        let mut m = deformer_model();
        let tri = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        for name in ["MeshA", "Mask1", "Mask2"] {
            m.apply(Command::AddMesh {
                name: name.into(),
                part: "P".into(),
                positions: tri.clone(),
                uvs: tri.clone(),
                indices: vec![0, 1, 2],
            })
            .unwrap();
        }
        let mut h = Harness::builder()
            .with_size(egui::vec2(320.0, 640.0))
            .build_ui_state(
                |ui, state: &mut (Model, Requests, Vec<Command>)| {
                    tsukumoe_ui::init(ui.ctx());
                    tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::En);
                    let mut req = Requests::default();
                    if let Some(cmd) = show_with(
                        ui,
                        &state.0,
                        Some(&Selection::Mesh("MeshA".into())),
                        None,
                        &mut req,
                    ) {
                        state.0.apply(cmd.clone()).unwrap();
                        state.2.push(cmd);
                    }
                    if req.reparent.is_some() {
                        state.1.reparent = req.reparent;
                    }
                },
                (m, Requests::default(), Vec::new()),
            );
        h.run();
        // Pick parent deformer "W".
        h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Parent deformer")
            .click();
        h.run();
        h.get_by_role_and_label(egui::accesskit::Role::Button, "W")
            .click();
        h.run();
        assert_eq!(
            h.state().1.reparent,
            Some((vec![Target::Mesh("MeshA".into())], Some("W".into())))
        );
        // Open multi-mask picker and check two masks without reopening.
        h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Clipping masks")
            .click();
        h.run();
        h.get_by_label("Mask1").click();
        h.run();
        h.get_by_label("Mask2").click();
        h.run();
        let mesh = h
            .state()
            .0
            .meshes()
            .get(h.state().0.meshes().find("MeshA").unwrap())
            .unwrap();
        assert_eq!(mesh.masks.len(), 2);
    }
}
