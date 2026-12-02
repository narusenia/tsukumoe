// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Edit commands and the only way to change a model: [`Model::apply`].
//!
//! Commands name elements by their persistent id, never by internal [`Id`],
//! so they survive a save and load (ADR-0019).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::arena::Id;
use crate::elements::{Parameter, Part, Point};
use crate::history::{Change, Edit, Editable, Record};
use crate::model::Model;
use crate::physics::{ChainJoint, Particle, Range};
use crate::playback::{ExpressionBlend, Segment};
use crate::rig::{
    ArtMesh, BlendMode, BoneTransform, DeformerRef, Glue, GlueNode, RotationDeformer,
    RotationKeyform, WarpDeformer,
};
use crate::settings::StandardRole;
use crate::table::InsertError;

mod bone;
mod expression;
mod keyform;
mod motion;
mod physics;
mod settings;
use crate::validate::ModelError;
use keyform::refused;
pub use physics::{PhysicsInputDef, PhysicsOutputDef};

/// An element a keyform grid can sit on: a mesh, a glue, or a warp or rotation
/// deformer (the deformers share one namespace, so only the name is needed).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ElementRef {
    Mesh { name: String },
    Deformer { name: String },
    Glue { name: String },
    Bone { name: String },
}

/// The base shape of a rotation deformer: origin, angle in degrees, scale and
/// reflections (the part of a rotation keyform that is not opacity).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RotationBase {
    pub origin: Point,
    pub angle_degrees: f32,
    pub scale: f32,
    #[serde(default)]
    pub reflect_x: bool,
    #[serde(default)]
    pub reflect_y: bool,
}

impl RotationBase {
    pub fn of(base: &RotationKeyform) -> Self {
        Self {
            origin: base.origin,
            angle_degrees: base.angle_degrees,
            scale: base.scale,
            reflect_x: base.reflect_x,
            reflect_y: base.reflect_y,
        }
    }

    fn apply_to(&self, base: &mut RotationKeyform) {
        base.origin = self.origin;
        base.angle_degrees = self.angle_degrees;
        base.scale = self.scale;
        base.reflect_x = self.reflect_x;
        base.reflect_y = self.reflect_y;
    }
}

/// The local transform of a bone: translation, angle in degrees and scale
/// (the parts of [`BoneTransform`], by value).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BoneBase {
    pub translation: Point,
    #[serde(default)]
    pub rotation_degrees: f32,
    #[serde(default = "unit_scale")]
    pub scale: Point,
}

fn unit_scale() -> Point {
    [1.0, 1.0]
}

impl BoneBase {
    pub fn of(base: &BoneTransform) -> Self {
        Self {
            translation: base.translation,
            rotation_degrees: base.rotation_degrees,
            scale: base.scale,
        }
    }

    pub fn transform(&self) -> BoneTransform {
        BoneTransform {
            translation: self.translation,
            rotation_degrees: self.rotation_degrees,
            scale: self.scale,
        }
    }

    /// Finite, and a scale that can be inverted.
    pub(crate) fn valid(&self) -> bool {
        let all = [
            self.translation[0],
            self.translation[1],
            self.rotation_degrees,
            self.scale[0],
            self.scale[1],
        ];
        all.iter().all(|v| v.is_finite()) && self.scale.iter().all(|v| v.abs() > 1e-6)
    }
}

/// One entry in a mutually exclusive pose group, referencing parts by name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PoseEntrySpec {
    pub part: String,
    #[serde(default)]
    pub linked: Vec<String>,
}

/// A model's pose definition (mutually exclusive part groups) by part name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PoseSpec {
    #[serde(default)]
    pub fade_in: f32,
    pub groups: Vec<Vec<PoseEntrySpec>>,
}

/// One bone's share of a vertex, the bone by name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BoneWeight {
    pub bone: String,
    pub weight: f32,
}

/// What a motion curve drives, by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MotionTarget {
    Parameter { name: String },
    PartOpacity { name: String },
}

/// An edit to a model. In JSON, `type` names the variant in snake case.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    /// Adds a parameter with a value range and default.
    AddParameter {
        name: String,
        min: f32,
        max: f32,
        default: f32,
        #[serde(default)]
        repeat: bool,
    },
    /// Removes a parameter by name.
    RemoveParameter { name: String },
    /// Changes the range and default of a parameter.
    SetParameterRange {
        name: String,
        min: f32,
        max: f32,
        default: f32,
    },
    /// Adds a part, optionally under a parent part.
    AddPart {
        name: String,
        #[serde(default)]
        parent: Option<String>,
    },
    /// Removes a part by name; fails while a mesh uses it.
    RemovePart { name: String },
    /// Sets the opacity of a part.
    SetPartOpacity { name: String, opacity: f32 },
    /// Shows or hides a part; a hidden part hides every mesh under it.
    SetPartVisible { name: String, visible: bool },
    /// Adds an art mesh to a part; positions and uvs are [x, y] pairs, indices are triangle vertex indices.
    AddMesh {
        name: String,
        part: String,
        positions: Vec<Point>,
        uvs: Vec<Point>,
        indices: Vec<u32>,
    },
    /// Removes an art mesh by name.
    RemoveMesh { name: String },
    /// Replaces the vertex positions of a mesh; the count must match its uvs.
    SetMeshPositions { name: String, positions: Vec<Point> },
    /// Replaces the vertices, UVs and triangles of a mesh at once; counts must match as in `add_mesh`. Fails if the vertex count changes while keyforms, bone influences, blend shapes or glue depend on the vertices.
    SetMeshGeometry {
        name: String,
        positions: Vec<Point>,
        uvs: Vec<Point>,
        indices: Vec<u32>,
    },
    /// Sets the texture index of a mesh.
    SetMeshTexture { name: String, texture: u32 },
    /// Sets how a mesh blends with what is behind it.
    SetMeshBlendMode { name: String, blend_mode: BlendMode },
    /// Sets the opacity of a mesh.
    SetMeshOpacity { name: String, opacity: f32 },
    /// Sets the draw order of a mesh (ascending order is back to front).
    SetMeshDrawOrder { name: String, draw_order: f32 },
    /// Sets the multiply and screen colors (RGB, 0 to 1) of a mesh; a mesh with
    /// keyforms is edited at a key by `SetMeshKeyformColors`.
    SetMeshColors {
        name: String,
        multiply_color: [f32; 3],
        screen_color: [f32; 3],
    },
    /// Replaces the UVs of a mesh; the count must match its positions.
    SetMeshUvs { name: String, uvs: Vec<Point> },
    /// Sets the meshes that clip a mesh (by name) and whether the clip is inverted; an empty list removes the clipping.
    SetMeshMasks {
        name: String,
        masks: Vec<String>,
        #[serde(default)]
        inverted: bool,
    },
    /// Shows or hides a mesh; a hidden mesh is not in the draw list.
    SetMeshVisible { name: String, visible: bool },
    /// Adds a warp deformer: a grid of `(rows + 1) * (columns + 1)` control points
    /// (row by row) in the space of its parent deformer, or in the drawing
    /// space without one. Deformer names are shared by warp and rotation deformers.
    AddWarpDeformer {
        name: String,
        part: String,
        #[serde(default)]
        parent: Option<String>,
        rows: u32,
        columns: u32,
        base_points: Vec<Point>,
    },
    /// Adds a rotation deformer with its base shape.
    AddRotationDeformer {
        name: String,
        part: String,
        #[serde(default)]
        parent: Option<String>,
        base: RotationBase,
    },
    /// Removes a deformer (warp or rotation) by name; fails while a mesh or a deformer hangs from it.
    RemoveDeformer { name: String },
    /// Sets the parent deformer of a deformer (`null` for none). The command
    /// does not convert coordinates (also not those of the keyforms); fails if
    /// it makes a cycle.
    SetDeformerParent {
        name: String,
        #[serde(default)]
        parent: Option<String>,
    },
    /// Sets the parent deformer of a mesh (`null` for none). The command does
    /// not convert coordinates (also not those of the keyforms).
    SetMeshParent {
        name: String,
        #[serde(default)]
        parent: Option<String>,
    },
    /// Replaces the base control points of a warp deformer; the count must stay `(rows + 1) * (columns + 1)`. Fails if it has keyforms.
    SetWarpBasePoints { name: String, points: Vec<Point> },
    /// Drops the remembered original grid of a warp deformer (its reset then
    /// goes back to an even grid over its current box). For when the space of
    /// the base points changed under it.
    ClearWarpRestPoints { name: String },
    /// Switches a warp deformer between bilinear and bicubic (through the
    /// grid points) interpolation.
    SetWarpBezier { name: String, bezier: bool },
    /// Changes the grid divisions of a warp deformer, resampling its base points,
    /// remembered rest grid, and all keyforms onto the new `(rows + 1) * (columns + 1)` grid.
    SetWarpGridSize {
        name: String,
        rows: u32,
        columns: u32,
    },
    /// Gives a parameter a new name. Expressions of drivers that read it are
    /// rewritten to the new name; everything else refers to it by id.
    RenameParameter { name: String, new_name: String },
    /// Turns the wrap-around of a parameter on or off.
    SetParameterRepeat { name: String, repeat: bool },
    /// Puts a parameter into a group (`None` takes it out of its group).
    SetParameterGroup { name: String, group: Option<String> },
    /// Moves a parameter to position `to` (counted from 0, clamped) in the
    /// parameter order.
    MoveParameter { name: String, to: usize },
    /// Puts every element that has keyforms on `from` onto `to` instead: the
    /// axis of `from` becomes an axis of `to` with the same keyforms, its keys
    /// scaled from the range of `from` to the range of `to`. Fails if an
    /// element is on both parameters, or nothing is on `from`.
    MoveParameterKeyforms { from: String, to: String },
    /// Binds elements without keyforms to a parameter: keys at its minimum,
    /// default and maximum (fewer when they coincide), every keyform a copy of
    /// the element's shape, so nothing drawn changes. Elements that get the
    /// same keys share one binding. An element that has keyforms already gets
    /// the parameter as one more axis (the last), every keyform of the new
    /// grid the old grid's value there, so nothing drawn changes. Fails for an
    /// element that is bound to the parameter already.
    BindParameter {
        parameter: String,
        elements: Vec<ElementRef>,
    },
    /// Takes elements off a parameter: the axis goes and the shape at the
    /// parameter's default is kept; with no axis left the keyforms go and that
    /// shape becomes the base shape.
    UnbindParameter {
        parameter: String,
        elements: Vec<ElementRef>,
    },
    /// Adds a key at `value` on the axis of `parameter` of the element's
    /// binding, filled with the interpolated shape (nothing drawn changes).
    /// Every element on that binding gets the key.
    AddParameterKey {
        parameter: String,
        value: f32,
        element: ElementRef,
    },
    /// Removes the key at exactly `value` (and its keyforms) from the axis of
    /// `parameter` of the element's binding, for every element on it. The last key stays.
    RemoveParameterKey {
        parameter: String,
        value: f32,
        element: ElementRef,
    },
    /// Replaces the key list of `parameter` on `element` only (resampling its
    /// keyforms and detaching it from any other elements sharing its binding).
    SetParameterKeys {
        parameter: String,
        element: ElementRef,
        keys: Vec<f32>,
    },
    /// Puts the axes of the element's binding in the order of `parameters`
    /// (every axis exactly once), for every element on that binding. The
    /// keyforms follow, so nothing drawn changes; only the order of the grid
    /// (the first axis changes slowest) and of the key indices.
    SetAxisOrder {
        element: ElementRef,
        parameters: Vec<String>,
    },
    /// Replaces one keyform of a mesh: the vertices, opacity and draw order at
    /// the key `key` (one key index per axis of its binding, in axis order).
    /// The colors of the keyform stay. Fails if the mesh has no keyforms or
    /// the key does not exist.
    SetMeshKeyform {
        name: String,
        key: Vec<usize>,
        positions: Vec<Point>,
        opacity: f32,
        draw_order: f32,
    },
    /// Replaces the multiply and screen colors of one keyform of a mesh; the
    /// shape, opacity and draw order of the keyform stay.
    SetMeshKeyformColors {
        name: String,
        key: Vec<usize>,
        multiply_color: [f32; 3],
        screen_color: [f32; 3],
    },
    /// Replaces one keyform of a warp deformer: the control points and opacity
    /// at the key `key` (one key index per axis of its binding).
    SetWarpKeyform {
        name: String,
        key: Vec<usize>,
        points: Vec<Point>,
        opacity: f32,
    },
    /// Replaces one keyform of a rotation deformer: the shape and opacity at
    /// the key `key` (one key index per axis of its binding).
    SetRotationKeyform {
        name: String,
        key: Vec<usize>,
        base: RotationBase,
        opacity: f32,
    },
    /// Replaces the base shape of a rotation deformer. Fails if it has keyforms.
    SetRotationBase { name: String, base: RotationBase },
    /// Adds a glue between two different meshes; `nodes` pair a vertex of `mesh_a` with one of `mesh_b`.
    AddGlue {
        name: String,
        mesh_a: String,
        mesh_b: String,
        nodes: Vec<GlueNode>,
        intensity: f32,
    },
    /// Removes a glue.
    RemoveGlue { name: String },
    /// Sets the base intensity of a glue. Fails if it has keyforms.
    SetGlueIntensity { name: String, intensity: f32 },
    /// Replaces the vertex pairs and weights of a glue. Each weight lies in `0..=1`.
    SetGlueNodes { name: String, nodes: Vec<GlueNode> },
    /// Replaces one keyform of a glue (the key is one index per axis of its binding).
    SetGlueKeyform {
        name: String,
        key: Vec<usize>,
        intensity: f32,
    },
    /// Renames a part. Everything that refers to it keeps pointing at it.
    RenamePart { name: String, new_name: String },
    /// Renames a mesh.
    RenameMesh { name: String, new_name: String },
    /// Renames a warp deformer. Warp and rotation deformers share their names.
    RenameWarp { name: String, new_name: String },
    /// Renames a rotation deformer.
    RenameRotation { name: String, new_name: String },
    /// Renames a glue.
    RenameGlue { name: String, new_name: String },
    /// Moves a mesh to another part.
    SetMeshPart { name: String, part: String },
    /// Moves a deformer (warp or rotation) to another part.
    SetDeformerPart { name: String, part: String },
    /// Sets the parent part of a part (`null` for none); fails if it makes a cycle.
    SetPartParent {
        name: String,
        #[serde(default)]
        parent: Option<String>,
    },
    /// Adds an empty motion (no curves). `duration` is in seconds.
    AddMotion {
        name: String,
        duration: f32,
        fps: f32,
        #[serde(default)]
        looped: bool,
    },
    /// Removes a motion by name.
    RemoveMotion { name: String },
    /// Renames a motion.
    RenameMotion { name: String, new_name: String },
    /// Sets the length, frame rate, loop flag and fades (seconds) of a motion.
    SetMotionTiming {
        name: String,
        duration: f32,
        fps: f32,
        looped: bool,
        fade_in: f32,
        fade_out: f32,
    },
    /// Adds a curve for a parameter or a part's opacity: one key at time 0,
    /// at the parameter's default (or opacity 1). Fails if the motion already
    /// has a curve for the target.
    AddMotionCurve {
        motion: String,
        target: MotionTarget,
    },
    /// Removes a curve of a motion by its index.
    RemoveMotionCurve { motion: String, curve: usize },
    /// Overrides (or, with `null`, clears the override of) the fades of one curve.
    SetMotionCurveFade {
        motion: String,
        curve: usize,
        #[serde(default)]
        fade_in: Option<f32>,
        #[serde(default)]
        fade_out: Option<f32>,
    },
    /// Replaces the keys of a curve: the first key and the segments after it.
    /// Times must not go back, and a Bezier's controls lie between the
    /// previous key and its end.
    SetMotionCurve {
        motion: String,
        curve: usize,
        start: Point,
        segments: Vec<Segment>,
    },
    /// Adds an expression with no items and the given fades (seconds).
    AddExpression {
        name: String,
        #[serde(default)]
        fade_in: f32,
        #[serde(default)]
        fade_out: f32,
    },
    /// Removes an expression by name.
    RemoveExpression { name: String },
    /// Renames an expression.
    RenameExpression { name: String, new_name: String },
    /// Sets the fades (seconds) of an expression.
    SetExpressionFade {
        name: String,
        fade_in: f32,
        fade_out: f32,
    },
    /// Sets what an expression does to a parameter: adds the item, or
    /// replaces the one for that parameter.
    SetExpressionParameter {
        expression: String,
        parameter: String,
        blend: ExpressionBlend,
        value: f32,
    },
    /// Removes the item of an expression for a parameter.
    RemoveExpressionParameter {
        expression: String,
        parameter: String,
    },
    /// Adds a pendulum group: a root and one particle, no inputs or outputs.
    AddPendulum { name: String },
    /// Removes a pendulum group by name.
    RemovePendulum { name: String },
    /// Renames a pendulum group.
    RenamePendulum { name: String, new_name: String },
    /// Replaces the inputs, outputs, particles and ranges of a pendulum group.
    /// Particle 0 is the root; an output's `particle` indexes `particles`.
    SetPendulum {
        name: String,
        inputs: Vec<PhysicsInputDef>,
        outputs: Vec<PhysicsOutputDef>,
        particles: Vec<Particle>,
        position_range: Range,
        angle_range: Range,
    },
    /// Adds a physics chain of three joints, no inputs or outputs.
    AddPhysicsChain { name: String },
    /// Removes a physics chain by name.
    RemovePhysicsChain { name: String },
    /// Renames a physics chain.
    RenamePhysicsChain { name: String, new_name: String },
    /// Replaces the joints, gravity, wind, inputs and outputs of a chain.
    SetPhysicsChain {
        name: String,
        joints: Vec<ChainJoint>,
        gravity: Point,
        wind: Point,
        inputs: Vec<PhysicsInputDef>,
        outputs: Vec<PhysicsOutputDef>,
    },
    /// Sets the title, author, license and notes of the model.
    SetModelInfo {
        #[serde(default)]
        title: String,
        #[serde(default)]
        author: String,
        #[serde(default)]
        license: String,
        #[serde(default)]
        notes: String,
    },
    /// Adds a hit area: a name for the region a mesh covers.
    AddHitArea { name: String, mesh: String },
    /// Removes a hit area by name.
    RemoveHitArea { name: String },
    /// Renames a hit area.
    RenameHitArea { name: String, new_name: String },
    /// Points a hit area at another mesh.
    SetHitAreaMesh { name: String, mesh: String },
    /// Names the parameter that plays a standard role; `None` clears the role.
    SetStandardParameter {
        role: StandardRole,
        #[serde(default)]
        parameter: Option<String>,
    },
    /// Adds a bone, optionally under a parent bone. Its transform is local to
    /// the parent (to the mesh's parent deformer for a root).
    AddBone {
        name: String,
        #[serde(default)]
        parent: Option<String>,
        base: BoneBase,
    },
    /// Removes a bone by name; fails while a bone or a mesh refers to it.
    RemoveBone { name: String },
    /// Renames a bone.
    RenameBone { name: String, new_name: String },
    /// Moves a bone under another bone, or to the top (`None`).
    SetBoneParent {
        name: String,
        #[serde(default)]
        parent: Option<String>,
    },
    /// Sets the base transform of a bone. Fails if it has keyforms.
    SetBoneBase { name: String, base: BoneBase },
    /// Replaces one keyform of a bone (the key is one index per axis of its binding).
    SetBoneKeyform {
        name: String,
        key: Vec<usize>,
        base: BoneBase,
    },
    /// Replaces the bone weights of every vertex of a mesh: for each vertex up
    /// to four bones and their weights (weights over 1 in total are scaled
    /// down when the mesh is evaluated, and what they leave under 1 stays
    /// with the vertex). An empty list takes the skin off the mesh.
    SetMeshInfluences {
        name: String,
        influences: Vec<Vec<BoneWeight>>,
    },
    /// Sets whether a mesh is rendered double-sided (disabling back-face culling).
    SetMeshDoubleSided { name: String, double_sided: bool },
    /// Sets the human-readable display name of a parameter.
    SetParameterDisplayName { name: String, display_name: String },
    /// Sets the base opacity of a rotation deformer (fails if it has keyforms).
    SetRotationOpacity { name: String, opacity: f32 },
    /// Adds a parameter expression driver writing to `output`.
    AddDriver {
        name: String,
        output: String,
        expression: String,
    },
    /// Replaces the expression of an existing parameter driver.
    SetDriverExpression { name: String, expression: String },
    /// Removes a parameter driver by name.
    RemoveDriver { name: String },
    /// Adds an additive blend shape targeting a mesh or warp deformer.
    AddBlendShape {
        name: String,
        target: ElementRef,
        parameter: String,
        keys: Vec<f32>,
        weights: Vec<f32>,
        deltas: Vec<Point>,
    },
    /// Updates the keys, weights, and deltas of an existing blend shape.
    SetBlendShape {
        name: String,
        keys: Vec<f32>,
        weights: Vec<f32>,
        deltas: Vec<Point>,
    },
    /// Removes a blend shape by name.
    RemoveBlendShape { name: String },
    /// Replaces (or clears with `None`) the model's mutually exclusive pose groups.
    SetPose {
        #[serde(default)]
        pose: Option<PoseSpec>,
    },
    /// Applies the commands in order as one undo step; if one fails, none
    /// of them is applied.
    Batch { commands: Vec<Command> },
}

#[derive(Debug, Clone, PartialEq)]
pub enum CommandError {
    NotFound {
        kind: &'static str,
        name: String,
    },
    AlreadyExists {
        kind: &'static str,
        name: String,
    },
    EmptyName {
        kind: &'static str,
    },
    /// The element has keyforms, whose coordinates this edit would invalidate.
    HasKeyforms {
        kind: &'static str,
        name: String,
    },
    /// The command does not apply to this element or value; `reason` is a
    /// short fixed key (`already-bound`, `not-bound`, `bad-key`, `no-such-key`,
    /// `last-key`, `not-an-identifier`, `bad-range`, `bad-count`, `too-many-bones`,
    /// `duplicate-bone`).
    Refused {
        name: String,
        reason: &'static str,
    },
    /// The command would leave the model with problems it did not have.
    Invalid(Vec<ModelError>),
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { kind, name } => write!(f, "no {kind} named '{name}'"),
            Self::AlreadyExists { kind, name } => write!(f, "{kind} '{name}' already exists"),
            Self::EmptyName { kind } => write!(f, "{kind} name is empty"),
            Self::HasKeyforms { kind, name } => {
                write!(
                    f,
                    "{kind} '{name}' has keyforms; its shape cannot be edited here"
                )
            }
            Self::Refused { name, reason } => write!(f, "'{name}': {reason}"),
            Self::Invalid(errors) => write!(f, "command would break the model: {errors:?}"),
        }
    }
}

impl std::error::Error for CommandError {}

impl Model {
    /// Applies `command` as one undoable step. On error the model is left
    /// exactly as it was.
    pub fn apply(&mut self, command: Command) -> Result<(), CommandError> {
        let mut changes = Vec::new();
        if let Err(error) = self.run(&command, &mut changes) {
            self.rollback(&changes);
            return Err(error);
        }
        let after = self.validate();
        if !after.is_empty() {
            // Only problems the command introduced count against it.
            self.rollback(&changes);
            let before = self.validate();
            let introduced: Vec<_> = after.into_iter().filter(|e| !before.contains(e)).collect();
            if !introduced.is_empty() {
                return Err(CommandError::Invalid(introduced));
            }
            for change in &changes {
                change.redo(self);
            }
        }
        self.history.undo.push(Record { command, changes });
        self.history.redo.clear();
        Ok(())
    }

    /// Reverts the last applied command. False if there is none.
    pub fn undo(&mut self) -> bool {
        let Some(record) = self.history.undo.pop() else {
            return false;
        };
        self.rollback(&record.changes);
        self.history.redo.push(record);
        true
    }

    /// Re-applies the last undone command. False if there is none.
    pub fn redo(&mut self) -> bool {
        let Some(record) = self.history.redo.pop() else {
            return false;
        };
        for change in &record.changes {
            change.redo(self);
        }
        self.history.undo.push(record);
        true
    }

    fn rollback(&mut self, changes: &[Change]) {
        for change in changes.iter().rev() {
            change.undo(self);
        }
    }

    fn run(&mut self, command: &Command, changes: &mut Vec<Change>) -> Result<(), CommandError> {
        match command {
            Command::AddParameter {
                name,
                min,
                max,
                default,
                repeat,
            } => {
                let mut parameter = Parameter::new(*min, *max, *default);
                parameter.repeat = *repeat;
                self.insert(changes, name, parameter)?;
            }
            Command::RemoveParameter { name } => {
                let id = self.resolve::<Parameter>(name)?;
                self.remove(changes, id);
            }
            Command::SetParameterRange {
                name,
                min,
                max,
                default,
            } => {
                let id = self.resolve::<Parameter>(name)?;
                self.modify(changes, id, |p| {
                    p.min = *min;
                    p.max = *max;
                    p.default = *default;
                });
            }
            Command::AddPart { name, parent } => {
                let parent = parent
                    .as_deref()
                    .map(|n| self.resolve::<Part>(n))
                    .transpose()?;
                self.insert(
                    changes,
                    name,
                    Part {
                        parent,
                        ..Part::default()
                    },
                )?;
            }
            Command::RemovePart { name } => {
                let id = self.resolve::<Part>(name)?;
                self.remove(changes, id);
            }
            Command::SetPartOpacity { name, opacity } => {
                let id = self.resolve::<Part>(name)?;
                self.modify(changes, id, |p| p.opacity = *opacity);
            }
            Command::SetPartVisible { name, visible } => {
                let id = self.resolve::<Part>(name)?;
                self.modify(changes, id, |p| p.visible = *visible);
            }
            Command::SetMeshTexture { name, texture } => {
                let id = self.resolve::<ArtMesh>(name)?;
                self.modify(changes, id, |m| m.texture = *texture);
            }
            Command::SetMeshBlendMode { name, blend_mode } => {
                let id = self.resolve::<ArtMesh>(name)?;
                self.modify(changes, id, |m| m.blend_mode = *blend_mode);
            }
            Command::SetMeshOpacity { name, opacity } => {
                let id = self.resolve::<ArtMesh>(name)?;
                self.modify(changes, id, |m| m.opacity = *opacity);
            }
            Command::SetMeshDrawOrder { name, draw_order } => {
                let id = self.resolve::<ArtMesh>(name)?;
                self.modify(changes, id, |m| m.draw_order = *draw_order);
            }
            Command::SetMeshColors {
                name,
                multiply_color,
                screen_color,
            } => {
                let id = self.resolve::<ArtMesh>(name)?;
                self.modify(changes, id, |m| {
                    m.multiply_color = *multiply_color;
                    m.screen_color = *screen_color;
                });
            }
            Command::SetMeshUvs { name, uvs } => {
                let id = self.resolve::<ArtMesh>(name)?;
                self.modify(changes, id, |m| m.uvs = uvs.clone());
            }
            Command::SetMeshMasks {
                name,
                masks,
                inverted,
            } => {
                let id = self.resolve::<ArtMesh>(name)?;
                let masks = masks
                    .iter()
                    .map(|n| self.resolve::<ArtMesh>(n))
                    .collect::<Result<Vec<_>, _>>()?;
                self.modify(changes, id, |m| {
                    m.masks = masks;
                    m.mask_inverted = *inverted;
                });
            }
            Command::SetMeshVisible { name, visible } => {
                let id = self.resolve::<ArtMesh>(name)?;
                self.modify(changes, id, |m| m.visible = *visible);
            }
            Command::SetMeshDoubleSided { name, double_sided } => {
                let id = self.resolve::<ArtMesh>(name)?;
                self.modify(changes, id, |m| m.double_sided = *double_sided);
            }
            Command::SetParameterDisplayName { name, display_name } => {
                let id = self.resolve::<Parameter>(name)?;
                self.modify(changes, id, |p| p.display_name = display_name.clone());
            }
            Command::SetRotationOpacity { name, opacity } => {
                let id = self.resolve::<RotationDeformer>(name)?;
                self.reject_keyforms::<RotationDeformer>(id, name, |d| d.keyforms.is_some())?;
                if !opacity.is_finite() || !(0.0..=1.0).contains(opacity) {
                    return Err(refused(name, "bad-range"));
                }
                self.modify(changes, id, |d| d.base.opacity = *opacity);
            }
            Command::AddDriver {
                name,
                output,
                expression,
            } => {
                let output = self.resolve::<Parameter>(output)?;
                let driver = crate::driver::Driver {
                    output,
                    expression: expression.clone(),
                };
                self.insert(changes, name, driver)?;
            }
            Command::SetDriverExpression { name, expression } => {
                let id = self.resolve::<crate::driver::Driver>(name)?;
                self.modify(changes, id, |d| d.expression = expression.clone());
            }
            Command::RemoveDriver { name } => {
                let id = self.resolve::<crate::driver::Driver>(name)?;
                self.remove(changes, id);
            }
            Command::AddBlendShape {
                name,
                target,
                parameter,
                keys,
                weights,
                deltas,
            } => {
                let target = match target {
                    ElementRef::Mesh { name: n } => {
                        crate::rig::BlendTarget::Mesh(self.resolve::<ArtMesh>(n)?)
                    }
                    ElementRef::Deformer { name: n } => {
                        crate::rig::BlendTarget::Warp(self.resolve::<WarpDeformer>(n)?)
                    }
                    _ => return Err(refused(name, "bad-target")),
                };
                let parameter = self.resolve::<Parameter>(parameter)?;
                let bs = crate::rig::BlendShape {
                    target,
                    parameter,
                    keys: keys.clone(),
                    weights: weights.clone(),
                    deltas: deltas.clone(),
                };
                self.insert(changes, name, bs)?;
            }
            Command::SetBlendShape {
                name,
                keys,
                weights,
                deltas,
            } => {
                let id = self.resolve::<crate::rig::BlendShape>(name)?;
                self.modify(changes, id, |bs| {
                    bs.keys = keys.clone();
                    bs.weights = weights.clone();
                    bs.deltas = deltas.clone();
                });
            }
            Command::RemoveBlendShape { name } => {
                let id = self.resolve::<crate::rig::BlendShape>(name)?;
                self.remove(changes, id);
            }
            Command::SetPose { pose } => {
                let next = match pose {
                    None => None,
                    Some(spec) => {
                        if !spec.fade_in.is_finite() || spec.fade_in < 0.0 {
                            return Err(refused("pose", "bad-range"));
                        }
                        let mut groups = Vec::with_capacity(spec.groups.len());
                        for group in &spec.groups {
                            let mut entries = Vec::with_capacity(group.len());
                            for entry in group {
                                let part = self.resolve::<Part>(&entry.part)?;
                                let mut linked = Vec::with_capacity(entry.linked.len());
                                for l in &entry.linked {
                                    linked.push(self.resolve::<Part>(l)?);
                                }
                                entries.push(crate::playback::PoseEntry { part, linked });
                            }
                            groups.push(entries);
                        }
                        Some(crate::playback::Pose {
                            fade_in: spec.fade_in,
                            groups,
                        })
                    }
                };
                let before = self.pose.clone();
                self.pose = next.clone();
                changes.push(Change::Pose(Box::new((before, next))));
            }
            Command::AddMesh {
                name,
                part,
                positions,
                uvs,
                indices,
            } => {
                let part = self.resolve::<Part>(part)?;
                let mesh = ArtMesh::new(part, positions.clone(), uvs.clone(), indices.clone());
                self.insert(changes, name, mesh)?;
            }
            Command::RemoveMesh { name } => {
                let id = self.resolve::<ArtMesh>(name)?;
                self.remove(changes, id);
            }
            Command::SetMeshPositions { name, positions } => {
                let id = self.resolve::<ArtMesh>(name)?;
                self.modify(changes, id, |m| m.positions = positions.clone());
            }
            Command::SetMeshGeometry {
                name,
                positions,
                uvs,
                indices,
            } => {
                let id = self.resolve::<ArtMesh>(name)?;
                let (old_positions, old_indices, has_keyforms, has_influences) = {
                    let m = self.meshes.get(id).expect("resolved above");
                    (
                        m.positions.clone(),
                        m.indices.clone(),
                        m.keyforms.is_some(),
                        !m.influences.is_empty(),
                    )
                };
                let count_changes = old_positions.len() != positions.len();
                let positions_change = count_changes || old_positions != *positions;
                // Glue nodes stay in range after a removal but would point at the wrong vertices.
                if count_changes {
                    let glued: Vec<_> = self
                        .glues
                        .iter()
                        .filter(|(_, _, g)| {
                            (g.mesh_a == id || g.mesh_b == id) && !g.nodes.is_empty()
                        })
                        .map(|(_, glue, _)| ModelError::GeometryMismatch {
                            owner: format!("glue '{glue}'"),
                            field: "nodes",
                        })
                        .collect();
                    if !glued.is_empty() {
                        return Err(CommandError::Invalid(glued));
                    }
                }
                let remap_bs: Vec<_> = if positions_change {
                    self.blend_shapes
                        .iter()
                        .filter(|(_, _, bs)| bs.target == crate::rig::BlendTarget::Mesh(id))
                        .map(|(bid, _, _)| bid)
                        .collect()
                } else {
                    Vec::new()
                };
                let needs_remap =
                    positions_change && (has_keyforms || has_influences || !remap_bs.is_empty());
                let mapping = needs_remap.then(|| {
                    crate::mesh_edit::barycentric_map(&old_positions, &old_indices, positions)
                });
                self.modify(changes, id, |m| {
                    m.positions = positions.clone();
                    m.uvs = uvs.clone();
                    m.indices = indices.clone();
                    if let Some(map) = &mapping {
                        if let Some(grid) = m.keyforms.as_mut() {
                            for kf in &mut grid.keyforms {
                                if kf.positions.len() == old_positions.len() {
                                    kf.positions = map
                                        .iter()
                                        .map(|&(v, w)| {
                                            [
                                                w[0] * kf.positions[v[0]][0]
                                                    + w[1] * kf.positions[v[1]][0]
                                                    + w[2] * kf.positions[v[2]][0],
                                                w[0] * kf.positions[v[0]][1]
                                                    + w[1] * kf.positions[v[1]][1]
                                                    + w[2] * kf.positions[v[2]][1],
                                            ]
                                        })
                                        .collect();
                                }
                            }
                        }
                        if !m.influences.is_empty() && m.influences.len() == old_positions.len() {
                            let old_inf = m.influences.clone();
                            m.influences = map
                                .iter()
                                .map(|&(v, w)| {
                                    let mut acc: Vec<(crate::rig::BoneId, f32)> = Vec::new();
                                    for k in 0..3 {
                                        let wk = w[k].max(0.0);
                                        if wk == 0.0 {
                                            continue;
                                        }
                                        let inf = old_inf[v[k]];
                                        for s in 0..4 {
                                            let Some(bone) = inf.bones[s] else { continue };
                                            let bw = inf.weights[s];
                                            if bw <= 0.0 {
                                                continue;
                                            }
                                            if let Some(slot) =
                                                acc.iter_mut().find(|(b, _)| *b == bone)
                                            {
                                                slot.1 += wk * bw;
                                            } else {
                                                acc.push((bone, wk * bw));
                                            }
                                        }
                                    }
                                    acc.retain(|(_, wt)| *wt > 1e-6);
                                    acc.sort_by(|a, b| b.1.total_cmp(&a.1));
                                    acc.truncate(4);
                                    let sum: f32 = acc.iter().map(|(_, wt)| *wt).sum();
                                    let mut out = crate::rig::VertexInfluences::default();
                                    if sum > 0.0 {
                                        for (slot, (bone, wt)) in acc.into_iter().enumerate() {
                                            out.bones[slot] = Some(bone);
                                            out.weights[slot] = wt / sum;
                                        }
                                    }
                                    out
                                })
                                .collect();
                        }
                    }
                });
                if let Some(map) = &mapping {
                    for bid in remap_bs {
                        self.modify(changes, bid, |bs| {
                            if bs.deltas.len() == old_positions.len() {
                                let old_deltas = bs.deltas.clone();
                                bs.deltas = map
                                    .iter()
                                    .map(|&(v, w)| {
                                        [
                                            w[0] * old_deltas[v[0]][0]
                                                + w[1] * old_deltas[v[1]][0]
                                                + w[2] * old_deltas[v[2]][0],
                                            w[0] * old_deltas[v[0]][1]
                                                + w[1] * old_deltas[v[1]][1]
                                                + w[2] * old_deltas[v[2]][1],
                                        ]
                                    })
                                    .collect();
                            }
                        });
                    }
                }
            }
            Command::AddWarpDeformer {
                name,
                part,
                parent,
                rows,
                columns,
                base_points,
            } => {
                self.check_deformer_name(name)?;
                let part = self.resolve::<Part>(part)?;
                let parent = self.resolve_parent(parent.as_deref())?;
                if *rows == 0 || *columns == 0 {
                    return Err(CommandError::Invalid(vec![ModelError::GeometryMismatch {
                        owner: format!("warp deformer '{name}'"),
                        field: "rows",
                    }]));
                }
                let warp = WarpDeformer {
                    part,
                    parent,
                    rows: *rows,
                    columns: *columns,
                    bezier: false,
                    base_points: base_points.clone(),
                    rest_points: Some(base_points.clone()),
                    keyforms: None,
                };
                self.insert(changes, name, warp)?;
            }
            Command::AddRotationDeformer {
                name,
                part,
                parent,
                base,
            } => {
                self.check_deformer_name(name)?;
                let part = self.resolve::<Part>(part)?;
                let parent = self.resolve_parent(parent.as_deref())?;
                let mut keyform = RotationKeyform::default();
                base.apply_to(&mut keyform);
                let rotation = RotationDeformer {
                    part,
                    parent,
                    base: keyform,
                    keyforms: None,
                };
                self.insert(changes, name, rotation)?;
            }
            Command::RemoveDeformer { name } => match self.resolve_deformer(name)? {
                DeformerRef::Warp(id) => self.remove(changes, id),
                DeformerRef::Rotation(id) => self.remove(changes, id),
            },
            Command::SetDeformerParent { name, parent } => {
                let parent = self.resolve_parent(parent.as_deref())?;
                match self.resolve_deformer(name)? {
                    DeformerRef::Warp(id) => {
                        // The points keep their numbers but not their space.
                        self.modify(changes, id, |d| {
                            d.parent = parent;
                            d.rest_points = None;
                        });
                    }
                    DeformerRef::Rotation(id) => {
                        self.modify(changes, id, |d| d.parent = parent);
                    }
                }
            }
            Command::SetMeshParent { name, parent } => {
                let parent = self.resolve_parent(parent.as_deref())?;
                let id = self.resolve::<ArtMesh>(name)?;
                self.modify(changes, id, |m| m.parent = parent);
            }
            Command::SetWarpBasePoints { name, points } => {
                let id = self.resolve::<WarpDeformer>(name)?;
                self.reject_keyforms::<WarpDeformer>(id, name, |d| d.keyforms.is_some())?;
                self.modify(changes, id, |d| d.base_points = points.clone());
            }
            Command::ClearWarpRestPoints { name } => {
                let id = self.resolve::<WarpDeformer>(name)?;
                self.modify(changes, id, |d| d.rest_points = None);
            }
            Command::SetWarpBezier { name, bezier } => {
                let id = self.resolve::<WarpDeformer>(name)?;
                self.modify(changes, id, |d| d.bezier = *bezier);
            }
            Command::SetWarpGridSize {
                name,
                rows,
                columns,
            } => {
                let id = self.resolve::<WarpDeformer>(name)?;
                if *rows == 0 || *columns == 0 || *rows > 64 || *columns > 64 {
                    return Err(CommandError::Invalid(vec![ModelError::GeometryMismatch {
                        owner: format!("warp deformer '{name}'"),
                        field: "rows",
                    }]));
                }
                let resample = |pts: &[Point], old_rows: u32, old_cols: u32, bezier: bool| {
                    let grid: Vec<[f64; 2]> = pts
                        .iter()
                        .map(|&p| [f64::from(p[0]), f64::from(p[1])])
                        .collect();
                    let mut out = Vec::with_capacity(((*rows + 1) * (*columns + 1)) as usize);
                    for r in 0..=*rows {
                        let v = f64::from(r) / f64::from(*rows);
                        for c in 0..=*columns {
                            let u = f64::from(c) / f64::from(*columns);
                            let p = if bezier {
                                crate::deformer_space::warp_forward_bezier(
                                    &grid,
                                    old_rows as usize,
                                    old_cols as usize,
                                    [u, v],
                                )
                            } else {
                                crate::deformer_space::warp_forward(
                                    &grid,
                                    old_rows as usize,
                                    old_cols as usize,
                                    [u, v],
                                )
                            };
                            out.push([p[0] as f32, p[1] as f32]);
                        }
                    }
                    out
                };
                self.modify(changes, id, |d| {
                    let (old_r, old_c, bezier) = (d.rows, d.columns, d.bezier);
                    if old_r == *rows && old_c == *columns {
                        return;
                    }
                    d.base_points = resample(&d.base_points, old_r, old_c, bezier);
                    if let Some(rest) = d.rest_points.as_mut() {
                        *rest = resample(rest, old_r, old_c, bezier);
                    }
                    if let Some(grid) = d.keyforms.as_mut() {
                        for kf in &mut grid.keyforms {
                            kf.points = resample(&kf.points, old_r, old_c, bezier);
                        }
                    }
                    d.rows = *rows;
                    d.columns = *columns;
                });
            }
            Command::SetRotationBase { name, base } => {
                let id = self.resolve::<RotationDeformer>(name)?;
                self.reject_keyforms::<RotationDeformer>(id, name, |d| d.keyforms.is_some())?;
                self.modify(changes, id, |d| base.apply_to(&mut d.base));
            }
            Command::AddGlue {
                name,
                mesh_a,
                mesh_b,
                nodes,
                intensity,
            } => {
                let (a, b) = (
                    self.resolve::<ArtMesh>(mesh_a)?,
                    self.resolve::<ArtMesh>(mesh_b)?,
                );
                if a == b {
                    return Err(refused(name, "same-mesh"));
                }
                if !intensity.is_finite() {
                    return Err(refused(name, "bad-range"));
                }
                let glue = Glue {
                    mesh_a: a,
                    mesh_b: b,
                    nodes: nodes.clone(),
                    intensity: *intensity,
                    keyforms: None,
                };
                self.insert(changes, name, glue)?;
            }
            Command::RemoveGlue { name } => {
                let id = self.resolve::<Glue>(name)?;
                self.remove(changes, id);
            }
            Command::SetGlueIntensity { name, intensity } => {
                let id = self.resolve::<Glue>(name)?;
                if !intensity.is_finite() {
                    return Err(refused(name, "bad-range"));
                }
                self.reject_keyforms::<Glue>(id, name, |g| g.keyforms.is_some())?;
                self.modify(changes, id, |g| g.intensity = *intensity);
            }
            Command::SetGlueNodes { name, nodes } => {
                let id = self.resolve::<Glue>(name)?;
                if !nodes
                    .iter()
                    .all(|n| n.weight.is_finite() && (0.0..=1.0).contains(&n.weight))
                {
                    return Err(refused(name, "bad-range"));
                }
                self.modify(changes, id, |g| g.nodes = nodes.clone());
            }
            Command::RenamePart { name, new_name } => {
                let id = self.resolve::<Part>(name)?;
                self.rename(changes, id, new_name)?;
            }
            Command::RenameMesh { name, new_name } => {
                let id = self.resolve::<ArtMesh>(name)?;
                self.rename(changes, id, new_name)?;
            }
            Command::RenameWarp { name, new_name } => {
                let id = self.resolve::<WarpDeformer>(name)?;
                if name != new_name {
                    self.check_deformer_name(new_name)?;
                }
                self.rename(changes, id, new_name)?;
            }
            Command::RenameRotation { name, new_name } => {
                let id = self.resolve::<RotationDeformer>(name)?;
                if name != new_name {
                    self.check_deformer_name(new_name)?;
                }
                self.rename(changes, id, new_name)?;
            }
            Command::RenameGlue { name, new_name } => {
                let id = self.resolve::<Glue>(name)?;
                self.rename(changes, id, new_name)?;
            }
            Command::SetMeshPart { name, part } => {
                let part = self.resolve::<Part>(part)?;
                let id = self.resolve::<ArtMesh>(name)?;
                self.modify(changes, id, |m| m.part = part);
            }
            Command::SetDeformerPart { name, part } => {
                let part = self.resolve::<Part>(part)?;
                match self.resolve_deformer(name)? {
                    DeformerRef::Warp(id) => self.modify(changes, id, |d| d.part = part),
                    DeformerRef::Rotation(id) => self.modify(changes, id, |d| d.part = part),
                }
            }
            Command::SetPartParent { name, parent } => {
                let parent = parent
                    .as_deref()
                    .map(|n| self.resolve::<Part>(n))
                    .transpose()?;
                let id = self.resolve::<Part>(name)?;
                self.modify(changes, id, |p| p.parent = parent);
            }
            Command::Batch { commands } => {
                for command in commands {
                    self.run(command, changes)?;
                }
            }
            Command::AddMotion { .. }
            | Command::RemoveMotion { .. }
            | Command::RenameMotion { .. }
            | Command::SetMotionTiming { .. }
            | Command::AddMotionCurve { .. }
            | Command::RemoveMotionCurve { .. }
            | Command::SetMotionCurveFade { .. }
            | Command::SetMotionCurve { .. } => self.run_motion(command, changes)?,
            Command::AddPendulum { .. }
            | Command::RemovePendulum { .. }
            | Command::RenamePendulum { .. }
            | Command::SetPendulum { .. }
            | Command::AddPhysicsChain { .. }
            | Command::RemovePhysicsChain { .. }
            | Command::RenamePhysicsChain { .. }
            | Command::SetPhysicsChain { .. } => self.run_physics(command, changes)?,
            Command::AddBone { .. }
            | Command::RemoveBone { .. }
            | Command::RenameBone { .. }
            | Command::SetBoneParent { .. }
            | Command::SetBoneBase { .. }
            | Command::SetMeshInfluences { .. } => self.run_bone(command, changes)?,
            Command::SetModelInfo { .. }
            | Command::AddHitArea { .. }
            | Command::RemoveHitArea { .. }
            | Command::RenameHitArea { .. }
            | Command::SetHitAreaMesh { .. }
            | Command::SetStandardParameter { .. } => self.run_settings(command, changes)?,
            Command::AddExpression { .. }
            | Command::RemoveExpression { .. }
            | Command::RenameExpression { .. }
            | Command::SetExpressionFade { .. }
            | Command::SetExpressionParameter { .. }
            | Command::RemoveExpressionParameter { .. } => self.run_expression(command, changes)?,
            Command::RenameParameter { .. }
            | Command::SetParameterRepeat { .. }
            | Command::SetParameterGroup { .. }
            | Command::MoveParameter { .. }
            | Command::MoveParameterKeyforms { .. }
            | Command::BindParameter { .. }
            | Command::UnbindParameter { .. }
            | Command::AddParameterKey { .. }
            | Command::SetAxisOrder { .. }
            | Command::RemoveParameterKey { .. }
            | Command::SetParameterKeys { .. }
            | Command::SetMeshKeyform { .. }
            | Command::SetMeshKeyformColors { .. }
            | Command::SetWarpKeyform { .. }
            | Command::SetGlueKeyform { .. }
            | Command::SetBoneKeyform { .. }
            | Command::SetRotationKeyform { .. } => self.run_keyform(command, changes)?,
        }
        Ok(())
    }

    /// A deformer by name: warp and rotation deformers share one namespace.
    fn resolve_deformer(&self, name: &str) -> Result<DeformerRef, CommandError> {
        if let Some(id) = self.warps.find(name) {
            Ok(DeformerRef::Warp(id))
        } else if let Some(id) = self.rotations.find(name) {
            Ok(DeformerRef::Rotation(id))
        } else {
            Err(CommandError::NotFound {
                kind: "deformer",
                name: name.to_owned(),
            })
        }
    }

    fn resolve_parent(&self, name: Option<&str>) -> Result<Option<DeformerRef>, CommandError> {
        name.map(|n| self.resolve_deformer(n)).transpose()
    }

    fn check_deformer_name(&self, name: &str) -> Result<(), CommandError> {
        if self.warps.find(name).is_some() || self.rotations.find(name).is_some() {
            return Err(CommandError::AlreadyExists {
                kind: "deformer",
                name: name.to_owned(),
            });
        }
        Ok(())
    }

    fn reject_keyforms<T: Editable>(
        &self,
        id: Id<T>,
        name: &str,
        has: impl Fn(&T) -> bool,
    ) -> Result<(), CommandError> {
        if T::table(self).get(id).is_some_and(has) {
            return Err(CommandError::HasKeyforms {
                kind: T::KIND,
                name: name.to_owned(),
            });
        }
        Ok(())
    }

    /// Gives an element a new name, keeping its id. History sees it as the
    /// removal of the old name and the insertion of the new one at the same id.
    fn rename<T: Editable>(
        &mut self,
        changes: &mut Vec<Change>,
        id: Id<T>,
        new_name: &str,
    ) -> Result<(), CommandError> {
        if new_name.is_empty() {
            return Err(CommandError::EmptyName { kind: T::KIND });
        }
        let table = T::table_mut(self);
        let Some(old) = table.name(id).map(str::to_owned) else {
            return Ok(());
        };
        if old == new_name {
            return Ok(());
        }
        if table.find(new_name).is_some() {
            return Err(CommandError::AlreadyExists {
                kind: T::KIND,
                name: new_name.to_owned(),
            });
        }
        let Some(value) = table.remove(id) else {
            return Ok(());
        };
        changes.push(T::change(Edit {
            id,
            name: old,
            before: Some(value.clone()),
            after: None,
        }));
        T::table_mut(self).put(id, new_name, value.clone());
        changes.push(T::change(Edit {
            id,
            name: new_name.to_owned(),
            before: None,
            after: Some(value),
        }));
        Ok(())
    }

    fn resolve<T: Editable>(&self, name: &str) -> Result<Id<T>, CommandError> {
        T::table(self)
            .find(name)
            .ok_or_else(|| CommandError::NotFound {
                kind: T::KIND,
                name: name.to_owned(),
            })
    }

    fn insert<T: Editable>(
        &mut self,
        changes: &mut Vec<Change>,
        name: &str,
        value: T,
    ) -> Result<Id<T>, CommandError> {
        let id = T::table_mut(self)
            .insert(name, value.clone())
            .map_err(|error| match error {
                InsertError::EmptyName => CommandError::EmptyName { kind: T::KIND },
                InsertError::DuplicateName => CommandError::AlreadyExists {
                    kind: T::KIND,
                    name: name.to_owned(),
                },
            })?;
        changes.push(T::change(Edit {
            id,
            name: name.to_owned(),
            before: None,
            after: Some(value),
        }));
        Ok(id)
    }

    fn remove<T: Editable>(&mut self, changes: &mut Vec<Change>, id: Id<T>) {
        let table = T::table_mut(self);
        let Some(name) = table.name(id).map(str::to_owned) else {
            return;
        };
        let Some(value) = table.remove(id) else {
            return;
        };
        changes.push(T::change(Edit {
            id,
            name,
            before: Some(value),
            after: None,
        }));
    }

    fn modify<T: Editable>(
        &mut self,
        changes: &mut Vec<Change>,
        id: Id<T>,
        edit: impl FnOnce(&mut T),
    ) {
        let table = T::table_mut(self);
        let Some(name) = table.name(id).map(str::to_owned) else {
            return;
        };
        let Some(value) = table.get_mut(id) else {
            return;
        };
        let before = value.clone();
        edit(value);
        let after = value.clone();
        changes.push(T::change(Edit {
            id,
            name,
            before: Some(before),
            after: Some(after),
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tri() -> (Vec<Point>, Vec<Point>, Vec<u32>) {
        let pts = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        (pts.clone(), pts, vec![0, 1, 2])
    }

    fn add_part(name: &str) -> Command {
        Command::AddPart {
            name: name.into(),
            parent: None,
        }
    }

    fn add_mesh(name: &str, part: &str) -> Command {
        let (positions, uvs, indices) = tri();
        Command::AddMesh {
            name: name.into(),
            part: part.into(),
            positions,
            uvs,
            indices,
        }
    }

    fn add_param(name: &str) -> Command {
        Command::AddParameter {
            name: name.into(),
            min: -30.0,
            max: 30.0,
            default: 0.0,
            repeat: false,
        }
    }

    fn scene() -> Vec<Command> {
        vec![
            add_param("ParamAngleX"),
            add_part("Face"),
            add_mesh("Skin", "Face"),
            Command::SetPartOpacity {
                name: "Face".into(),
                opacity: 0.5,
            },
            Command::SetMeshPositions {
                name: "Skin".into(),
                positions: vec![[0.0, 0.0], [2.0, 0.0], [0.0, 2.0]],
            },
            Command::SetMeshTexture {
                name: "Skin".into(),
                texture: 2,
            },
            Command::SetMeshBlendMode {
                name: "Skin".into(),
                blend_mode: BlendMode::Multiply,
            },
            Command::SetMeshOpacity {
                name: "Skin".into(),
                opacity: 0.25,
            },
            Command::SetMeshDrawOrder {
                name: "Skin".into(),
                draw_order: 700.0,
            },
            Command::SetMeshColors {
                name: "Skin".into(),
                multiply_color: [0.5, 0.75, 1.0],
                screen_color: [0.25, 0.0, 0.0],
            },
            Command::SetMeshUvs {
                name: "Skin".into(),
                uvs: vec![[0.0, 0.0], [0.5, 0.0], [0.0, 0.5]],
            },
            Command::SetMeshGeometry {
                name: "Skin".into(),
                positions: vec![[0.0, 0.0], [2.0, 0.0], [0.0, 2.0], [2.0, 2.0]],
                uvs: vec![[0.0, 0.0], [0.5, 0.0], [0.0, 0.5], [0.5, 0.5]],
                indices: vec![0, 1, 2, 2, 1, 3],
            },
            add_mesh("Clip", "Face"),
            Command::SetMeshMasks {
                name: "Skin".into(),
                masks: vec!["Clip".into()],
                inverted: true,
            },
            Command::SetMeshVisible {
                name: "Skin".into(),
                visible: false,
            },
            glue("Seam", 1.0),
            Command::SetGlueIntensity {
                name: "Seam".into(),
                intensity: 0.5,
            },
            Command::SetGlueNodes {
                name: "Seam".into(),
                nodes: vec![GlueNode {
                    index_a: 0,
                    index_b: 1,
                    weight: 0.25,
                }],
            },
            glue("Gone", 1.0),
            Command::RemoveGlue {
                name: "Gone".into(),
            },
            Command::SetPartVisible {
                name: "Face".into(),
                visible: false,
            },
            warp("Warp"),
            rotation("Rot", Some("Warp")),
            Command::SetWarpBasePoints {
                name: "Warp".into(),
                points: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 2.0], [1.0, 2.0]],
            },
            Command::ClearWarpRestPoints {
                name: "Warp".into(),
            },
            Command::SetWarpBezier {
                name: "Warp".into(),
                bezier: true,
            },
            Command::SetWarpGridSize {
                name: "Warp".into(),
                rows: 2,
                columns: 2,
            },
            Command::SetRotationBase {
                name: "Rot".into(),
                base: RotationBase {
                    origin: [0.5, 0.5],
                    angle_degrees: 30.0,
                    scale: 2.0,
                    reflect_x: true,
                    reflect_y: false,
                },
            },
            Command::SetMeshParent {
                name: "Skin".into(),
                parent: Some("Rot".into()),
            },
            Command::SetDeformerParent {
                name: "Rot".into(),
                parent: None,
            },
            Command::SetMeshParent {
                name: "Skin".into(),
                parent: None,
            },
            Command::RemoveDeformer { name: "Rot".into() },
            add_part("Hair"),
            Command::SetPartParent {
                name: "Hair".into(),
                parent: Some("Face".into()),
            },
            Command::SetMeshPart {
                name: "Skin".into(),
                part: "Hair".into(),
            },
            Command::RenameMesh {
                name: "Skin".into(),
                new_name: "Scalp".into(),
            },
            Command::RenamePart {
                name: "Hair".into(),
                new_name: "Fringe".into(),
            },
            Command::RenameWarp {
                name: "Warp".into(),
                new_name: "HeadWarp".into(),
            },
            rotation("Spin", None),
            Command::RenameRotation {
                name: "Spin".into(),
                new_name: "Turn".into(),
            },
            Command::RenameGlue {
                name: "Seam".into(),
                new_name: "Stitch".into(),
            },
            Command::SetDeformerPart {
                name: "Turn".into(),
                part: "Fringe".into(),
            },
            Command::BindParameter {
                parameter: "ParamAngleX".into(),
                elements: vec![
                    ElementRef::Mesh {
                        name: "Scalp".into(),
                    },
                    ElementRef::Deformer {
                        name: "Turn".into(),
                    },
                ],
            },
            Command::AddParameterKey {
                parameter: "ParamAngleX".into(),
                value: 10.0,
                element: ElementRef::Mesh {
                    name: "Scalp".into(),
                },
            },
            Command::RemoveParameterKey {
                parameter: "ParamAngleX".into(),
                value: 10.0,
                element: ElementRef::Mesh {
                    name: "Scalp".into(),
                },
            },
            Command::SetParameterKeys {
                parameter: "ParamAngleX".into(),
                element: ElementRef::Mesh {
                    name: "Scalp".into(),
                },
                keys: vec![-30.0, 0.0, 30.0],
            },
            Command::SetMeshKeyform {
                name: "Scalp".into(),
                key: vec![2],
                positions: vec![[0.0, 0.0], [3.0, 0.0], [0.0, 3.0], [3.0, 3.0]],
                opacity: 0.5,
                draw_order: 600.0,
            },
            Command::SetMeshKeyformColors {
                name: "Scalp".into(),
                key: vec![2],
                multiply_color: [0.5, 0.5, 0.5],
                screen_color: [0.0, 0.25, 0.0],
            },
            Command::SetRotationKeyform {
                name: "Turn".into(),
                key: vec![0],
                base: RotationBase {
                    origin: [0.1, 0.2],
                    angle_degrees: 15.0,
                    scale: 1.0,
                    reflect_x: false,
                    reflect_y: false,
                },
                opacity: 0.8,
            },
            Command::SetParameterRepeat {
                name: "ParamAngleX".into(),
                repeat: true,
            },
            Command::SetParameterGroup {
                name: "ParamAngleX".into(),
                group: Some("Head".into()),
            },
            Command::MoveParameter {
                name: "ParamAngleX".into(),
                to: 0,
            },
            Command::RenameParameter {
                name: "ParamAngleX".into(),
                new_name: "AngleX".into(),
            },
            add_param("ParamAngleY"),
            Command::BindParameter {
                parameter: "ParamAngleY".into(),
                elements: vec![ElementRef::Mesh {
                    name: "Scalp".into(),
                }],
            },
            Command::SetAxisOrder {
                element: ElementRef::Mesh {
                    name: "Scalp".into(),
                },
                parameters: vec!["ParamAngleY".into(), "AngleX".into()],
            },
            Command::UnbindParameter {
                parameter: "AngleX".into(),
                elements: vec![ElementRef::Mesh {
                    name: "Scalp".into(),
                }],
            },
            add_param("ParamAngleZ"),
            Command::MoveParameterKeyforms {
                from: "ParamAngleY".into(),
                to: "ParamAngleZ".into(),
            },
            Command::AddMotion {
                name: "Idle".into(),
                duration: 2.0,
                fps: 30.0,
                looped: false,
            },
            Command::AddMotionCurve {
                motion: "Idle".into(),
                target: MotionTarget::Parameter {
                    name: "ParamAngleZ".into(),
                },
            },
            Command::SetMotionCurve {
                motion: "Idle".into(),
                curve: 0,
                start: [0.0, 0.0],
                segments: vec![
                    Segment::Linear([1.0, 10.0]),
                    Segment::Bezier([[1.2, 10.0], [1.8, 0.0], [2.0, 0.0]]),
                ],
            },
            Command::SetMotionCurveFade {
                motion: "Idle".into(),
                curve: 0,
                fade_in: Some(0.5),
                fade_out: None,
            },
            Command::SetMotionTiming {
                name: "Idle".into(),
                duration: 3.0,
                fps: 60.0,
                looped: true,
                fade_in: 0.25,
                fade_out: 0.25,
            },
            Command::RenameMotion {
                name: "Idle".into(),
                new_name: "Breathe".into(),
            },
            Command::AddMotionCurve {
                motion: "Breathe".into(),
                target: MotionTarget::Parameter {
                    name: "AngleX".into(),
                },
            },
            Command::RemoveMotionCurve {
                motion: "Breathe".into(),
                curve: 1,
            },
            Command::RemoveMotion {
                name: "Breathe".into(),
            },
            Command::AddExpression {
                name: "Smile".into(),
                fade_in: 0.5,
                fade_out: 0.5,
            },
            Command::SetExpressionParameter {
                expression: "Smile".into(),
                parameter: "ParamAngleZ".into(),
                blend: ExpressionBlend::Add,
                value: 0.5,
            },
            Command::SetExpressionParameter {
                expression: "Smile".into(),
                parameter: "ParamAngleZ".into(),
                blend: ExpressionBlend::Overwrite,
                value: 1.0,
            },
            Command::SetExpressionFade {
                name: "Smile".into(),
                fade_in: 1.0,
                fade_out: 1.0,
            },
            Command::RenameExpression {
                name: "Smile".into(),
                new_name: "Grin".into(),
            },
            Command::RemoveExpressionParameter {
                expression: "Grin".into(),
                parameter: "ParamAngleZ".into(),
            },
            Command::RemoveExpression {
                name: "Grin".into(),
            },
            Command::AddPendulum {
                name: "Hair".into(),
            },
            Command::SetPendulum {
                name: "Hair".into(),
                inputs: vec![PhysicsInputDef {
                    parameter: "ParamAngleZ".into(),
                    channel: crate::physics::Channel::Angle,
                    weight: 60.0,
                    reflect: false,
                }],
                outputs: vec![PhysicsOutputDef {
                    parameter: "ParamAngleZ".into(),
                    channel: crate::physics::Channel::Angle,
                    particle: 1,
                    scale: 1.0,
                    weight: 100.0,
                    reflect: false,
                }],
                particles: vec![
                    Particle {
                        position: [0.0, 0.0],
                        mobility: 1.0,
                        delay: 1.0,
                        acceleration: 1.0,
                        radius: 0.0,
                    },
                    Particle {
                        position: [0.0, 10.0],
                        mobility: 0.9,
                        delay: 0.9,
                        acceleration: 1.5,
                        radius: 10.0,
                    },
                ],
                position_range: Range {
                    min: -10.0,
                    max: 10.0,
                    default: 0.0,
                },
                angle_range: Range {
                    min: -10.0,
                    max: 10.0,
                    default: 0.0,
                },
            },
            Command::RenamePendulum {
                name: "Hair".into(),
                new_name: "Tail".into(),
            },
            Command::RemovePendulum {
                name: "Tail".into(),
            },
            Command::AddPhysicsChain {
                name: "Rope".into(),
            },
            Command::SetPhysicsChain {
                name: "Rope".into(),
                joints: vec![ChainJoint {
                    length: 1.0,
                    stiffness: 0.5,
                    damping: 0.1,
                }],
                gravity: [0.0, -9.8],
                wind: [0.0, 0.0],
                inputs: vec![],
                outputs: vec![],
            },
            Command::RenamePhysicsChain {
                name: "Rope".into(),
                new_name: "Cord".into(),
            },
            Command::RemovePhysicsChain {
                name: "Cord".into(),
            },
            Command::AddBone {
                name: "Root".into(),
                parent: None,
                base: BoneBase {
                    translation: [0.0, 0.0],
                    rotation_degrees: 0.0,
                    scale: [1.0, 1.0],
                },
            },
            Command::AddBone {
                name: "Arm".into(),
                parent: Some("Root".into()),
                base: BoneBase {
                    translation: [1.0, 0.0],
                    rotation_degrees: 0.0,
                    scale: [1.0, 1.0],
                },
            },
            Command::SetBoneBase {
                name: "Arm".into(),
                base: BoneBase {
                    translation: [1.0, 1.0],
                    rotation_degrees: 10.0,
                    scale: [1.0, 1.0],
                },
            },
            Command::SetMeshInfluences {
                name: "Scalp".into(),
                influences: vec![
                    vec![BoneWeight {
                        bone: "Arm".into(),
                        weight: 1.0,
                    }];
                    4
                ],
            },
            Command::BindParameter {
                parameter: "AngleX".into(),
                elements: vec![ElementRef::Bone { name: "Arm".into() }],
            },
            Command::SetBoneKeyform {
                name: "Arm".into(),
                key: vec![0],
                base: BoneBase {
                    translation: [2.0, 0.0],
                    rotation_degrees: 0.0,
                    scale: [1.0, 1.0],
                },
            },
            Command::SetBoneParent {
                name: "Arm".into(),
                parent: None,
            },
            Command::RenameBone {
                name: "Arm".into(),
                new_name: "Hand".into(),
            },
            Command::SetMeshInfluences {
                name: "Scalp".into(),
                influences: vec![],
            },
            Command::UnbindParameter {
                parameter: "AngleX".into(),
                elements: vec![ElementRef::Bone {
                    name: "Hand".into(),
                }],
            },
            Command::RemoveBone {
                name: "Hand".into(),
            },
            Command::RemoveBone {
                name: "Root".into(),
            },
            Command::SetModelInfo {
                title: "Demo".into(),
                author: "Someone".into(),
                license: "CC0".into(),
                notes: String::new(),
            },
            Command::AddHitArea {
                name: "Head".into(),
                mesh: "Scalp".into(),
            },
            Command::SetHitAreaMesh {
                name: "Head".into(),
                mesh: "Clip".into(),
            },
            Command::RenameHitArea {
                name: "Head".into(),
                new_name: "Face".into(),
            },
            Command::RemoveHitArea {
                name: "Face".into(),
            },
            Command::SetStandardParameter {
                role: StandardRole::AngleX,
                parameter: Some("AngleX".into()),
            },
            Command::SetStandardParameter {
                role: StandardRole::AngleX,
                parameter: None,
            },
            Command::SetMeshDoubleSided {
                name: "Scalp".into(),
                double_sided: true,
            },
            Command::SetParameterDisplayName {
                name: "AngleX".into(),
                display_name: "Head Angle X".into(),
            },
            rotation("BaseRot", None),
            Command::SetRotationOpacity {
                name: "BaseRot".into(),
                opacity: 0.7,
            },
            add_param("DrvOut"),
            Command::AddDriver {
                name: "Drv".into(),
                output: "DrvOut".into(),
                expression: "AngleX * 0.5".into(),
            },
            Command::SetDriverExpression {
                name: "Drv".into(),
                expression: "-AngleX".into(),
            },
            Command::RemoveDriver { name: "Drv".into() },
            Command::AddBlendShape {
                name: "BS".into(),
                target: ElementRef::Mesh {
                    name: "Scalp".into(),
                },
                parameter: "AngleX".into(),
                keys: vec![0.0, 1.0],
                weights: vec![0.0, 1.0],
                deltas: vec![[0.0, 0.1]; 4],
            },
            Command::SetBlendShape {
                name: "BS".into(),
                keys: vec![0.0, 1.0],
                weights: vec![0.0, 1.0],
                deltas: vec![[0.0, 0.2]; 4],
            },
            Command::RemoveBlendShape { name: "BS".into() },
            Command::SetPose {
                pose: Some(PoseSpec {
                    fade_in: 0.5,
                    groups: vec![vec![PoseEntrySpec {
                        part: "Fringe".into(),
                        linked: vec![],
                    }]],
                }),
            },
            Command::SetPose { pose: None },
        ]
    }

    fn glue(name: &str, intensity: f32) -> Command {
        Command::AddGlue {
            name: name.into(),
            mesh_a: "Skin".into(),
            mesh_b: "Clip".into(),
            nodes: vec![GlueNode {
                index_a: 0,
                index_b: 1,
                weight: 0.5,
            }],
            intensity,
        }
    }

    fn warp(name: &str) -> Command {
        Command::AddWarpDeformer {
            name: name.into(),
            part: "Face".into(),
            parent: None,
            rows: 1,
            columns: 1,
            base_points: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
        }
    }

    fn rotation(name: &str, parent: Option<&str>) -> Command {
        Command::AddRotationDeformer {
            name: name.into(),
            part: "Face".into(),
            parent: parent.map(Into::into),
            base: RotationBase {
                origin: [0.0, 0.0],
                angle_degrees: 0.0,
                scale: 1.0,
                reflect_x: false,
                reflect_y: false,
            },
        }
    }

    fn built(commands: Vec<Command>) -> Model {
        let mut model = Model::new();
        for command in commands {
            model.apply(command).unwrap();
        }
        model
    }

    #[test]
    fn a_warp_remembers_the_grid_it_was_added_with_until_its_space_changes() {
        let grid = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
        let rest = |m: &Model| {
            let id = m.warps().find("Warp").unwrap();
            m.warps().get(id).unwrap().rest_points.clone()
        };
        let mut model = built(vec![add_part("Face"), warp("Warp")]);
        assert_eq!(rest(&model), Some(grid.clone()));
        // Editing the points leaves the memory alone.
        model
            .apply(Command::SetWarpBasePoints {
                name: "Warp".into(),
                points: vec![[0.0, 0.0], [2.0, 0.0], [0.0, 1.0], [2.0, 1.0]],
            })
            .unwrap();
        assert_eq!(rest(&model), Some(grid.clone()));
        // A new parent changes the space the points are in: the memory goes, and undo brings it back.
        model.apply(rotation("Spin", None)).unwrap();
        model
            .apply(Command::SetDeformerParent {
                name: "Warp".into(),
                parent: Some("Spin".into()),
            })
            .unwrap();
        assert_eq!(rest(&model), None);
        assert!(model.undo());
        assert_eq!(rest(&model), Some(grid.clone()));
        model
            .apply(Command::ClearWarpRestPoints {
                name: "Warp".into(),
            })
            .unwrap();
        assert_eq!(rest(&model), None);
        assert!(model.undo());
        assert_eq!(rest(&model), Some(grid));
    }

    #[test]
    fn a_glue_needs_two_meshes_with_vertices_in_range_and_a_finite_intensity() {
        let mut model = built(vec![
            add_part("Face"),
            add_mesh("Skin", "Face"),
            add_mesh("Clip", "Face"),
        ]);
        let on = |a: &str, b: &str, index_b: u32, intensity: f32| Command::AddGlue {
            name: "G".into(),
            mesh_a: a.into(),
            mesh_b: b.into(),
            nodes: vec![GlueNode {
                index_a: 0,
                index_b,
                weight: 0.5,
            }],
            intensity,
        };
        assert!(model.apply(on("Skin", "Skin", 1, 1.0)).is_err());
        assert!(model.apply(on("Skin", "Clip", 99, 1.0)).is_err());
        assert!(model.apply(on("Skin", "Clip", 1, f32::NAN)).is_err());
        assert!(model.glues().find("G").is_none());
        model.apply(on("Skin", "Clip", 1, 1.0)).unwrap();
        assert!(
            model
                .apply(Command::SetGlueIntensity {
                    name: "G".into(),
                    intensity: f32::INFINITY,
                })
                .is_err()
        );
        assert!(
            model
                .apply(Command::SetGlueNodes {
                    name: "G".into(),
                    nodes: vec![GlueNode {
                        index_a: 0,
                        index_b: 1,
                        weight: 1.5,
                    }],
                })
                .is_err()
        );
        assert!(
            model
                .apply(Command::SetGlueNodes {
                    name: "G".into(),
                    nodes: vec![GlueNode {
                        index_a: 0,
                        index_b: 99,
                        weight: 0.5,
                    }],
                })
                .is_err()
        );
        model
            .apply(Command::SetGlueNodes {
                name: "G".into(),
                nodes: vec![GlueNode {
                    index_a: 0,
                    index_b: 1,
                    weight: 0.25,
                }],
            })
            .unwrap();
        let id = model.glues().find("G").unwrap();
        assert_eq!(model.glues().get(id).unwrap().nodes[0].weight, 0.25);
        assert!(model.undo());
        assert_eq!(model.glues().get(id).unwrap().nodes[0].weight, 0.5);
    }

    #[test]
    fn every_command_undoes_and_redoes() {
        let commands = scene();
        for n in 1..=commands.len() {
            let mut model = built(commands[..n].to_vec());
            let expected = built(commands[..n - 1].to_vec());
            let full = built(commands[..n].to_vec());
            assert!(model.undo());
            assert!(model == expected, "undo of command {n}");
            assert!(model.redo());
            assert!(model == full, "redo of command {n}");
        }
    }

    #[test]
    fn replay_through_json_gives_the_same_model() {
        let original = built(scene());
        let json =
            serde_json::to_string(&original.history().commands().collect::<Vec<_>>()).unwrap();
        let commands: Vec<Command> = serde_json::from_str(&json).unwrap();
        assert_eq!(commands, scene());
        assert!(built(commands) == original);
    }

    #[test]
    fn json_form_is_tagged_by_type() {
        let json = serde_json::to_value(add_part("Face")).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"type": "add_part", "name": "Face", "parent": null})
        );
        let parsed: Command = serde_json::from_str(
            r#"{"type":"add_parameter","name":"P","min":0,"max":1,"default":0}"#,
        )
        .unwrap();
        assert_eq!(
            parsed,
            Command::AddParameter {
                name: "P".into(),
                min: 0.0,
                max: 1.0,
                default: 0.0,
                repeat: false,
            }
        );
    }

    #[test]
    fn undoing_a_removal_restores_the_same_id() {
        let mut model = built(vec![add_part("Face"), add_mesh("Skin", "Face")]);
        let part = model.parts().find("Face").unwrap();
        model
            .apply(Command::RemoveMesh {
                name: "Skin".into(),
            })
            .unwrap();
        let mesh_count = model.meshes().len();
        assert_eq!(mesh_count, 0);
        assert!(model.undo());
        let mesh = model
            .meshes()
            .get(model.meshes().find("Skin").unwrap())
            .unwrap();
        assert_eq!(mesh.part, part);
        assert!(model.validate().is_empty());
    }

    #[test]
    fn removing_a_part_in_use_is_rejected_and_changes_nothing() {
        let mut model = built(vec![add_part("Face"), add_mesh("Skin", "Face")]);
        let expected = built(vec![add_part("Face"), add_mesh("Skin", "Face")]);
        let result = model.apply(Command::RemovePart {
            name: "Face".into(),
        });
        assert!(matches!(result, Err(CommandError::Invalid(_))));
        assert!(model == expected);
        assert_eq!(model.history().commands().count(), 2);
    }

    #[test]
    fn failed_batch_changes_nothing() {
        let mut model = built(vec![add_param("A")]);
        let result = model.apply(Command::Batch {
            commands: vec![add_param("B"), add_param("A")],
        });
        assert_eq!(
            result,
            Err(CommandError::AlreadyExists {
                kind: "parameter",
                name: "A".into()
            })
        );
        assert!(model.parameters().find("B").is_none());
        assert!(model == built(vec![add_param("A")]));
    }

    #[test]
    fn batch_is_one_undo_step() {
        let mut model = Model::new();
        model
            .apply(Command::Batch {
                commands: vec![add_param("A"), add_param("B")],
            })
            .unwrap();
        assert_eq!(model.parameters().len(), 2);
        assert!(model.undo());
        assert_eq!(model.parameters().len(), 0);
        assert!(!model.undo());
    }

    #[test]
    fn new_command_clears_redo() {
        let mut model = built(vec![add_param("A")]);
        model.undo();
        assert!(model.history().can_redo());
        model.apply(add_param("B")).unwrap();
        assert!(!model.history().can_redo());
        assert!(!model.redo());
    }

    #[test]
    fn unknown_names_and_empty_names_are_errors() {
        let mut model = Model::new();
        assert_eq!(
            model.apply(Command::RemoveMesh { name: "X".into() }),
            Err(CommandError::NotFound {
                kind: "mesh",
                name: "X".into()
            })
        );
        assert_eq!(
            model.apply(add_param("")),
            Err(CommandError::EmptyName { kind: "parameter" })
        );
    }

    #[test]
    fn edit_that_breaks_geometry_is_rejected() {
        let mut model = built(vec![add_part("Face"), add_mesh("Skin", "Face")]);
        let result = model.apply(Command::SetMeshPositions {
            name: "Skin".into(),
            positions: vec![[0.0, 0.0]],
        });
        assert!(matches!(result, Err(CommandError::Invalid(_))));
    }

    #[test]
    fn edits_that_add_no_new_problem_pass_on_an_already_broken_model() {
        let mut model = built(vec![add_param("A")]);
        model
            .parameters
            .get_mut(model.parameters.find("A").unwrap())
            .unwrap()
            .max = -1.0;
        assert!(!model.validate().is_empty());
        model.apply(add_param("B")).unwrap();
    }

    #[test]
    fn mesh_style_commands_change_only_their_field() {
        let mut model = built(vec![
            add_part("Face"),
            add_mesh("A", "Face"),
            add_mesh("B", "Face"),
        ]);
        let id = model.meshes().find("A").unwrap();
        model
            .apply(Command::SetMeshBlendMode {
                name: "A".into(),
                blend_mode: BlendMode::Additive,
            })
            .unwrap();
        model
            .apply(Command::SetMeshMasks {
                name: "A".into(),
                masks: vec!["B".into()],
                inverted: false,
            })
            .unwrap();
        let mesh = model.meshes().get(id).unwrap();
        assert_eq!(mesh.blend_mode, BlendMode::Additive);
        assert_eq!(mesh.masks, vec![model.meshes().find("B").unwrap()]);
        assert_eq!(
            (mesh.texture, mesh.opacity, mesh.draw_order),
            (0, 1.0, 500.0)
        );
        assert_eq!(
            serde_json::to_value(Command::SetMeshBlendMode {
                name: "A".into(),
                blend_mode: BlendMode::Additive
            })
            .unwrap(),
            serde_json::json!({"type":"set_mesh_blend_mode","name":"A","blend_mode":"additive"})
        );
    }

    #[test]
    fn bad_mask_and_uv_edits_are_rejected_and_change_nothing() {
        let mut model = built(vec![add_part("Face"), add_mesh("A", "Face")]);
        let expected = built(vec![add_part("Face"), add_mesh("A", "Face")]);
        assert_eq!(
            model.apply(Command::SetMeshMasks {
                name: "A".into(),
                masks: vec!["Nope".into()],
                inverted: false
            }),
            Err(CommandError::NotFound {
                kind: "mesh",
                name: "Nope".into()
            })
        );
        assert!(matches!(
            model.apply(Command::SetMeshUvs {
                name: "A".into(),
                uvs: vec![[0.0, 0.0]]
            }),
            Err(CommandError::Invalid(_))
        ));
        assert!(model == expected);
    }

    #[test]
    fn bad_geometry_is_rejected_and_changes_nothing() {
        let mut model = built(vec![add_part("Face"), add_mesh("A", "Face")]);
        let expected = built(vec![add_part("Face"), add_mesh("A", "Face")]);
        let (positions, uvs, indices) = tri();
        let set =
            |positions: Vec<Point>, uvs: Vec<Point>, indices: Vec<u32>| Command::SetMeshGeometry {
                name: "A".into(),
                positions,
                uvs,
                indices,
            };
        let bad = [
            set(positions.clone(), uvs[..2].to_vec(), indices.clone()),
            set(positions.clone(), uvs.clone(), vec![0, 1, 3]),
            set(positions.clone(), uvs.clone(), vec![0, 1]),
        ];
        for command in bad {
            assert!(matches!(
                model.apply(command),
                Err(CommandError::Invalid(_))
            ));
            assert!(model == expected);
        }
        assert_eq!(
            model.apply(Command::SetMeshGeometry {
                name: "Nope".into(),
                positions,
                uvs,
                indices
            }),
            Err(CommandError::NotFound {
                kind: "mesh",
                name: "Nope".into()
            })
        );
    }

    #[test]
    fn changing_the_vertex_count_is_rejected_while_glue_uses_the_mesh() {
        use crate::rig::{Glue, GlueNode};
        let mut model = built(vec![
            add_part("Face"),
            add_mesh("A", "Face"),
            add_mesh("B", "Face"),
        ]);
        let (a, b) = (
            model.meshes().find("A").unwrap(),
            model.meshes().find("B").unwrap(),
        );
        model
            .glues
            .insert(
                "G",
                Glue {
                    mesh_a: a,
                    mesh_b: b,
                    nodes: vec![GlueNode {
                        index_a: 0,
                        index_b: 0,
                        weight: 0.5,
                    }],
                    intensity: 1.0,
                    keyforms: None,
                },
            )
            .unwrap();
        let grow = Command::SetMeshGeometry {
            name: "A".into(),
            positions: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            indices: vec![0, 1, 2, 2, 1, 3],
        };
        assert!(matches!(model.apply(grow), Err(CommandError::Invalid(_))));
        let (positions, uvs, _) = tri();
        model
            .apply(Command::SetMeshGeometry {
                name: "A".into(),
                positions,
                uvs,
                indices: vec![0, 2, 1],
            })
            .unwrap();
    }

    #[test]
    fn changing_the_vertex_count_remaps_keyforms_via_barycentric_coordinates_and_undoes() {
        use crate::keyform::{Axis, Binding, KeyformGrid};
        use crate::rig::MeshKeyform;
        let mut model = built(vec![
            add_param("P"),
            add_part("Face"),
            add_mesh("A", "Face"),
        ]);
        let p = model.parameters().find("P").unwrap();
        let binding = model.bindings.insert(
            Binding::new(vec![Axis {
                parameter: p,
                keys: vec![0.0, 1.0],
            }])
            .unwrap(),
        );
        let kf0 = MeshKeyform {
            positions: tri().0,
            opacity: 1.0,
            draw_order: 500.0,
            multiply_color: [1.0; 3],
            screen_color: [0.0; 3],
        };
        let kf1 = MeshKeyform {
            // Shifted right by +10 across the whole triangle.
            positions: vec![[10.0, 0.0], [11.0, 0.0], [10.0, 1.0]],
            opacity: 1.0,
            draw_order: 500.0,
            multiply_color: [1.0; 3],
            screen_color: [0.0; 3],
        };
        let id = model.meshes().find("A").unwrap();
        model.meshes.get_mut(id).unwrap().keyforms =
            Some(KeyformGrid::new(binding, vec![kf0, kf1]));
        let grow = Command::SetMeshGeometry {
            name: "A".into(),
            positions: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [0.25, 0.25]],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [0.25, 0.25]],
            indices: vec![0, 1, 3, 1, 2, 3, 2, 0, 3],
        };
        model.apply(grow).unwrap();
        let mesh = model.meshes().get(id).unwrap();
        assert_eq!(mesh.positions.len(), 4);
        let kfs = &mesh.keyforms.as_ref().unwrap().keyforms;
        assert_eq!(kfs[1].positions.len(), 4);
        assert!(
            (kfs[1].positions[3][0] - 10.25).abs() < 1e-4
                && (kfs[1].positions[3][1] - 0.25).abs() < 1e-4,
            "expected barycentric remap [10.25, 0.25], got {:?}",
            kfs[1].positions[3]
        );
        model.undo();
        assert_eq!(model.meshes().get(id).unwrap().positions.len(), 3);
        assert_eq!(
            model
                .meshes()
                .get(id)
                .unwrap()
                .keyforms
                .as_ref()
                .unwrap()
                .keyforms[1]
                .positions
                .len(),
            3
        );
    }

    fn deformer_scene() -> Model {
        built(vec![
            add_part("Face"),
            add_mesh("Skin", "Face"),
            warp("Warp"),
            rotation("Rot", Some("Warp")),
        ])
    }

    #[test]
    fn deformer_commands_that_cannot_apply_change_nothing() {
        let mut model = deformer_scene();
        let steps = model.history().commands().count();
        let bad_points = Command::SetWarpBasePoints {
            name: "Warp".into(),
            points: vec![[0.0, 0.0]],
        };
        let cycle = Command::SetDeformerParent {
            name: "Warp".into(),
            parent: Some("Rot".into()),
        };
        let unknown_parent = Command::SetMeshParent {
            name: "Skin".into(),
            parent: Some("Nope".into()),
        };
        // Warp and rotation deformers share their names.
        let clash = rotation("Warp", None);
        let in_use = Command::RemoveDeformer {
            name: "Warp".into(),
        };
        let no_cells = Command::AddWarpDeformer {
            name: "Flat".into(),
            part: "Face".into(),
            parent: None,
            rows: 0,
            columns: 1,
            base_points: vec![],
        };
        for command in [bad_points, cycle, in_use, no_cells] {
            assert!(matches!(
                model.apply(command),
                Err(CommandError::Invalid(_))
            ));
        }
        assert_eq!(
            model.apply(unknown_parent),
            Err(CommandError::NotFound {
                kind: "deformer",
                name: "Nope".into()
            })
        );
        assert_eq!(
            model.apply(clash),
            Err(CommandError::AlreadyExists {
                kind: "deformer",
                name: "Warp".into()
            })
        );
        assert_eq!(model.history().commands().count(), steps);
        assert!(model.validate().is_empty());
    }

    #[test]
    fn a_deformer_with_children_cannot_be_removed_until_they_are_gone() {
        let mut model = deformer_scene();
        model
            .apply(Command::SetMeshParent {
                name: "Skin".into(),
                parent: Some("Rot".into()),
            })
            .unwrap();
        let remove = || Command::RemoveDeformer { name: "Rot".into() };
        assert!(model.apply(remove()).is_err());
        model
            .apply(Command::SetMeshParent {
                name: "Skin".into(),
                parent: None,
            })
            .unwrap();
        model.apply(remove()).unwrap();
        assert!(model.rotations().find("Rot").is_none());
        assert!(model.undo());
        assert!(model.rotations().find("Rot").is_some());
    }

    #[test]
    fn deformers_with_keyforms_are_not_edited() {
        use crate::keyform::{Axis, Binding, KeyformGrid};
        use crate::rig::WarpKeyform;
        let mut model = deformer_scene();
        model.apply(add_param("P")).unwrap();
        let p = model.parameters().find("P").unwrap();
        let binding = model.bindings.insert(
            Binding::new(vec![Axis {
                parameter: p,
                keys: vec![-30.0, 30.0],
            }])
            .unwrap(),
        );
        let keyform = WarpKeyform {
            points: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            opacity: 1.0,
        };
        let id = model.warps().find("Warp").unwrap();
        model.warps.get_mut(id).unwrap().keyforms =
            Some(KeyformGrid::new(binding, vec![keyform; 2]));
        // The base shape of a keyed warp is not edited (its keyforms are); moving it
        // under another parent is allowed (the caller converts the keyforms).
        assert!(matches!(
            model.apply(Command::SetWarpBasePoints {
                name: "Warp".into(),
                points: vec![[0.0, 0.0], [2.0, 0.0], [0.0, 2.0], [2.0, 2.0]],
            }),
            Err(CommandError::HasKeyforms { .. })
        ));
        model
            .apply(Command::SetDeformerParent {
                name: "Warp".into(),
                parent: None,
            })
            .unwrap();
    }

    #[test]
    fn deformer_commands_are_tagged_in_json() {
        let json = serde_json::to_value(rotation("Rot", None)).unwrap();
        assert_eq!(json["type"], "add_rotation_deformer");
        assert_eq!(json["base"]["scale"], 1.0);
        let parsed: Command =
            serde_json::from_str(r#"{"type":"set_mesh_parent","name":"Skin"}"#).unwrap();
        assert_eq!(
            parsed,
            Command::SetMeshParent {
                name: "Skin".into(),
                parent: None
            }
        );
    }

    #[test]
    fn renaming_keeps_every_reference_and_fails_on_empty_duplicate_and_unknown_names() {
        let mut model = built(vec![
            add_part("Face"),
            add_part("Hair"),
            add_mesh("Skin", "Face"),
            add_mesh("Clip", "Face"),
            warp("W"),
            rotation("R", Some("W")),
            Command::SetMeshMasks {
                name: "Skin".into(),
                masks: vec!["Clip".into()],
                inverted: false,
            },
            Command::SetMeshParent {
                name: "Skin".into(),
                parent: Some("R".into()),
            },
        ]);
        let renames = [
            Command::RenameMesh {
                name: "Clip".into(),
                new_name: "Mask".into(),
            },
            Command::RenameRotation {
                name: "R".into(),
                new_name: "Spin".into(),
            },
            Command::RenameWarp {
                name: "W".into(),
                new_name: "Bend".into(),
            },
            Command::RenamePart {
                name: "Face".into(),
                new_name: "Head".into(),
            },
        ];
        for r in renames {
            model.apply(r).unwrap();
        }
        // The names moved and nothing was left pointing at the old ones.
        assert!(model.validate().is_empty());
        let skin = model
            .meshes()
            .get(model.meshes().find("Skin").unwrap())
            .unwrap();
        assert_eq!(skin.masks, vec![model.meshes().find("Mask").unwrap()]);
        assert_eq!(
            skin.parent,
            Some(DeformerRef::Rotation(
                model.rotations().find("Spin").unwrap()
            ))
        );
        assert_eq!(skin.part, model.parts().find("Head").unwrap());
        assert!(model.meshes().find("Clip").is_none() && model.parts().find("Face").is_none());
        // Each rename is one undo step that brings the old name back.
        for _ in 0..4 {
            assert!(model.undo());
        }
        assert!(model.meshes().find("Clip").is_some() && model.rotations().find("R").is_some());
        assert!(model.warps().find("W").is_some() && model.parts().find("Face").is_some());
        assert!(model.validate().is_empty());
        assert!(model.redo());
        assert!(model.meshes().find("Mask").is_some());
        // Failures change nothing.
        let steps = model.history().commands().count();
        let bad = [
            (
                Command::RenameMesh {
                    name: "Skin".into(),
                    new_name: String::new(),
                },
                CommandError::EmptyName { kind: "mesh" },
            ),
            (
                Command::RenameMesh {
                    name: "Skin".into(),
                    new_name: "Mask".into(),
                },
                CommandError::AlreadyExists {
                    kind: "mesh",
                    name: "Mask".into(),
                },
            ),
            (
                Command::RenameMesh {
                    name: "Nope".into(),
                    new_name: "X".into(),
                },
                CommandError::NotFound {
                    kind: "mesh",
                    name: "Nope".into(),
                },
            ),
            // A warp may not take the name of a rotation deformer.
            (
                Command::RenameWarp {
                    name: "W".into(),
                    new_name: "R".into(),
                },
                CommandError::AlreadyExists {
                    kind: "deformer",
                    name: "R".into(),
                },
            ),
            (
                Command::RenamePart {
                    name: "Face".into(),
                    new_name: "Hair".into(),
                },
                CommandError::AlreadyExists {
                    kind: "part",
                    name: "Hair".into(),
                },
            ),
        ];
        for (command, error) in bad {
            assert_eq!(model.apply(command), Err(error));
        }
        assert_eq!(model.history().commands().count(), steps);
        // Renaming to the same name is nothing.
        model
            .apply(Command::RenamePart {
                name: "Face".into(),
                new_name: "Face".into(),
            })
            .unwrap();
    }

    #[test]
    fn parts_and_deformers_move_between_parts_and_parts_cannot_loop() {
        let mut model = built(vec![
            add_part("Face"),
            add_part("A"),
            add_part("B"),
            add_part("C"),
            add_mesh("Skin", "A"),
            warp("W"),
        ]);
        model
            .apply(Command::SetMeshPart {
                name: "Skin".into(),
                part: "B".into(),
            })
            .unwrap();
        model
            .apply(Command::SetDeformerPart {
                name: "W".into(),
                part: "C".into(),
            })
            .unwrap();
        let skin = model
            .meshes()
            .get(model.meshes().find("Skin").unwrap())
            .unwrap();
        assert_eq!(skin.part, model.parts().find("B").unwrap());
        assert!(model.undo() && model.undo());
        model
            .apply(Command::SetPartParent {
                name: "B".into(),
                parent: Some("A".into()),
            })
            .unwrap();
        model
            .apply(Command::SetPartParent {
                name: "C".into(),
                parent: Some("B".into()),
            })
            .unwrap();
        let steps = model.history().commands().count();
        // A under C would close the loop A > B > C > A.
        let cycle = Command::SetPartParent {
            name: "A".into(),
            parent: Some("C".into()),
        };
        assert!(matches!(model.apply(cycle), Err(CommandError::Invalid(_))));
        assert_eq!(
            model.apply(Command::SetPartParent {
                name: "A".into(),
                parent: Some("Nope".into())
            }),
            Err(CommandError::NotFound {
                kind: "part",
                name: "Nope".into()
            })
        );
        assert_eq!(
            model.apply(Command::SetMeshPart {
                name: "Skin".into(),
                part: "Nope".into()
            }),
            Err(CommandError::NotFound {
                kind: "part",
                name: "Nope".into()
            })
        );
        assert_eq!(model.history().commands().count(), steps);
        // Taking a part out of its parent.
        model
            .apply(Command::SetPartParent {
                name: "C".into(),
                parent: None,
            })
            .unwrap();
        assert!(model.validate().is_empty());
    }
}
