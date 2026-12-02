// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Integrity checks for a [`Model`]: dangling references, key ranges, grid
//! sizes, mesh geometry and parent cycles.

use std::collections::{HashMap, HashSet};

use crate::elements::Point;
use crate::keyform::BindingId;
use crate::model::Model;
use crate::physics::{PhysicsInput, PhysicsOutput, Range};
use crate::rig::{BlendTarget, BoneId, BoneTransform, DeformerRef, MeshId, RotationKeyform};

#[derive(Debug, Clone, PartialEq)]
pub enum ModelError {
    /// `field` of `owner` refers to an element that no longer exists.
    DanglingReference {
        owner: String,
        field: &'static str,
    },
    InvalidParameterRange {
        owner: String,
    },
    KeyOutOfParameterRange {
        owner: String,
    },
    KeyformCountMismatch {
        owner: String,
        expected: usize,
        actual: usize,
    },
    GeometryMismatch {
        owner: String,
        field: &'static str,
    },
    Cycle {
        owner: String,
    },
}

impl std::fmt::Display for ModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DanglingReference { owner, field } => {
                write!(f, "{owner}: {field} refers to a missing element")
            }
            Self::InvalidParameterRange { owner } => {
                write!(f, "{owner}: invalid parameter range")
            }
            Self::KeyOutOfParameterRange { owner } => {
                write!(f, "{owner}: key outside parameter range")
            }
            Self::KeyformCountMismatch {
                owner,
                expected,
                actual,
            } => {
                write!(f, "{owner}: expected {expected} keyforms, found {actual}")
            }
            Self::GeometryMismatch { owner, field } => {
                write!(f, "{owner}: invalid geometry in {field}")
            }
            Self::Cycle { owner } => write!(f, "{owner}: parent cycle"),
        }
    }
}

impl std::error::Error for ModelError {}

#[derive(Default)]
struct Report(Vec<ModelError>);

impl Report {
    fn dangling(&mut self, owner: &str, field: &'static str) {
        self.0.push(ModelError::DanglingReference {
            owner: owner.to_owned(),
            field,
        });
    }

    fn geometry(&mut self, owner: &str, field: &'static str) {
        self.0.push(ModelError::GeometryMismatch {
            owner: owner.to_owned(),
            field,
        });
    }
}

fn points_finite(pts: &[Point]) -> bool {
    pts.iter().all(|p| p[0].is_finite() && p[1].is_finite())
}

fn rgb_finite(c: [f32; 3]) -> bool {
    c.iter().all(|v| v.is_finite())
}

fn rot_kf_finite(k: &RotationKeyform) -> bool {
    k.origin[0].is_finite()
        && k.origin[1].is_finite()
        && k.angle_degrees.is_finite()
        && k.scale.is_finite()
        && k.opacity.is_finite()
}

fn bone_tf_finite(b: &BoneTransform) -> bool {
    b.translation[0].is_finite()
        && b.translation[1].is_finite()
        && b.rotation_degrees.is_finite()
        && b.scale[0].is_finite()
        && b.scale[1].is_finite()
}

fn range_finite(r: &Range) -> bool {
    r.min.is_finite()
        && r.max.is_finite()
        && r.default.is_finite()
        && r.min <= r.default
        && r.default <= r.max
}

fn has_mask_cycle(model: &Model, start: MeshId) -> bool {
    let mut stack = vec![start];
    let mut visited = HashSet::new();
    while let Some(cur) = stack.pop() {
        let Some(mesh) = model.meshes.get(cur) else {
            continue;
        };
        for &m in &mesh.masks {
            if m == start {
                return true;
            }
            if visited.insert(m) {
                stack.push(m);
            }
        }
    }
    false
}

/// Follows `parent` links from `start`; true if they loop.
fn has_cycle<K: Copy + PartialEq>(start: K, limit: usize, parent: impl Fn(K) -> Option<K>) -> bool {
    let mut current = start;
    for _ in 0..=limit {
        match parent(current) {
            None => return false,
            Some(next) if next == start => return true,
            Some(next) => current = next,
        }
    }
    false
}

impl Model {
    /// Every problem found; empty when the model is consistent.
    pub fn validate(&self) -> Vec<ModelError> {
        let mut r = Report::default();
        self.check_parameters(&mut r);
        self.check_bindings(&mut r);
        self.check_parts(&mut r);
        self.check_meshes(&mut r);
        self.check_deformers(&mut r);
        self.check_glues(&mut r);
        self.check_bones(&mut r);
        self.check_bone_spaces(&mut r);
        self.check_blend_shapes(&mut r);
        self.check_drivers(&mut r);
        self.check_physics(&mut r);
        self.check_settings(&mut r);
        self.check_playback(&mut r);
        r.0
    }

    fn deformer_exists(&self, deformer: DeformerRef) -> bool {
        match deformer {
            DeformerRef::Warp(id) => self.warps.contains(id),
            DeformerRef::Rotation(id) => self.rotations.contains(id),
        }
    }

    fn deformer_parent(&self, deformer: DeformerRef) -> Option<DeformerRef> {
        match deformer {
            DeformerRef::Warp(id) => self.warps.get(id).and_then(|d| d.parent),
            DeformerRef::Rotation(id) => self.rotations.get(id).and_then(|d| d.parent),
        }
    }

    fn check_grid_size(&self, r: &mut Report, owner: &str, binding: BindingId, actual: usize) {
        match self.bindings.get(binding) {
            None => r.dangling(owner, "keyforms.binding"),
            Some(b) => match b.checked_keyform_count() {
                None => r.geometry(owner, "keyforms.binding"),
                Some(expected) if expected != actual => {
                    r.0.push(ModelError::KeyformCountMismatch {
                        owner: owner.to_owned(),
                        expected,
                        actual,
                    });
                }
                Some(_) => {}
            },
        }
    }

    fn check_parameters(&self, r: &mut Report) {
        for (_, name, p) in self.parameters.iter() {
            let finite = p.min.is_finite() && p.max.is_finite() && p.default.is_finite();
            if !(finite && p.min < p.max && p.min <= p.default && p.default <= p.max) {
                r.0.push(ModelError::InvalidParameterRange {
                    owner: format!("parameter '{name}'"),
                });
            }
        }
    }

    fn check_bindings(&self, r: &mut Report) {
        for (id, binding) in self.bindings.iter() {
            let owner = format!("binding {id:?}");
            if binding.axes().len() > crate::layout::MAX_AXES as usize
                || binding.checked_keyform_count().is_none()
            {
                r.geometry(&owner, "axes");
            }
            for axis in binding.axes() {
                match self.parameters.get(axis.parameter) {
                    None => r.dangling(&owner, "axis.parameter"),
                    Some(p) => {
                        if axis
                            .keys
                            .iter()
                            .any(|&k| !k.is_finite() || k < p.min || k > p.max)
                        {
                            r.0.push(ModelError::KeyOutOfParameterRange {
                                owner: owner.clone(),
                            });
                        }
                    }
                }
            }
        }
    }

    fn check_parts(&self, r: &mut Report) {
        for (id, name, part) in self.parts.iter() {
            let owner = format!("part '{name}'");
            if !part.opacity.is_finite() {
                r.geometry(&owner, "opacity");
            }
            if let Some(parent) = part.parent
                && !self.parts.contains(parent)
            {
                r.dangling(&owner, "parent");
            }
            let parent_of = |p| self.parts.get(p).and_then(|part| part.parent);
            if has_cycle(id, self.parts.len(), parent_of) {
                r.0.push(ModelError::Cycle { owner });
            }
        }
    }

    fn check_meshes(&self, r: &mut Report) {
        for (id, name, mesh) in self.meshes.iter() {
            let owner = format!("mesh '{name}'");
            if !self.parts.contains(mesh.part) {
                r.dangling(&owner, "part");
            }
            if let Some(parent) = mesh.parent
                && !self.deformer_exists(parent)
            {
                r.dangling(&owner, "parent");
            }
            if mesh.masks.iter().any(|&m| !self.meshes.contains(m)) {
                r.dangling(&owner, "masks");
            } else if has_mask_cycle(self, id) {
                r.0.push(ModelError::Cycle {
                    owner: owner.clone(),
                });
            }
            let n = mesh.positions.len();
            if !points_finite(&mesh.positions) {
                r.geometry(&owner, "positions");
            }
            if mesh.uvs.len() != n || !points_finite(&mesh.uvs) {
                r.geometry(&owner, "uvs");
            }
            if !mesh.opacity.is_finite()
                || !mesh.draw_order.is_finite()
                || !rgb_finite(mesh.multiply_color)
                || !rgb_finite(mesh.screen_color)
            {
                r.geometry(&owner, "attributes");
            }
            if mesh.indices.len() % 3 != 0 || mesh.indices.iter().any(|&i| i as usize >= n) {
                r.geometry(&owner, "indices");
            }
            if !mesh.influences.is_empty() {
                if mesh.influences.len() != n {
                    r.geometry(&owner, "influences");
                }
                let missing = mesh
                    .influences
                    .iter()
                    .flat_map(|inf| inf.bones.iter().flatten())
                    .any(|&b| !self.bones.contains(b));
                if missing {
                    r.dangling(&owner, "influences");
                }
                let bad_weights = mesh.influences.iter().any(|inf| {
                    inf.bones
                        .iter()
                        .zip(&inf.weights)
                        .any(|(&b, &w)| !w.is_finite() || w < 0.0 || (b.is_none() && w != 0.0))
                });
                if bad_weights {
                    r.geometry(&owner, "influences");
                }
            }
            if let Some(grid) = &mesh.keyforms {
                self.check_grid_size(r, &owner, grid.binding, grid.keyforms.len());
                if grid
                    .keyforms
                    .iter()
                    .any(|k| k.positions.len() != n || !points_finite(&k.positions))
                {
                    r.geometry(&owner, "keyforms.positions");
                }
                if grid.keyforms.iter().any(|k| {
                    !k.opacity.is_finite()
                        || !k.draw_order.is_finite()
                        || !rgb_finite(k.multiply_color)
                        || !rgb_finite(k.screen_color)
                }) {
                    r.geometry(&owner, "keyforms.attributes");
                }
            }
        }
    }

    fn check_deformers(&self, r: &mut Report) {
        let total = self.warps.len() + self.rotations.len();
        let parent_of = |d| self.deformer_parent(d);

        for (id, name, warp) in self.warps.iter() {
            let owner = format!("warp deformer '{name}'");
            if self.rotations.find(name).is_some() {
                r.geometry(&owner, "name");
            }
            if !self.parts.contains(warp.part) {
                r.dangling(&owner, "part");
            }
            if let Some(parent) = warp.parent
                && !self.deformer_exists(parent)
            {
                r.dangling(&owner, "parent");
            }
            if has_cycle(DeformerRef::Warp(id), total, parent_of) {
                r.0.push(ModelError::Cycle {
                    owner: owner.clone(),
                });
            }
            let points = (warp.rows as usize).checked_add(1).and_then(|rows| {
                (warp.columns as usize)
                    .checked_add(1)
                    .and_then(|c| rows.checked_mul(c))
            });
            let bad_base = points.is_none_or(|p| {
                warp.rows == 0
                    || warp.columns == 0
                    || warp.base_points.len() != p
                    || !points_finite(&warp.base_points)
            });
            if bad_base {
                r.geometry(&owner, "base_points");
            }
            if let Some(rest) = warp.rest_points.as_ref()
                && (points.is_none_or(|p| rest.len() != p) || !points_finite(rest))
            {
                r.geometry(&owner, "rest_points");
            }
            if let Some(grid) = &warp.keyforms {
                self.check_grid_size(r, &owner, grid.binding, grid.keyforms.len());
                if grid.keyforms.iter().any(|k| {
                    points.is_none_or(|p| k.points.len() != p)
                        || !points_finite(&k.points)
                        || !k.opacity.is_finite()
                }) {
                    r.geometry(&owner, "keyforms.points");
                }
            }
        }

        for (id, name, rotation) in self.rotations.iter() {
            let owner = format!("rotation deformer '{name}'");
            if !self.parts.contains(rotation.part) {
                r.dangling(&owner, "part");
            }
            if let Some(parent) = rotation.parent
                && !self.deformer_exists(parent)
            {
                r.dangling(&owner, "parent");
            }
            if has_cycle(DeformerRef::Rotation(id), total, parent_of) {
                r.0.push(ModelError::Cycle {
                    owner: owner.clone(),
                });
            }
            if !rot_kf_finite(&rotation.base) {
                r.geometry(&owner, "base");
            }
            if let Some(grid) = &rotation.keyforms {
                self.check_grid_size(r, &owner, grid.binding, grid.keyforms.len());
                if grid.keyforms.iter().any(|k| !rot_kf_finite(k)) {
                    r.geometry(&owner, "keyforms");
                }
            }
        }
    }

    fn check_glues(&self, r: &mut Report) {
        for (_, name, glue) in self.glues.iter() {
            let owner = format!("glue '{name}'");
            let (a, b) = (self.meshes.get(glue.mesh_a), self.meshes.get(glue.mesh_b));
            if a.is_none() {
                r.dangling(&owner, "mesh_a");
            }
            if b.is_none() {
                r.dangling(&owner, "mesh_b");
            }
            if !glue.intensity.is_finite() {
                r.geometry(&owner, "intensity");
            }
            if let (Some(a), Some(b)) = (a, b) {
                let in_range = glue.nodes.iter().all(|n| {
                    (n.index_a as usize) < a.positions.len()
                        && (n.index_b as usize) < b.positions.len()
                        && n.weight.is_finite()
                        && (0.0..=1.0).contains(&n.weight)
                });
                if !in_range {
                    r.geometry(&owner, "nodes");
                }
            }
            if let Some(grid) = &glue.keyforms {
                self.check_grid_size(r, &owner, grid.binding, grid.keyforms.len());
                if grid.keyforms.iter().any(|k| !k.is_finite()) {
                    r.geometry(&owner, "keyforms");
                }
            }
        }
    }

    fn check_bones(&self, r: &mut Report) {
        for (id, name, bone) in self.bones.iter() {
            let owner = format!("bone '{name}'");
            if let Some(parent) = bone.parent
                && !self.bones.contains(parent)
            {
                r.dangling(&owner, "parent");
            }
            let parent_of = |b| self.bones.get(b).and_then(|bone| bone.parent);
            if has_cycle(id, self.bones.len(), parent_of) {
                r.0.push(ModelError::Cycle {
                    owner: owner.clone(),
                });
            }
            if !bone_tf_finite(&bone.base) {
                r.geometry(&owner, "base");
            }
            if let Some(grid) = &bone.keyforms {
                self.check_grid_size(r, &owner, grid.binding, grid.keyforms.len());
                if grid.keyforms.iter().any(|k| !bone_tf_finite(k)) {
                    r.geometry(&owner, "keyforms");
                }
            }
        }
    }

    /// Every mesh using a bone tree hangs from the same parent deformer (ADR-0021).
    fn check_bone_spaces(&self, r: &mut Report) {
        if self.bones.is_empty() {
            return;
        }
        let mut bone_root: HashMap<BoneId, BoneId> = HashMap::with_capacity(self.bones.len());
        let mut path: Vec<BoneId> = Vec::new();
        for (start, _, _) in self.bones.iter() {
            if bone_root.contains_key(&start) {
                continue;
            }
            path.clear();
            let mut cur = start;
            let root = loop {
                if let Some(&known) = bone_root.get(&cur) {
                    break known;
                }
                path.push(cur);
                if path.len() > self.bones.len() {
                    // Cycle reported by `check_bones`.
                    break cur;
                }
                match self.bones.get(cur).and_then(|b| b.parent) {
                    Some(parent) => cur = parent,
                    None => break cur,
                }
            };
            for &b in &path {
                bone_root.insert(b, root);
            }
        }

        let mut space: HashMap<BoneId, Option<DeformerRef>> = HashMap::new();
        let mut seen_in_mesh: HashSet<BoneId> = HashSet::new();
        for (_, _, mesh) in self.meshes.iter() {
            if mesh.influences.is_empty() {
                continue;
            }
            seen_in_mesh.clear();
            for inf in &mesh.influences {
                for &bone in inf.bones.iter().flatten() {
                    if !seen_in_mesh.insert(bone) {
                        continue;
                    }
                    let root = bone_root.get(&bone).copied().unwrap_or(bone);
                    match space.get(&root) {
                        None => {
                            space.insert(root, mesh.parent);
                        }
                        Some(&parent) if parent != mesh.parent => {
                            let name = self.bones.name(bone).unwrap_or_default();
                            r.geometry(&format!("bone '{name}'"), "space");
                        }
                        Some(_) => {}
                    }
                }
            }
        }
    }

    fn check_blend_shapes(&self, r: &mut Report) {
        for (_, name, shape) in self.blend_shapes.iter() {
            let owner = format!("blend shape '{name}'");
            if !self.parameters.contains(shape.parameter) {
                r.dangling(&owner, "parameter");
            }
            let bad_keys = shape.keys.len() != shape.weights.len()
                || shape.keys.iter().any(|k| !k.is_finite())
                || shape.weights.iter().any(|w| !w.is_finite())
                || shape.keys.windows(2).any(|w| w[0] >= w[1]);
            if bad_keys {
                r.geometry(&owner, "keys");
            }
            let target_len = match shape.target {
                BlendTarget::Mesh(id) => self.meshes.get(id).map(|m| m.positions.len()),
                BlendTarget::Warp(id) => self.warps.get(id).map(|w| w.base_points.len()),
            };
            match target_len {
                None => r.dangling(&owner, "target"),
                Some(n) if n != shape.deltas.len() || !points_finite(&shape.deltas) => {
                    r.geometry(&owner, "deltas");
                }
                Some(_) => {}
            }
        }
    }

    fn check_drivers(&self, r: &mut Report) {
        for (_, name, driver) in self.drivers.iter() {
            if !self.parameters.contains(driver.output) {
                r.dangling(&format!("driver '{name}'"), "output");
            }
        }
    }

    fn check_physics_io(
        &self,
        r: &mut Report,
        owner: &str,
        inputs: &[PhysicsInput],
        outputs: &[PhysicsOutput],
        particles: usize,
    ) {
        if inputs
            .iter()
            .any(|i| !self.parameters.contains(i.parameter))
        {
            r.dangling(owner, "inputs");
        }
        if inputs.iter().any(|i| !i.weight.is_finite()) {
            r.geometry(owner, "inputs");
        }
        if outputs
            .iter()
            .any(|o| !self.parameters.contains(o.parameter))
        {
            r.dangling(owner, "outputs");
        }
        if outputs
            .iter()
            .any(|o| !o.weight.is_finite() || !o.scale.is_finite())
        {
            r.geometry(owner, "outputs");
        }
        if outputs.iter().any(|o| o.particle >= particles) {
            r.geometry(owner, "outputs.particle");
        }
    }

    fn check_physics(&self, r: &mut Report) {
        for group in &self.physics.pendulums {
            let owner = format!("pendulum '{}'", group.name);
            if group.name.is_empty() {
                r.geometry(&owner, "name");
            }
            if !range_finite(&group.position_range)
                || !range_finite(&group.angle_range)
                || group.particles.iter().any(|p| {
                    !p.position[0].is_finite()
                        || !p.position[1].is_finite()
                        || !p.mobility.is_finite()
                        || !p.delay.is_finite()
                        || !p.acceleration.is_finite()
                        || !p.radius.is_finite()
                        || p.radius < 0.0
                })
            {
                r.geometry(&owner, "particles");
            }
            self.check_physics_io(
                r,
                &owner,
                &group.inputs,
                &group.outputs,
                group.particles.len(),
            );
        }
        for chain in &self.physics.chains {
            let owner = format!("physics chain '{}'", chain.name);
            if chain.name.is_empty() {
                r.geometry(&owner, "name");
            }
            if !points_finite(&[chain.gravity, chain.wind])
                || chain.joints.iter().any(|j| {
                    !j.length.is_finite()
                        || j.length < 0.0
                        || !j.stiffness.is_finite()
                        || !j.damping.is_finite()
                })
            {
                r.geometry(&owner, "joints");
            }
            self.check_physics_io(r, &owner, &chain.inputs, &chain.outputs, chain.joints.len());
        }
    }

    fn check_settings(&self, r: &mut Report) {
        let settings = &self.settings;
        for (i, area) in settings.hit_areas.iter().enumerate() {
            let owner = format!("hit area '{}'", area.name);
            if !self.meshes.contains(area.mesh) {
                r.dangling(&owner, "mesh");
            }
            if area.name.is_empty() || settings.hit_areas[..i].iter().any(|a| a.name == area.name) {
                r.geometry(&owner, "name");
            }
        }
        for (i, (role, parameter)) in settings.standard.iter().enumerate() {
            let owner = format!("standard parameter {role:?}");
            if !self.parameters.contains(*parameter) {
                r.dangling(&owner, "parameter");
            }
            if settings.standard[..i]
                .iter()
                .any(|(other, _)| other == role)
            {
                r.geometry(&owner, "role");
            }
        }
    }

    fn check_playback(&self, r: &mut Report) {
        use crate::playback::CurveTarget;

        for (_, name, motion) in self.motions.iter() {
            let owner = format!("motion '{name}'");
            if !motion.duration.is_finite()
                || motion.duration < 0.0
                || !motion.fps.is_finite()
                || motion.fps <= 0.0
                || !motion.fade_in.is_finite()
                || motion.fade_in < 0.0
                || !motion.fade_out.is_finite()
                || motion.fade_out < 0.0
            {
                r.geometry(&owner, "timing");
            }
            let missing = motion.curves.iter().any(|c| match c.target {
                CurveTarget::Parameter(id) => !self.parameters.contains(id),
                CurveTarget::PartOpacity(id) => !self.parts.contains(id),
            });
            if missing {
                r.dangling(&owner, "curves");
            }
            let bad_curve = motion.curves.iter().any(|c| {
                !c.is_ordered()
                    || c.fade_in.is_some_and(|f| !f.is_finite() || f < 0.0)
                    || c.fade_out.is_some_and(|f| !f.is_finite() || f < 0.0)
            });
            if bad_curve {
                r.geometry(&owner, "curves");
            }
        }
        for (_, name, expression) in self.expressions.iter() {
            let owner = format!("expression '{name}'");
            if expression
                .parameters
                .iter()
                .any(|p| !self.parameters.contains(p.parameter))
            {
                r.dangling(&owner, "parameters");
            }
            if !expression.fade_in.is_finite()
                || expression.fade_in < 0.0
                || !expression.fade_out.is_finite()
                || expression.fade_out < 0.0
                || expression.parameters.iter().any(|p| !p.value.is_finite())
            {
                r.geometry(&owner, "parameters");
            }
        }
        if let Some(pose) = &self.pose {
            if !pose.fade_in.is_finite() || pose.fade_in < 0.0 {
                r.geometry("pose", "fade_in");
            }
            let missing = pose.groups.iter().flatten().any(|e| {
                !self.parts.contains(e.part) || e.linked.iter().any(|&p| !self.parts.contains(p))
            });
            if missing {
                r.dangling("pose", "groups");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arena::Id;
    use crate::driver::Driver;
    use crate::elements::{Parameter, ParameterId, Part, PartId};
    use crate::keyform::{Axis, Binding, KeyformGrid};
    use crate::rig::{
        ArtMesh, BlendShape, BlendTarget, Bone, BoneTransform, Glue, GlueNode, MeshKeyform,
        RotationDeformer, RotationKeyform, WarpDeformer,
    };

    fn base() -> (Model, ParameterId, PartId) {
        let mut m = Model::new();
        let p = m
            .parameters
            .insert("ParamAngleX", Parameter::new(-30.0, 30.0, 0.0))
            .unwrap();
        let part = m.parts.insert("Face", Part::default()).unwrap();
        (m, p, part)
    }

    fn triangle(part: PartId) -> ArtMesh {
        let pts = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        ArtMesh::new(part, pts.clone(), pts, vec![0, 1, 2])
    }

    fn mesh_keyform() -> MeshKeyform {
        MeshKeyform {
            positions: vec![[0.0; 2]; 3],
            opacity: 1.0,
            draw_order: 500.0,
            multiply_color: [1.0; 3],
            screen_color: [0.0; 3],
        }
    }

    fn three_keys(m: &mut Model, p: ParameterId) -> crate::keyform::BindingId {
        let axis = Axis {
            parameter: p,
            keys: vec![-30.0, 0.0, 30.0],
        };
        m.bindings.insert(Binding::new(vec![axis]).unwrap())
    }

    fn has(errors: &[ModelError], expected: ModelError) -> bool {
        errors.contains(&expected)
    }

    #[test]
    fn consistent_model_has_no_errors_and_shares_a_binding() {
        let (mut m, p, part) = base();
        let binding = three_keys(&mut m, p);

        let mut left = triangle(part);
        left.keyforms = Some(KeyformGrid::new(binding, vec![mesh_keyform(); 3]));
        let mut right = triangle(part);
        right.keyforms = Some(KeyformGrid::new(binding, vec![mesh_keyform(); 3]));
        let left = m.meshes.insert("Left", left).unwrap();
        let right = m.meshes.insert("Right", right).unwrap();

        let rot = m
            .rotations
            .insert(
                "Rot",
                RotationDeformer {
                    part,
                    parent: None,
                    base: RotationKeyform::default(),
                    keyforms: None,
                },
            )
            .unwrap();
        let warp = m
            .warps
            .insert(
                "Warp",
                WarpDeformer {
                    part,
                    parent: Some(DeformerRef::Rotation(rot)),
                    rows: 1,
                    columns: 1,
                    bezier: false,
                    base_points: vec![[0.0; 2]; 4],
                    rest_points: None,
                    keyforms: None,
                },
            )
            .unwrap();
        m.meshes.get_mut(left).unwrap().parent = Some(DeformerRef::Warp(warp));
        m.meshes.get_mut(right).unwrap().masks.push(left);
        let bone = m
            .bones
            .insert(
                "Root",
                Bone {
                    parent: None,
                    base: BoneTransform::default(),
                    keyforms: None,
                },
            )
            .unwrap();
        m.bones
            .insert(
                "Child",
                Bone {
                    parent: Some(bone),
                    base: BoneTransform::default(),
                    keyforms: None,
                },
            )
            .unwrap();
        m.glues
            .insert(
                "Glue",
                Glue {
                    mesh_a: left,
                    mesh_b: right,
                    nodes: vec![GlueNode {
                        index_a: 0,
                        index_b: 1,
                        weight: 0.5,
                    }],
                    intensity: 1.0,
                    keyforms: None,
                },
            )
            .unwrap();
        m.blend_shapes
            .insert(
                "Shape",
                BlendShape {
                    target: BlendTarget::Mesh(left),
                    parameter: p,
                    keys: vec![0.0, 30.0],
                    weights: vec![0.0, 1.0],
                    deltas: vec![[0.1, 0.0]; 3],
                },
            )
            .unwrap();
        m.drivers
            .insert(
                "Drive",
                Driver {
                    output: p,
                    expression: "0".into(),
                },
            )
            .unwrap();

        assert_eq!(m.validate(), vec![]);
    }

    #[test]
    fn removed_part_is_reported_as_dangling() {
        let (mut m, _, part) = base();
        m.meshes.insert("Mesh", triangle(part)).unwrap();
        m.parts.remove(part);
        assert!(has(
            &m.validate(),
            ModelError::DanglingReference {
                owner: "mesh 'Mesh'".into(),
                field: "part"
            }
        ));
    }

    #[test]
    fn removed_parameter_breaks_bindings_and_drivers() {
        let (mut m, p, _) = base();
        three_keys(&mut m, p);
        m.drivers
            .insert(
                "Drive",
                Driver {
                    output: p,
                    expression: String::new(),
                },
            )
            .unwrap();
        m.parameters.remove(p);
        let errors = m.validate();
        assert!(errors.iter().any(|e| matches!(
            e,
            ModelError::DanglingReference {
                field: "axis.parameter",
                ..
            }
        )));
        assert!(has(
            &errors,
            ModelError::DanglingReference {
                owner: "driver 'Drive'".into(),
                field: "output"
            }
        ));
    }

    #[test]
    fn keyform_count_must_match_the_binding() {
        let (mut m, p, part) = base();
        let binding = three_keys(&mut m, p);
        let mut mesh = triangle(part);
        mesh.keyforms = Some(KeyformGrid::new(binding, vec![mesh_keyform(); 2]));
        m.meshes.insert("Mesh", mesh).unwrap();
        assert!(has(
            &m.validate(),
            ModelError::KeyformCountMismatch {
                owner: "mesh 'Mesh'".into(),
                expected: 3,
                actual: 2
            }
        ));
    }

    #[test]
    fn keys_must_lie_within_the_parameter_range() {
        let (mut m, p, _) = base();
        let axis = Axis {
            parameter: p,
            keys: vec![0.0, 60.0],
        };
        m.bindings.insert(Binding::new(vec![axis]).unwrap());
        assert!(
            m.validate()
                .iter()
                .any(|e| matches!(e, ModelError::KeyOutOfParameterRange { .. }))
        );
    }

    #[test]
    fn invalid_parameter_range_is_reported() {
        let (mut m, _, _) = base();
        m.parameters
            .insert("Bad", Parameter::new(1.0, 0.0, 0.5))
            .unwrap();
        assert!(has(
            &m.validate(),
            ModelError::InvalidParameterRange {
                owner: "parameter 'Bad'".into()
            }
        ));
    }

    #[test]
    fn mesh_geometry_is_checked() {
        let (mut m, _, part) = base();
        let mut mesh = triangle(part);
        mesh.uvs.pop();
        mesh.indices = vec![0, 1, 3];
        m.meshes.insert("Mesh", mesh).unwrap();
        let errors = m.validate();
        for field in ["uvs", "indices"] {
            assert!(has(
                &errors,
                ModelError::GeometryMismatch {
                    owner: "mesh 'Mesh'".into(),
                    field
                }
            ));
        }
    }

    #[test]
    fn parent_cycles_are_reported() {
        let (mut m, _, part) = base();
        let rot = |parent| RotationDeformer {
            part,
            parent,
            base: RotationKeyform::default(),
            keyforms: None,
        };
        let a = m.rotations.insert("A", rot(None)).unwrap();
        let b = m
            .rotations
            .insert("B", rot(Some(DeformerRef::Rotation(a))))
            .unwrap();
        m.rotations.get_mut(a).unwrap().parent = Some(DeformerRef::Rotation(b));
        assert!(has(
            &m.validate(),
            ModelError::Cycle {
                owner: "rotation deformer 'A'".into()
            }
        ));

        let (mut m, _, _) = base();
        let bone = |parent| Bone {
            parent,
            base: BoneTransform::default(),
            keyforms: None,
        };
        let root = m.bones.insert("Root", bone(None)).unwrap();
        m.bones.get_mut(root).unwrap().parent = Some(root);
        assert!(has(
            &m.validate(),
            ModelError::Cycle {
                owner: "bone 'Root'".into()
            }
        ));
    }

    #[test]
    fn warp_and_glue_and_blend_shape_sizes_are_checked() {
        let (mut m, p, part) = base();
        m.warps
            .insert(
                "Warp",
                WarpDeformer {
                    part,
                    parent: None,
                    rows: 2,
                    columns: 2,
                    bezier: true,
                    base_points: vec![[0.0; 2]; 4],
                    rest_points: None,
                    keyforms: None,
                },
            )
            .unwrap();
        let a = m.meshes.insert("A", triangle(part)).unwrap();
        let b = m.meshes.insert("B", triangle(part)).unwrap();
        m.glues
            .insert(
                "Glue",
                Glue {
                    mesh_a: a,
                    mesh_b: b,
                    nodes: vec![GlueNode {
                        index_a: 5,
                        index_b: 0,
                        weight: 0.5,
                    }],
                    intensity: 1.0,
                    keyforms: None,
                },
            )
            .unwrap();
        m.blend_shapes
            .insert(
                "Shape",
                BlendShape {
                    target: BlendTarget::Mesh(a),
                    parameter: p,
                    keys: vec![0.0],
                    weights: vec![],
                    deltas: vec![[0.0; 2]; 2],
                },
            )
            .unwrap();
        let errors = m.validate();
        for (owner, field) in [
            ("warp deformer 'Warp'", "base_points"),
            ("glue 'Glue'", "nodes"),
            ("blend shape 'Shape'", "keys"),
            ("blend shape 'Shape'", "deltas"),
        ] {
            assert!(
                has(
                    &errors,
                    ModelError::GeometryMismatch {
                        owner: owner.into(),
                        field
                    }
                ),
                "{owner} {field}"
            );
        }
    }

    #[test]
    fn removed_mask_mesh_is_reported_as_dangling() {
        let (mut m, _, part) = base();
        let ghost: Id<ArtMesh> = m.meshes.insert("Tmp", triangle(part)).unwrap();
        m.meshes.remove(ghost);
        let mut mesh = triangle(part);
        mesh.masks.push(ghost);
        m.meshes.insert("Mesh", mesh).unwrap();
        assert!(has(
            &m.validate(),
            ModelError::DanglingReference {
                owner: "mesh 'Mesh'".into(),
                field: "masks"
            }
        ));
    }

    #[test]
    fn mask_cycles_name_collisions_and_non_finite_values_are_rejected() {
        let (mut m, _, part) = base();
        let a = m.meshes.insert("A", triangle(part)).unwrap();
        let b = m.meshes.insert("B", triangle(part)).unwrap();
        m.meshes.get_mut(a).unwrap().masks.push(b);
        m.meshes.get_mut(b).unwrap().masks.push(a);
        m.meshes.get_mut(a).unwrap().opacity = f32::INFINITY;
        m.warps
            .insert(
                "Same",
                WarpDeformer {
                    part,
                    parent: None,
                    rows: 1,
                    columns: 1,
                    bezier: false,
                    base_points: vec![[0.0; 2]; 4],
                    rest_points: None,
                    keyforms: None,
                },
            )
            .unwrap();
        m.rotations
            .insert(
                "Same",
                RotationDeformer {
                    part,
                    parent: None,
                    base: RotationKeyform::default(),
                    keyforms: None,
                },
            )
            .unwrap();
        let errs = m.validate();
        assert!(has(
            &errs,
            ModelError::Cycle {
                owner: "mesh 'A'".into()
            }
        ));
        assert!(has(
            &errs,
            ModelError::GeometryMismatch {
                owner: "mesh 'A'".into(),
                field: "attributes"
            }
        ));
        assert!(has(
            &errs,
            ModelError::GeometryMismatch {
                owner: "warp deformer 'Same'".into(),
                field: "name"
            }
        ));
    }
}
