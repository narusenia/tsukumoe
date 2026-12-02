// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Rig elements: meshes, deformers, glue, bones and blend shapes.
//!
//! Keyforms hold absolute values, not deltas from a base shape (ADR-0018), so
//! a Cubism model maps onto them one to one.

#[cfg(feature = "edit")]
use crate::arena::Id;
use crate::elements::Point;
#[cfg(feature = "edit")]
use crate::elements::{ParameterId, PartId};
#[cfg(feature = "edit")]
use crate::keyform::KeyformGrid;

#[cfg(feature = "edit")]
pub type MeshId = Id<ArtMesh>;
#[cfg(feature = "edit")]
pub type WarpId = Id<WarpDeformer>;
#[cfg(feature = "edit")]
pub type RotationId = Id<RotationDeformer>;
#[cfg(feature = "edit")]
pub type GlueId = Id<Glue>;
#[cfg(feature = "edit")]
pub type BoneId = Id<Bone>;
#[cfg(feature = "edit")]
pub type BlendShapeId = Id<BlendShape>;

/// In JSON, snake case: `normal`, `additive`, `multiply`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "edit", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(inline))]
#[cfg_attr(feature = "edit", serde(rename_all = "snake_case"))]
pub enum BlendMode {
    #[default]
    Normal,
    Additive,
    Multiply,
}

impl BlendMode {
    pub fn to_u32(self) -> u32 {
        self as u32
    }

    pub fn from_u32(v: u32) -> Option<Self> {
        Some(match v {
            0 => Self::Normal,
            1 => Self::Additive,
            2 => Self::Multiply,
            _ => return None,
        })
    }
}

/// The deformer an element hangs from.
#[cfg(feature = "edit")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeformerRef {
    Warp(WarpId),
    Rotation(RotationId),
}

/// At most four bones drive one vertex (REQ-CORE-003).
#[cfg(feature = "edit")]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct VertexInfluences {
    pub bones: [Option<BoneId>; 4],
    pub weights: [f32; 4],
}

/// One keyform of an [`ArtMesh`]: shape, opacity, draw order and colors move
/// together, as in Cubism.
#[cfg(feature = "edit")]
#[derive(Debug, Clone, PartialEq)]
pub struct MeshKeyform {
    pub positions: Vec<Point>,
    pub opacity: f32,
    pub draw_order: f32,
    pub multiply_color: [f32; 3],
    pub screen_color: [f32; 3],
}

#[cfg(feature = "edit")]
#[derive(Debug, Clone, PartialEq)]
pub struct ArtMesh {
    pub part: PartId,
    pub parent: Option<DeformerRef>,
    pub texture: u32,
    pub positions: Vec<Point>,
    pub uvs: Vec<Point>,
    /// Triangle list.
    pub indices: Vec<u32>,
    pub blend_mode: BlendMode,
    /// Meshes whose shape clips this one.
    pub masks: Vec<MeshId>,
    pub mask_inverted: bool,
    pub opacity: f32,
    pub draw_order: f32,
    pub multiply_color: [f32; 3],
    pub screen_color: [f32; 3],
    pub double_sided: bool,
    /// A hidden mesh is kept in the model but left out of the draw list.
    pub visible: bool,
    /// Empty, or one entry per vertex.
    pub influences: Vec<VertexInfluences>,
    pub keyforms: Option<KeyformGrid<MeshKeyform>>,
}

#[cfg(feature = "edit")]
impl ArtMesh {
    pub fn new(part: PartId, positions: Vec<Point>, uvs: Vec<Point>, indices: Vec<u32>) -> Self {
        Self {
            part,
            parent: None,
            texture: 0,
            positions,
            uvs,
            indices,
            blend_mode: BlendMode::Normal,
            masks: Vec::new(),
            mask_inverted: false,
            opacity: 1.0,
            draw_order: 500.0,
            multiply_color: [1.0; 3],
            screen_color: [0.0; 3],
            double_sided: false,
            visible: true,
            influences: Vec::new(),
            keyforms: None,
        }
    }
}

#[cfg(feature = "edit")]
#[derive(Debug, Clone, PartialEq)]
pub struct WarpKeyform {
    /// `(rows + 1) * (columns + 1)` control points, row by row.
    pub points: Vec<Point>,
    pub opacity: f32,
}

#[cfg(feature = "edit")]
#[derive(Debug, Clone, PartialEq)]
pub struct WarpDeformer {
    pub part: PartId,
    pub parent: Option<DeformerRef>,
    pub rows: u32,
    pub columns: u32,
    /// Bezier-interpolated grid instead of bilinear.
    pub bezier: bool,
    pub base_points: Vec<Point>,
    /// The grid as it was made, in the same space as `base_points`: what a
    /// reset goes back to. Kept by editing the points, dropped when the space
    /// of `base_points` changes (a new parent, a moved axis) and absent in
    /// models made without an editor.
    pub rest_points: Option<Vec<Point>>,
    pub keyforms: Option<KeyformGrid<WarpKeyform>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RotationKeyform {
    pub origin: Point,
    pub angle_degrees: f32,
    pub scale: f32,
    pub reflect_x: bool,
    pub reflect_y: bool,
    pub opacity: f32,
}

impl Default for RotationKeyform {
    fn default() -> Self {
        Self {
            origin: [0.0, 0.0],
            angle_degrees: 0.0,
            scale: 1.0,
            reflect_x: false,
            reflect_y: false,
            opacity: 1.0,
        }
    }
}

#[cfg(feature = "edit")]
#[derive(Debug, Clone, PartialEq)]
pub struct RotationDeformer {
    pub part: PartId,
    pub parent: Option<DeformerRef>,
    pub base: RotationKeyform,
    pub keyforms: Option<KeyformGrid<RotationKeyform>>,
}

/// A weighted vertex pair joining two meshes.
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
#[cfg_attr(feature = "edit", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[repr(C)]
pub struct GlueNode {
    pub index_a: u32,
    pub index_b: u32,
    /// Share of the movement taken by `a`; `b` takes `1 - weight`.
    pub weight: f32,
}

#[cfg(feature = "edit")]
#[derive(Debug, Clone, PartialEq)]
pub struct Glue {
    pub mesh_a: MeshId,
    pub mesh_b: MeshId,
    pub nodes: Vec<GlueNode>,
    pub intensity: f32,
    pub keyforms: Option<KeyformGrid<f32>>,
}

#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct BoneTransform {
    pub translation: Point,
    pub rotation_degrees: f32,
    pub scale: Point,
}

impl Default for BoneTransform {
    fn default() -> Self {
        Self {
            translation: [0.0, 0.0],
            rotation_degrees: 0.0,
            scale: [1.0, 1.0],
        }
    }
}

#[cfg(feature = "edit")]
#[derive(Debug, Clone, PartialEq)]
pub struct Bone {
    pub parent: Option<BoneId>,
    pub base: BoneTransform,
    pub keyforms: Option<KeyformGrid<BoneTransform>>,
}

#[cfg(feature = "edit")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlendTarget {
    Mesh(MeshId),
    Warp(WarpId),
}

/// A shape added to its target in proportion to a parameter.
#[cfg(feature = "edit")]
#[derive(Debug, Clone, PartialEq)]
pub struct BlendShape {
    pub target: BlendTarget,
    pub parameter: ParameterId,
    /// Parameter values and the weight each maps to; same length.
    pub keys: Vec<f32>,
    pub weights: Vec<f32>,
    /// One offset per vertex (mesh) or control point (warp deformer).
    pub deltas: Vec<Point>,
}
