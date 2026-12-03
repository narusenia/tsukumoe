// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The bone tool as plain state and functions: where the bones are, picking a
//! joint, placing and moving one, and painting bone weights on a mesh. Like
//! the other tools it never touches the model (ADR-0019): a drag only moves
//! the preview, and its release gives one command (`SetBoneBase`,
//! `SetBoneKeyform` or `SetMeshInfluences`). The viewport feeds pointer
//! positions, `panels::bone_overlay` draws.
//!
//! Bones are stored in the space of the parent deformer of the meshes they
//! skin (ADR-0021); [`space_of`] gives that space so they can be drawn and
//! picked where the picture shows them.

use std::collections::BTreeSet;

use tsukumoe_core::affine::Affine;
use tsukumoe_core::command::{BoneBase, BoneWeight, Command};
use tsukumoe_core::deformer_space::Space;
use tsukumoe_core::elements::{ParameterId, Point};
use tsukumoe_core::keyform_edit::sample_at;
use tsukumoe_core::model::Model;
use tsukumoe_core::rig::{BoneId, BoneTransform};

use crate::keyed::{self, Place};
use crate::mesh_tool::{Mapper, Op, ToolError};

/// A joint is picked within this many points of the pointer (default).
pub const PICK_RADIUS: f32 = 10.0;
/// A press that moves less than this many points is a click.
const DRAG_THRESHOLD: f32 = 3.0;
/// Most bones that drive one vertex.
const MAX_BONES: usize = 4;
/// A weight under this is dropped.
const MIN_WEIGHT: f32 = 1e-3;
/// The weight a full-strength stamp at the brush centre moves.
const STAMP: f32 = 0.35;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Select, move, and rotate joints.
    #[default]
    Bones,
    /// Click directly on canvas to place a bone chain.
    Add,
    /// Paint the weights of the picked bone on the picked mesh.
    Weights,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BrushKind {
    #[default]
    Add,
    Subtract,
    /// Pull the weight toward the average of the neighbours.
    Smooth,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Brush {
    /// In screen points.
    pub radius: f32,
    /// 0 to 1.
    pub strength: f32,
    pub kind: BrushKind,
}

impl Default for Brush {
    fn default() -> Self {
        Self {
            radius: 40.0,
            strength: 0.5,
            kind: BrushKind::Add,
        }
    }
}

/// One bone as the overlay draws it, in the drawing space.
#[derive(Clone, Debug, PartialEq)]
pub struct Joint {
    pub name: String,
    pub parent: Option<String>,
    pub at: Point,
}

/// The weights of every vertex of a mesh: bone names and weights.
pub type Weights = Vec<Vec<(String, f32)>>;

#[derive(Clone, Debug, PartialEq)]
enum Drag {
    /// A joint is being moved, from where the press began.
    Joint { name: String, start: [f32; 2] },
    /// A bone's rotation handle is being dragged around its screen origin.
    Rotate {
        name: String,
        origin_screen: [f32; 2],
        start_angle: f32,
        orig_rotation: f32,
        flipped_x: bool,
    },
    /// A stroke is painting `weights` on `mesh`.
    Stroke {
        mesh: String,
        weights: Weights,
        last: Option<[f32; 2]>,
    },
}

/// What the tool remembers between frames. Not saved, not in the history.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoneTool {
    pub mode: Mode,
    pub brush: Brush,
    /// The mesh whose weights are painted: the mesh chosen last.
    pub mesh: Option<String>,
    /// The bone whose weights are painted and under which a new bone goes:
    /// the bone chosen last.
    pub bone: Option<String>,
    drag: Option<Drag>,
    /// Where the pointer is now while a joint is dragged (screen).
    pointer: Option<[f32; 2]>,
    /// Explicit hit-test thresholds copied from editor options.
    pub tuning: crate::options::Tuning,
}

impl BoneTool {
    /// Drops references to meshes or bones that no longer exist in `model`,
    /// and cancels any in-flight drag gesture (e.g. after undo/redo).
    pub fn sanitize_model(&mut self, model: &Model) {
        self.drag = None;
        self.pointer = None;
        if self
            .mesh
            .as_deref()
            .is_some_and(|n| model.meshes().find(n).is_none())
        {
            self.mesh = None;
        }
        if self
            .bone
            .as_deref()
            .is_some_and(|n| model.bones().find(n).is_none())
        {
            self.bone = None;
        }
    }
}

fn p64(p: Point) -> [f64; 2] {
    [f64::from(p[0]), f64::from(p[1])]
}

fn pt(p: [f64; 2]) -> Point {
    [p[0] as f32, p[1] as f32]
}

/// The local transform of bone `id` with every parameter at `at`.
pub fn local_at(
    model: &Model,
    id: BoneId,
    at: &dyn Fn(ParameterId) -> f32,
) -> Option<BoneTransform> {
    let bone = model.bones().get(id)?;
    Some(match &bone.keyforms {
        Some(grid) => sample_at(model.bindings().get(grid.binding)?, &grid.keyforms, at),
        None => bone.base,
    })
}

/// Where bone `id` puts a point of its own space, in the space the roots are
/// in: the chain of parents applied, with an optional temporary transform override.
pub fn world_of_with_override(
    model: &Model,
    id: BoneId,
    at: &dyn Fn(ParameterId) -> f32,
    override_bone: Option<(&str, BoneBase)>,
) -> Option<Affine> {
    let mut chain = vec![id];
    while let Some(parent) = model.bones().get(*chain.last()?)?.parent {
        if chain.contains(&parent) {
            return None;
        }
        chain.push(parent);
    }
    let mut world = Affine::default();
    for &bone in chain.iter().rev() {
        let local = match override_bone {
            Some((ov_name, base)) if model.bones().name(bone) == Some(ov_name) => BoneTransform {
                translation: base.translation,
                rotation_degrees: base.rotation_degrees,
                scale: base.scale,
            },
            _ => local_at(model, bone, at)?,
        };
        world = world.then_after(&Affine::from_bone(&local));
    }
    Some(world)
}

/// Where bone `id` puts a point of its own space, in the space the roots are
/// in: the chain of parents applied.
pub fn world_of(model: &Model, id: BoneId, at: &dyn Fn(ParameterId) -> f32) -> Option<Affine> {
    world_of_with_override(model, id, at, None)
}

/// The space the bones of `mesh` are in: its parent deformer's space as the
/// picture shows it. The drawing space when there is no mesh or no parent.
pub fn space_of(model: &Model, mesh: Option<&str>, at: &dyn Fn(ParameterId) -> f32) -> Space {
    let parent = mesh
        .and_then(|n| model.meshes().get(model.meshes().find(n)?))
        .and_then(|m| m.parent);
    Space::of_at(model, parent, at).unwrap_or(Space::Drawing)
}

/// Every bone with the point its joint is at, in the drawing space, optionally
/// overriding one bone's local transform (e.g. during a live drag so descendants follow).
pub fn joints_with_override(
    model: &Model,
    space: &Space,
    at: &dyn Fn(ParameterId) -> f32,
    override_bone: Option<(&str, BoneBase)>,
) -> Vec<Joint> {
    model
        .bones()
        .iter()
        .filter_map(|(id, name, bone)| {
            let origin = world_of_with_override(model, id, at, override_bone)?.apply([0.0, 0.0]);
            Some(Joint {
                name: name.to_owned(),
                parent: bone
                    .parent
                    .and_then(|p| model.bones().name(p))
                    .map(str::to_owned),
                at: pt(space.to_world(p64(origin))),
            })
        })
        .collect()
}

/// Every bone with the point its joint is at, in the drawing space.
pub fn joints(model: &Model, space: &Space, at: &dyn Fn(ParameterId) -> f32) -> Vec<Joint> {
    joints_with_override(model, space, at, None)
}

/// Returns `(origin_world, handle_world)` for the active bone's rotation gizmo,
/// placing the handle along the bone's local +X direction at distance `radius_world`.
pub fn rotation_handle(
    model: &Model,
    space: &Space,
    name: &str,
    radius_world: f32,
    at: &dyn Fn(ParameterId) -> f32,
    override_bone: Option<(&str, BoneBase)>,
) -> Option<(Point, Point)> {
    let id = model.bones().find(name)?;
    let world = world_of_with_override(model, id, at, override_bone)?;
    let o_local = world.apply([0.0, 0.0]);
    let x_local = world.apply([1.0, 0.0]);
    let o_world = pt(space.to_world(p64(o_local)));
    let x_world = pt(space.to_world(p64(x_local)));
    let dx = x_world[0] - o_world[0];
    let dy = x_world[1] - o_world[1];
    let len = dx.hypot(dy);
    let (ux, uy) = if len > 1e-6 {
        (dx / len, dy / len)
    } else {
        (1.0, 0.0)
    };
    Some((o_world, [o_world[0] + ux * radius_world, o_world[1] + uy * radius_world]))
}

/// Command(s) to change `name`'s parent to `new_parent` while keeping its world
/// transform unchanged (when the bone has no keyforms).
pub fn reparent_preserving_world(
    model: &Model,
    name: &str,
    new_parent: Option<String>,
    at: &dyn Fn(ParameterId) -> f32,
) -> Option<Command> {
    let id = model.bones().find(name)?;
    let bone = model.bones().get(id)?;
    let reparent = Command::SetBoneParent {
        name: name.to_owned(),
        parent: new_parent.clone(),
    };
    if bone.keyforms.is_some() {
        return Some(reparent);
    }
    let world = world_of(model, id, at)?;
    let new_local = match new_parent.as_deref().and_then(|p| model.bones().find(p)) {
        Some(pid) => {
            let parent_inv = world_of(model, pid, at)?.inverse()?;
            parent_inv.then_after(&world)
        }
        None => world,
    };
    let origin = new_local.apply([0.0, 0.0]);
    let x_axis = new_local.apply([1.0, 0.0]);
    let y_axis = new_local.apply([0.0, 1.0]);
    let vx = [x_axis[0] - origin[0], x_axis[1] - origin[1]];
    let vy = [y_axis[0] - origin[0], y_axis[1] - origin[1]];
    let sx = vx[0].hypot(vx[1]).max(1e-4);
    let sy = vy[0].hypot(vy[1]).max(1e-4);
    let cross = vx[0] * vy[1] - vx[1] * vy[0];
    let sy = if cross < 0.0 { -sy } else { sy };
    let rot = vx[1].atan2(vx[0]).to_degrees();
    Some(Command::Batch {
        commands: vec![
            reparent,
            Command::SetBoneBase {
                name: name.to_owned(),
                base: BoneBase {
                    translation: origin,
                    rotation_degrees: rot,
                    scale: [sx, sy],
                },
            },
        ],
    })
}

fn dist(a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// The joint nearest to `screen` within [`PICK_RADIUS`].
pub fn pick_joint(joints: &[Joint], mapper: &Mapper, screen: [f32; 2]) -> Option<String> {
    pick_joint_with_radius(joints, mapper, screen, PICK_RADIUS)
}

/// The joint nearest to `screen` within `radius`.
pub fn pick_joint_with_radius(
    joints: &[Joint],
    mapper: &Mapper,
    screen: [f32; 2],
    radius: f32,
) -> Option<String> {
    joints
        .iter()
        .map(|j| (dist(mapper.to_screen(j.at), screen), j))
        .filter(|(d, _)| *d <= radius)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, j)| j.name.clone())
}

/// A name for a new bone that no bone has.
pub fn unique_name(model: &Model) -> String {
    (1..)
        .map(|n| format!("Bone{n}"))
        .find(|name| model.bones().find(name).is_none())
        .expect("endless range")
}

/// The base that puts the joint of a bone (a child of `parent`) at `world`
/// (drawing space), keeping `keep`'s rotation and scale. `None` when the
/// point cannot be mapped back.
fn base_at(
    model: &Model,
    space: &Space,
    parent: Option<BoneId>,
    world: Point,
    keep: BoneTransform,
    at: &dyn Fn(ParameterId) -> f32,
) -> Option<BoneBase> {
    let local = space.from_world(p64(world)).ok()?;
    let local = pt(local);
    let translation = match parent {
        Some(p) => world_of(model, p, at)?.inverse()?.apply(local),
        None => local,
    };
    Some(BoneBase {
        translation,
        rotation_degrees: keep.rotation_degrees,
        scale: keep.scale,
    })
}

/// The command that sets the transform of bone `name` as the sliders stand: a
/// bone with keyforms is edited at the key they are on.
pub fn set_command(
    model: &Model,
    name: &str,
    base: BoneBase,
    at: &dyn Fn(ParameterId) -> f32,
) -> Result<Op, ToolError> {
    let id = model
        .bones()
        .find(name)
        .ok_or(ToolError::Bone("bone-err-missing"))?;
    let has_keys = model.bones().get(id).is_some_and(|b| b.keyforms.is_some());
    let label = format!("bone_move: {name}");
    if !has_keys {
        return Ok((
            Command::SetBoneBase {
                name: name.to_owned(),
                base,
            },
            label,
        ));
    }
    match keyed::bone_place(model, name, at) {
        Some(Place::Key { key, .. }) => Ok((
            Command::SetBoneKeyform {
                name: name.to_owned(),
                key,
                base,
            },
            label,
        )),
        _ => Err(ToolError::Bone("param-err-not-on-key")),
    }
}

impl BoneTool {
    /// The joint being dragged and where the pointer is, for the preview.
    pub fn dragged_joint(&self) -> Option<(&str, [f32; 2])> {
        match (&self.drag, self.pointer) {
            (Some(Drag::Joint { name, .. }), Some(p)) => Some((name.as_str(), p)),
            _ => None,
        }
    }

    /// The weights being painted, for the overlay to show before they are
    /// committed.
    pub fn stroke(&self) -> Option<(&str, &Weights)> {
        match &self.drag {
            Some(Drag::Stroke { mesh, weights, .. }) => Some((mesh.as_str(), weights)),
            _ => None,
        }
    }

    /// True while a joint move or rotation drag is active.
    pub fn is_dragging_bone(&self) -> bool {
        matches!(self.drag, Some(Drag::Joint { .. } | Drag::Rotate { .. }))
    }

    /// Follows the selection: a mesh or bone chosen last becomes the target.
    /// One that is gone from the model is forgotten.
    pub fn follow(&mut self, model: &Model, mesh: Option<String>, bone: Option<String>) {
        if mesh.is_some() {
            self.mesh = mesh;
        }
        if bone.is_some() {
            self.bone = bone;
        }
        if self
            .mesh
            .as_deref()
            .is_some_and(|n| model.meshes().find(n).is_none())
        {
            self.mesh = None;
        }
        if self
            .bone
            .as_deref()
            .is_some_and(|n| model.bones().find(n).is_none())
        {
            self.bone = None;
        }
    }

    /// Syncs with the live viewport selection: clears `self.bone` when the user
    /// explicitly cleared the selection (`None`), while keeping `self.bone` when
    /// a mesh is selected so weight painting stays bound to both.
    pub fn sync_selection(
        &mut self,
        model: &Model,
        selection: Option<&crate::view::Selection>,
        last_mesh: Option<String>,
        last_bone: Option<String>,
    ) {
        if selection.is_none() {
            self.bone = None;
        }
        self.follow(model, last_mesh, last_bone);
    }

    pub fn cancel(&mut self) {
        self.drag = None;
        self.pointer = None;
    }

    /// A press that starts dragging the rotation handle of `self.bone` if `screen`
    /// is within reach.
    pub fn press_rotation_handle(
        &mut self,
        model: &Model,
        space: &Space,
        mapper: &Mapper,
        radius_world: f32,
        screen: [f32; 2],
        at: &dyn Fn(ParameterId) -> f32,
    ) -> bool {
        let Some(name) = self.bone.clone() else {
            return false;
        };
        let Some((o_world, h_world)) =
            rotation_handle(model, space, &name, radius_world, at, None)
        else {
            return false;
        };
        let h_screen = mapper.to_screen(h_world);
        let hit_radius = self.tuning.vertex_radius.max(PICK_RADIUS);
        if dist(h_screen, screen) > hit_radius {
            return false;
        }
        let Some(id) = model.bones().find(&name) else {
            return false;
        };
        let Some(local) = local_at(model, id, at) else {
            return false;
        };
        let o_screen = mapper.to_screen(o_world);
        let start_angle = (screen[1] - o_screen[1]).atan2(screen[0] - o_screen[0]);
        let flipped_x = mapper.view[2] < mapper.view[0];
        self.drag = Some(Drag::Rotate {
            name,
            origin_screen: o_screen,
            start_angle,
            orig_rotation: local.rotation_degrees,
            flipped_x,
        });
        self.pointer = Some(screen);
        true
    }

    /// A press that starts dragging the joint under `screen`, if any.
    pub fn press_joint(&mut self, joints: &[Joint], mapper: &Mapper, screen: [f32; 2]) -> bool {
        let radius = self.tuning.vertex_radius.max(PICK_RADIUS);
        match pick_joint_with_radius(joints, mapper, screen, radius) {
            Some(name) => {
                self.bone = Some(name.clone());
                self.drag = Some(Drag::Joint {
                    name,
                    start: screen,
                });
                self.pointer = Some(screen);
                true
            }
            None => false,
        }
    }

    /// The name of the bone currently being dragged (move or rotate).
    pub fn dragged_bone_name(&self) -> Option<&str> {
        match &self.drag {
            Some(Drag::Joint { name, .. } | Drag::Rotate { name, .. }) => Some(name.as_str()),
            _ => None,
        }
    }

    pub fn drag_to(&mut self, screen: [f32; 2]) {
        if self.drag.is_some() {
            self.pointer = Some(screen);
        }
    }

    /// Live preview `(bone_name, BoneBase)` while moving or rotating a bone.
    pub fn preview_base(
        &self,
        model: &Model,
        space: &Space,
        mapper: &Mapper,
        at: &dyn Fn(ParameterId) -> f32,
    ) -> Option<(String, BoneBase)> {
        let end = self.pointer?;
        match &self.drag {
            Some(Drag::Joint { name, start }) => {
                if dist(*start, end) < DRAG_THRESHOLD {
                    return None;
                }
                let id = model.bones().find(name)?;
                let bone = model.bones().get(id)?;
                let keep = local_at(model, id, at)?;
                let world = mapper.to_model(end);
                let base = base_at(model, space, bone.parent, world, keep, at)?;
                Some((name.clone(), base))
            }
            Some(Drag::Rotate {
                name,
                origin_screen,
                start_angle,
                orig_rotation,
                flipped_x,
            }) => {
                let id = model.bones().find(name)?;
                let keep = local_at(model, id, at)?;
                let cur_angle = (end[1] - origin_screen[1]).atan2(end[0] - origin_screen[0]);
                // Screen y goes down while model y goes up, so clockwise screen delta is negative model angle.
                let mut delta = -(cur_angle - *start_angle).to_degrees();
                if *flipped_x {
                    delta = -delta;
                }
                Some((
                    name.clone(),
                    BoneBase {
                        translation: keep.translation,
                        rotation_degrees: *orig_rotation + delta,
                        scale: keep.scale,
                    },
                ))
            }
            _ => None,
        }
    }

    /// The end of a joint move or rotation drag: the command that commits it, or
    /// nothing when the pointer did not move enough.
    pub fn release_joint(
        &mut self,
        model: &Model,
        space: &Space,
        mapper: &Mapper,
        at: &dyn Fn(ParameterId) -> f32,
    ) -> Option<Result<Op, ToolError>> {
        let preview = self.preview_base(model, space, mapper, at);
        let was_joint = matches!(self.drag, Some(Drag::Joint { .. } | Drag::Rotate { .. }));
        if !was_joint {
            return None;
        }
        let was_rotate = matches!(self.drag, Some(Drag::Rotate { .. }));
        self.drag = None;
        self.pointer = None;
        let (name, base) = preview?;
        let res = set_command(model, &name, base, at).map(|(cmd, label)| {
            let label = if was_rotate {
                format!("bone_rotate: {name}")
            } else {
                label
            };
            (cmd, label)
        });
        Some(res)
    }

    /// A click on empty ground: a new bone there, under `parent`.
    pub fn add_command(
        model: &Model,
        space: &Space,
        mapper: &Mapper,
        screen: [f32; 2],
        parent: Option<&str>,
        at: &dyn Fn(ParameterId) -> f32,
    ) -> Result<(String, Op), ToolError> {
        let parent_id = parent.and_then(|p| model.bones().find(p));
        let base = base_at(
            model,
            space,
            parent_id,
            mapper.to_model(screen),
            BoneTransform::default(),
            at,
        )
        .ok_or(ToolError::Bone("bone-err-space"))?;
        let name = unique_name(model);
        let command = Command::AddBone {
            name: name.clone(),
            parent: parent_id.and_then(|_| parent.map(str::to_owned)),
            base,
        };
        Ok((name.clone(), (command, format!("bone_add: {name}"))))
    }

    /// Starts or continues a stroke: stamps the brush directly at `screen`.
    pub fn stamp(
        &mut self,
        model: &Model,
        mesh: &str,
        bone: &str,
        vertices: &[[f32; 2]],
        screen: [f32; 2],
    ) {
        let fresh = !matches!(&self.drag, Some(Drag::Stroke { mesh: m, .. }) if m == mesh);
        if fresh {
            let Some(weights) = weights_of(model, mesh) else {
                return;
            };
            self.drag = Some(Drag::Stroke {
                mesh: mesh.to_owned(),
                weights,
                last: None,
            });
        }
        let brush = self.brush;
        let neighbours = neighbours_of(model, mesh);
        if let Some(Drag::Stroke { weights, last, .. }) = &mut self.drag {
            paint(weights, bone, vertices, &neighbours, screen, &brush);
            *last = Some(screen);
        }
    }

    /// Interactive drag stamping: stamps only when the pointer has moved by at
    /// least `spacing = (radius * 0.25).max(3.0)` since the previous stamp (and
    /// interpolates intermediate stamps on fast drags). Prevents infinite
    /// per-frame stamping while holding the pointer still.
    pub fn stamp_drag(
        &mut self,
        model: &Model,
        mesh: &str,
        bone: &str,
        vertices: &[[f32; 2]],
        screen: [f32; 2],
    ) {
        let fresh = !matches!(&self.drag, Some(Drag::Stroke { mesh: m, .. }) if m == mesh);
        if fresh {
            self.stamp(model, mesh, bone, vertices, screen);
            return;
        }
        let step = (self.brush.radius * 0.25).max(3.0);
        let Some(Drag::Stroke {
            weights,
            last: Some(prev),
            ..
        }) = &mut self.drag
        else {
            self.stamp(model, mesh, bone, vertices, screen);
            return;
        };
        let d = dist(*prev, screen);
        if d < step {
            return;
        }
        let brush = self.brush;
        let neighbours = neighbours_of(model, mesh);
        let count = ((d / step).floor() as usize).clamp(1, 16);
        let from = *prev;
        for i in 1..=count {
            let t = i as f32 / count as f32;
            let p = [
                from[0] + (screen[0] - from[0]) * t,
                from[1] + (screen[1] - from[1]) * t,
            ];
            paint(weights, bone, vertices, &neighbours, p, &brush);
        }
        *prev = screen;
    }

    /// The end of a stroke: the command that sets the weights it painted.
    pub fn release_stroke(&mut self) -> Option<Op> {
        let Some(Drag::Stroke { mesh, weights, .. }) = self.drag.take() else {
            return None;
        };
        Some(influences_op(&mesh, &weights, "bone_weights"))
    }
}

fn influences_op(mesh: &str, weights: &Weights, prefix: &str) -> Op {
    let influences = weights
        .iter()
        .map(|v| {
            v.iter()
                .map(|(bone, weight)| BoneWeight {
                    bone: bone.clone(),
                    weight: *weight,
                })
                .collect()
        })
        .collect();
    (
        Command::SetMeshInfluences {
            name: mesh.to_owned(),
            influences,
        },
        format!("{prefix}: {mesh}"),
    )
}

fn point_segment_dist_sq(p: Point, a: Point, b: Point) -> f32 {
    let ab = [b[0] - a[0], b[1] - a[1]];
    let len2 = ab[0] * ab[0] + ab[1] * ab[1];
    if len2 <= 1e-10 {
        let dx = p[0] - a[0];
        let dy = p[1] - a[1];
        return dx * dx + dy * dy;
    }
    let t = (((p[0] - a[0]) * ab[0] + (p[1] - a[1]) * ab[1]) / len2).clamp(0.0, 1.0);
    let q = [a[0] + ab[0] * t, a[1] + ab[1] * t];
    let dx = p[0] - q[0];
    let dy = p[1] - q[1];
    dx * dx + dy * dy
}

/// Assigns smooth inverse-distance-squared weights to `mesh` from all bones in
/// `model`, normalized to 1.0 per vertex (top `MAX_BONES`).
pub fn auto_weight(
    model: &Model,
    mesh: &str,
    at: &dyn Fn(ParameterId) -> f32,
) -> Result<Op, ToolError> {
    let m = model
        .meshes()
        .find(mesh)
        .and_then(|id| model.meshes().get(id))
        .ok_or(ToolError::Bone("bone-err-missing"))?;
    let bone_positions: Vec<(BoneId, String, Option<BoneId>, Point)> = model
        .bones()
        .iter()
        .filter_map(|(id, name, b)| {
            let p = world_of(model, id, at)?.apply([0.0, 0.0]);
            Some((id, name.to_owned(), b.parent, p))
        })
        .collect();
    if bone_positions.is_empty() {
        return Err(ToolError::Bone("bone-err-no-bones"));
    }
    // Build a segment for each bone (from itself to its first child, or a point if leaf).
    let segments: Vec<(String, Point, Point)> = bone_positions
        .iter()
        .map(|(id, name, _, pos)| {
            let tip = bone_positions
                .iter()
                .find(|(_, _, parent, _)| *parent == Some(*id))
                .map_or(*pos, |(_, _, _, cp)| *cp);
            (name.clone(), *pos, tip)
        })
        .collect();
    // Scale epsilon to the mesh extent so weighting works identically at any model scale.
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in &m.positions {
        min_x = min_x.min(p[0]);
        min_y = min_y.min(p[1]);
        max_x = max_x.max(p[0]);
        max_y = max_y.max(p[1]);
    }
    let diag = (max_x - min_x).hypot(max_y - min_y).max(1.0);
    let eps = (diag * 0.02).powi(2);
    let mut weights: Weights = Vec::with_capacity(m.positions.len());
    for &v in &m.positions {
        let mut scores: Vec<(String, f32)> = segments
            .iter()
            .map(|(name, a, b)| {
                let d2 = point_segment_dist_sq(v, *a, *b);
                (name.clone(), 1.0 / (d2 + eps))
            })
            .collect();
        scores.sort_by(|a, b| b.1.total_cmp(&a.1));
        scores.truncate(MAX_BONES);
        let sum: f32 = scores.iter().map(|(_, s)| *s).sum();
        if sum > 0.0 {
            for (_, s) in &mut scores {
                *s /= sum;
            }
            scores.retain(|(_, s)| *s >= MIN_WEIGHT);
            let sum2: f32 = scores.iter().map(|(_, s)| *s).sum();
            if sum2 > 0.0 {
                for (_, s) in &mut scores {
                    *s /= sum2;
                }
            }
        }
        weights.push(scores);
    }
    Ok(influences_op(mesh, &weights, "bone_auto_weight"))
}

/// Normalizes every weighted vertex of `mesh` so its bone weights sum to 1.0.
pub fn normalize_weights(model: &Model, mesh: &str) -> Result<Op, ToolError> {
    let mut weights = weights_of(model, mesh).ok_or(ToolError::Bone("bone-err-missing"))?;
    for v in &mut weights {
        v.retain(|(_, w)| *w >= MIN_WEIGHT);
        let sum: f32 = v.iter().map(|(_, w)| *w).sum();
        if sum > 0.0 {
            for (_, w) in v.iter_mut() {
                *w /= sum;
            }
        }
    }
    Ok(influences_op(mesh, &weights, "bone_normalize_weights"))
}

/// Clears all bone weights from `mesh`.
pub fn clear_weights(model: &Model, mesh: &str) -> Result<Op, ToolError> {
    let m = model
        .meshes()
        .find(mesh)
        .and_then(|id| model.meshes().get(id))
        .ok_or(ToolError::Bone("bone-err-missing"))?;
    let weights = vec![Vec::new(); m.positions.len()];
    Ok(influences_op(mesh, &weights, "bone_clear_weights"))
}

/// The bone weights of every vertex of `mesh` as the model has them: one empty
/// list per vertex when the mesh is not skinned yet.
pub fn weights_of(model: &Model, mesh: &str) -> Option<Weights> {
    let m = model.meshes().get(model.meshes().find(mesh)?)?;
    if m.influences.is_empty() {
        return Some(vec![Vec::new(); m.positions.len()]);
    }
    Some(
        m.influences
            .iter()
            .map(|inf| {
                inf.bones
                    .iter()
                    .zip(&inf.weights)
                    .filter_map(|(b, w)| Some((model.bones().name((*b)?)?.to_owned(), *w)))
                    .filter(|(_, w)| *w > 0.0)
                    .collect()
            })
            .collect(),
    )
}

/// For each vertex of `mesh`, the vertices it shares a triangle edge with.
pub fn neighbours_of(model: &Model, mesh: &str) -> Vec<Vec<u32>> {
    let Some(m) = model
        .meshes()
        .find(mesh)
        .and_then(|id| model.meshes().get(id))
    else {
        return Vec::new();
    };
    let mut sets: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); m.positions.len()];
    for tri in m.indices.as_chunks::<3>().0 {
        for (a, b) in [(0, 1), (1, 2), (2, 0)] {
            sets[tri[a] as usize].insert(tri[b]);
            sets[tri[b] as usize].insert(tri[a]);
        }
    }
    sets.into_iter().map(|s| s.into_iter().collect()).collect()
}

fn weight_of(list: &[(String, f32)], bone: &str) -> f32 {
    list.iter()
        .find(|(b, _)| b == bone)
        .map_or(0.0, |(_, w)| *w)
}

/// Sets the weight of `bone` in `list`. Others give way to keep the total at
/// most 1, and the smallest goes when there would be more than four bones.
fn set_weight(list: &mut Vec<(String, f32)>, bone: &str, weight: f32) {
    let weight = weight.clamp(0.0, 1.0);
    list.retain(|(b, _)| b != bone);
    let others: f32 = list.iter().map(|(_, w)| w).sum();
    if others > 1.0 - weight && others > 0.0 {
        let scale = (1.0 - weight).max(0.0) / others;
        for (_, w) in list.iter_mut() {
            *w *= scale;
        }
    }
    if weight >= MIN_WEIGHT {
        list.push((bone.to_owned(), weight));
    }
    list.retain(|(_, w)| *w >= MIN_WEIGHT);
    while list.len() > MAX_BONES {
        let weakest = list
            .iter()
            .enumerate()
            .filter(|(_, (b, _))| b != bone)
            .min_by(|a, b| a.1.1.total_cmp(&b.1.1))
            .map(|(i, _)| i);
        match weakest {
            Some(i) => {
                list.remove(i);
            }
            None => break,
        }
    }
}

/// One stamp of `brush` at `screen` on `weights`, for `bone`.
pub fn paint(
    weights: &mut Weights,
    bone: &str,
    vertices: &[[f32; 2]],
    neighbours: &[Vec<u32>],
    screen: [f32; 2],
    brush: &Brush,
) {
    let before: Vec<f32> = weights.iter().map(|w| weight_of(w, bone)).collect();
    for (i, v) in vertices.iter().enumerate().take(weights.len()) {
        let d = dist(*v, screen);
        if d > brush.radius {
            continue;
        }
        let t = 1.0 - d / brush.radius.max(1e-3);
        let amount = STAMP * brush.strength * t * t.sqrt();
        let now = before[i];
        let next = match brush.kind {
            BrushKind::Add => now + amount,
            BrushKind::Subtract => now - amount,
            BrushKind::Smooth => {
                let near = neighbours.get(i).map_or(&[][..], |n| &n[..]);
                if near.is_empty() {
                    continue;
                }
                let mean =
                    near.iter().map(|&n| before[n as usize]).sum::<f32>() / near.len() as f32;
                now + (mean - now) * (brush.strength * t).min(1.0)
            }
        };
        set_weight(&mut weights[i], bone, next);
    }
}

/// The weight of `bone` at every vertex, for the overlay's heat colours.
pub fn heat(weights: &Weights, bone: &str) -> Vec<f32> {
    weights.iter().map(|w| weight_of(w, bone)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1 model unit is 1 point; y goes up on screen.
    const MAPPER: Mapper = Mapper {
        origin: [0.0, 0.0],
        size: [100.0, 100.0],
        view: [0.0, 0.0, 100.0, 100.0],
    };

    fn screen(p: Point) -> [f32; 2] {
        MAPPER.to_screen(p)
    }

    fn base(x: f32, y: f32) -> BoneBase {
        BoneBase {
            translation: [x, y],
            rotation_degrees: 0.0,
            scale: [1.0, 1.0],
        }
    }

    fn model() -> Model {
        let mut m = Model::new();
        let steps = [
            Command::AddParameter {
                name: "P".into(),
                min: -1.0,
                max: 1.0,
                default: 0.0,
                repeat: false,
            },
            Command::AddPart {
                name: "Part".into(),
                parent: None,
            },
            Command::AddMesh {
                name: "Skin".into(),
                part: "Part".into(),
                positions: vec![[10.0, 10.0], [20.0, 10.0], [10.0, 20.0], [90.0, 90.0]],
                uvs: vec![[0.0, 0.0]; 4],
                indices: vec![0, 1, 2, 1, 2, 3],
            },
            Command::AddBone {
                name: "Root".into(),
                parent: None,
                base: base(10.0, 10.0),
            },
            Command::AddBone {
                name: "Arm".into(),
                parent: Some("Root".into()),
                base: base(5.0, 0.0),
            },
        ];
        for step in steps {
            m.apply(step).unwrap();
        }
        m
    }

    fn zero(_: ParameterId) -> f32 {
        0.0
    }

    fn near(a: Point, b: Point) -> bool {
        (a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3
    }

    #[test]
    fn a_child_joint_is_where_its_parents_chain_puts_it() {
        let m = model();
        let js = joints(&m, &Space::Drawing, &zero);
        let at = |n: &str| js.iter().find(|j| j.name == n).unwrap().at;
        assert!(near(at("Root"), [10.0, 10.0]));
        assert!(near(at("Arm"), [15.0, 10.0]));
        assert_eq!(
            js.iter()
                .find(|j| j.name == "Arm")
                .unwrap()
                .parent
                .as_deref(),
            Some("Root")
        );
    }

    #[test]
    fn the_nearest_joint_within_reach_is_picked() {
        let m = model();
        let js = joints(&m, &Space::Drawing, &zero);
        let near_root = screen([10.0, 10.0]);
        assert_eq!(
            pick_joint(&js, &MAPPER, [near_root[0] + 2.0, near_root[1]]).as_deref(),
            Some("Root")
        );
        assert_eq!(pick_joint(&js, &MAPPER, screen([50.0, 50.0])), None);
    }

    #[test]
    fn a_new_bone_takes_the_point_in_its_parents_space() {
        let m = model();
        let (name, (command, _)) = BoneTool::add_command(
            &m,
            &Space::Drawing,
            &MAPPER,
            screen([40.0, 30.0]),
            Some("Root"),
            &zero,
        )
        .unwrap();
        assert_eq!(name, "Bone1");
        let Command::AddBone { parent, base, .. } = &command else {
            panic!("an AddBone");
        };
        assert_eq!(parent.as_deref(), Some("Root"));
        assert!(
            near(base.translation, [30.0, 20.0]),
            "{:?}",
            base.translation
        );
        // A root takes the point itself.
        let (_, (command, _)) = BoneTool::add_command(
            &m,
            &Space::Drawing,
            &MAPPER,
            screen([40.0, 30.0]),
            None,
            &zero,
        )
        .unwrap();
        let Command::AddBone { parent, base, .. } = &command else {
            panic!("an AddBone");
        };
        assert!(parent.is_none() && near(base.translation, [40.0, 30.0]));
    }

    #[test]
    fn dragging_a_joint_moves_its_bone_and_a_short_press_does_nothing() {
        let m = model();
        let js = joints(&m, &Space::Drawing, &zero);
        let mut tool = BoneTool::default();
        let from = screen([15.0, 10.0]);
        assert!(tool.press_joint(&js, &MAPPER, from));
        tool.drag_to([from[0] + 1.0, from[1]]);
        assert!(
            tool.release_joint(&m, &Space::Drawing, &MAPPER, &zero)
                .is_none()
        );
        assert!(tool.press_joint(&js, &MAPPER, from));
        tool.drag_to(screen([30.0, 25.0]));
        let (command, _) = tool
            .release_joint(&m, &Space::Drawing, &MAPPER, &zero)
            .unwrap()
            .unwrap();
        let Command::SetBoneBase { name, base } = command else {
            panic!("a SetBoneBase");
        };
        assert_eq!(name, "Arm");
        assert!(near(base.translation, [20.0, 15.0]));
    }

    #[test]
    fn a_bone_with_keyforms_is_moved_at_its_key_and_refused_between_keys() {
        let mut m = model();
        m.apply(Command::BindParameter {
            parameter: "P".into(),
            elements: vec![tsukumoe_core::command::ElementRef::Bone { name: "Arm".into() }],
        })
        .unwrap();
        let (command, _) = set_command(&m, "Arm", base(9.0, 9.0), &zero).unwrap();
        assert!(matches!(command, Command::SetBoneKeyform { ref key, .. } if key == &[1]));
        m.apply(command).unwrap();
        let between = |_: ParameterId| 0.3;
        assert_eq!(
            set_command(&m, "Arm", base(1.0, 1.0), &between).unwrap_err(),
            ToolError::Bone("param-err-not-on-key")
        );
    }

    fn weights_with(entries: &[(&str, f32)]) -> Vec<(String, f32)> {
        entries.iter().map(|(b, w)| ((*b).to_owned(), *w)).collect()
    }

    fn brush(kind: BrushKind) -> Brush {
        Brush {
            radius: 20.0,
            strength: 1.0,
            kind,
        }
    }

    #[test]
    fn adding_raises_the_weight_in_reach_and_the_others_give_way() {
        let mut w: Weights = vec![weights_with(&[("Root", 1.0)]), Vec::new()];
        let vertices = [[0.0, 0.0], [90.0, 90.0]];
        for _ in 0..6 {
            paint(
                &mut w,
                "Arm",
                &vertices,
                &[],
                [0.0, 0.0],
                &brush(BrushKind::Add),
            );
        }
        assert!(weight_of(&w[0], "Arm") > 0.9);
        let total: f32 = w[0].iter().map(|(_, v)| v).sum();
        assert!(total <= 1.0 + 1e-4, "{total}");
        assert!(w[1].is_empty(), "out of reach");
    }

    #[test]
    fn subtracting_takes_the_weight_off_and_drops_the_bone_at_zero() {
        let mut w: Weights = vec![weights_with(&[("Arm", 0.5), ("Root", 0.3)])];
        for _ in 0..8 {
            paint(
                &mut w,
                "Arm",
                &[[0.0, 0.0]],
                &[],
                [0.0, 0.0],
                &brush(BrushKind::Subtract),
            );
        }
        assert_eq!(w[0], weights_with(&[("Root", 0.3)]));
    }

    #[test]
    fn smoothing_pulls_toward_the_neighbours() {
        let mut w: Weights = vec![
            Vec::new(),
            weights_with(&[("Arm", 1.0)]),
            weights_with(&[("Arm", 1.0)]),
        ];
        let neighbours = vec![vec![1, 2], vec![0], vec![0]];
        paint(
            &mut w,
            "Arm",
            &[[0.0, 0.0], [50.0, 50.0], [50.0, 50.0]],
            &neighbours,
            [0.0, 0.0],
            &brush(BrushKind::Smooth),
        );
        assert!(weight_of(&w[0], "Arm") > 0.0);
        assert_eq!(weight_of(&w[1], "Arm"), 1.0, "out of reach");
    }

    #[test]
    fn at_most_four_bones_stay_and_the_painted_one_is_not_the_one_dropped() {
        let mut list = weights_with(&[("A", 0.1), ("B", 0.2), ("C", 0.2), ("D", 0.2)]);
        set_weight(&mut list, "E", 0.2);
        assert_eq!(list.len(), 4);
        assert!(list.iter().any(|(b, _)| b == "E"));
        assert!(!list.iter().any(|(b, _)| b == "A"), "the weakest goes");
    }

    #[test]
    fn a_stroke_becomes_one_command_that_skins_the_mesh() {
        let mut m = model();
        let mut tool = BoneTool::default();
        let vertices: Vec<[f32; 2]> = [[10.0, 10.0], [20.0, 10.0], [10.0, 20.0], [90.0, 90.0]]
            .iter()
            .map(|&p| screen(p))
            .collect();
        for _ in 0..8 {
            tool.stamp(&m, "Skin", "Arm", &vertices, vertices[0]);
        }
        assert!(tool.stroke().is_some());
        let (command, _) = tool.release_stroke().unwrap();
        assert!(tool.stroke().is_none());
        m.apply(command).unwrap();
        let w = weights_of(&m, "Skin").unwrap();
        assert!(weight_of(&w[0], "Arm") > 0.9);
        assert!(w[3].is_empty());
        // The preview heat is the weight of the picked bone.
        assert!(heat(&w, "Arm")[0] > 0.9);
    }

    #[test]
    fn the_neighbours_follow_the_triangles() {
        let m = model();
        let n = neighbours_of(&m, "Skin");
        assert_eq!(n[0], vec![1, 2]);
        assert_eq!(n[3], vec![1, 2]);
    }

    #[test]
    fn the_tool_forgets_a_mesh_or_bone_that_is_gone() {
        let mut m = model();
        let mut tool = BoneTool::default();
        tool.follow(&m, Some("Skin".into()), Some("Arm".into()));
        assert_eq!(tool.bone.as_deref(), Some("Arm"));
        m.apply(Command::RemoveBone { name: "Arm".into() }).unwrap();
        tool.follow(&m, None, None);
        assert_eq!(tool.bone, None);
        assert_eq!(tool.mesh.as_deref(), Some("Skin"));
    }

    #[test]
    fn sync_selection_clears_bone_on_none_and_stamp_drag_respects_spacing() {
        let m = model();
        let mut tool = BoneTool::default();
        tool.sync_selection(
            &m,
            Some(&crate::view::Selection::Bone("Arm".into())),
            Some("Skin".into()),
            Some("Arm".into()),
        );
        assert_eq!(tool.bone.as_deref(), Some("Arm"));
        // Explicit deselection clears active bone so next click makes a new root bone.
        tool.sync_selection(&m, None, None, None);
        assert_eq!(tool.bone, None);
        assert_eq!(tool.mesh.as_deref(), Some("Skin"));

        // Holding pointer still during stamp_drag must NOT keep accumulating weight.
        let vertices: Vec<[f32; 2]> = [[10.0, 10.0], [20.0, 10.0], [10.0, 20.0], [90.0, 90.0]]
            .iter()
            .map(|&p| screen(p))
            .collect();
        tool.stamp(&m, "Skin", "Arm", &vertices, vertices[0]);
        let after_first = heat(tool.stroke().unwrap().1, "Arm")[0];
        for _ in 0..20 {
            tool.stamp_drag(&m, "Skin", "Arm", &vertices, vertices[0]);
        }
        let after_still = heat(tool.stroke().unwrap().1, "Arm")[0];
        assert!(
            (after_still - after_first).abs() < 1e-6,
            "holding pointer still should not keep stamping: {after_first} -> {after_still}"
        );
    }

    #[test]
    fn rotation_handle_and_auto_weight_and_reparent_preserve_world() {
        let mut m = model();
        // Rotate Root by 90 degrees via handle.
        let mut tool = BoneTool {
            bone: Some("Root".into()),
            ..BoneTool::default()
        };
        let (o_w, h_w) = rotation_handle(&m, &Space::Drawing, "Root", 20.0, &zero, None).unwrap();
        assert!(near(o_w, [10.0, 10.0]));
        assert!(near(h_w, [30.0, 10.0]));
        assert!(tool.press_rotation_handle(
            &m,
            &Space::Drawing,
            &MAPPER,
            20.0,
            screen(h_w),
            &zero,
        ));
        // Drag 90 deg CCW in model space (upward -> smaller screen y).
        tool.drag_to(screen([10.0, 30.0]));
        let (name, prev_base) = tool
            .preview_base(&m, &Space::Drawing, &MAPPER, &zero)
            .unwrap();
        assert_eq!(name, "Root");
        assert!(
            (prev_base.rotation_degrees - 90.0).abs() < 1.0,
            "{}",
            prev_base.rotation_degrees
        );
        let (cmd, _) = tool
            .release_joint(&m, &Space::Drawing, &MAPPER, &zero)
            .unwrap()
            .unwrap();
        m.apply(cmd).unwrap();

        // Reparent Arm to None: world position of Arm must remain identical!
        let before_world = world_of(&m, m.bones().find("Arm").unwrap(), &zero)
            .unwrap()
            .apply([0.0, 0.0]);
        let reparent = reparent_preserving_world(&m, "Arm", None, &zero).unwrap();
        m.apply(reparent).unwrap();
        let after_world = world_of(&m, m.bones().find("Arm").unwrap(), &zero)
            .unwrap()
            .apply([0.0, 0.0]);
        assert!(
            near(before_world, after_world),
            "reparenting should preserve world pos: {before_world:?} -> {after_world:?}"
        );

        // Auto-weight assigns normalized weights summing to 1.0; clear removes them.
        let (cmd, _) = auto_weight(&m, "Skin", &zero).unwrap();
        m.apply(cmd).unwrap();
        let w = weights_of(&m, "Skin").unwrap();
        for v in &w {
            let sum: f32 = v.iter().map(|(_, wt)| *wt).sum();
            assert!((sum - 1.0).abs() < 1e-3, "normalized sum {sum}");
        }
        let (cmd, _) = clear_weights(&m, "Skin").unwrap();
        m.apply(cmd).unwrap();
        assert!(weights_of(&m, "Skin").unwrap().iter().all(Vec::is_empty));
    }
}
