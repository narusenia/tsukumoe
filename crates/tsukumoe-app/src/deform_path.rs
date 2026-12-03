// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Deform Path tool: place Catmull-Rom spline control curves over a mesh or warp
//! deformer and drag control points to bend the target smoothly along the curve.
//!
//! Paths are editor-only helper geometry kept with the project (`editor/deform-paths.json`);
//! dragging a control point previews live via [`Preview::Mesh`] / [`Preview::Warp`] and
//! commits a single undoable model command (`SetMeshPositions` / `SetWarpBasePoints`),
//! automatically routed to keyforms when the target is parameter-bound.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use tsukumoe_core::command::Command;
use tsukumoe_core::deformer_space::Space;
use tsukumoe_core::elements::{ParameterId, Point};
use tsukumoe_core::model::Model;

use crate::mesh_tool::{Mapper, Op};
use crate::scene::Preview;

/// Where deform paths are stored inside the project archive/folder.
pub const DEFORM_PATHS_PATH: &str = "editor/deform-paths.json";

/// Screen radius (points) for picking path control points.
pub const PICK_RADIUS: f32 = 9.0;
const DRAG_THRESHOLD: f32 = 3.0;
/// Samples per Catmull-Rom segment for smooth curve evaluation & closest-point binding.
pub const SAMPLES_PER_SEG: usize = 24;

/// Which model element a deform path acts on.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PathTarget {
    Mesh { name: String },
    Warp { name: String },
}

impl PathTarget {
    pub fn name(&self) -> &str {
        match self {
            Self::Mesh { name } | Self::Warp { name } => name,
        }
    }

    pub fn exists(&self, model: &Model) -> bool {
        match self {
            Self::Mesh { name } => model.meshes().find(name).is_some(),
            Self::Warp { name } => model.warps().find(name).is_some(),
        }
    }

    pub fn space(&self, model: &Model, at: &dyn Fn(ParameterId) -> f32) -> Space {
        let parent = match self {
            Self::Mesh { name } => model
                .meshes()
                .find(name)
                .and_then(|id| model.meshes().get(id))
                .and_then(|m| m.parent),
            Self::Warp { name } => model
                .warps()
                .find(name)
                .and_then(|id| model.warps().get(id))
                .and_then(|w| w.parent),
        };
        Space::of_at(model, parent, at).unwrap_or(Space::Drawing)
    }

    pub fn stored_points(&self, model: &Model, at: &dyn Fn(ParameterId) -> f32) -> Option<Vec<Point>> {
        match self {
            Self::Mesh { name } => crate::keyed::mesh_stored(model, name, at),
            Self::Warp { name } => crate::keyed::warp_stored(model, name, at),
        }
    }
}

/// One Catmull-Rom deform path bound to a mesh or warp deformer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeformPath {
    pub id: u64,
    pub target: PathTarget,
    /// Control points in the target's stored coordinate space.
    pub points: Vec<Point>,
    /// Influence width in target-local units (`0.0` = whole target follows the curve).
    #[serde(default)]
    pub width: f32,
}

/// All deform paths kept with the project.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DeformPaths {
    #[serde(default)]
    pub next_id: u64,
    #[serde(default)]
    pub paths: Vec<DeformPath>,
}

impl DeformPaths {
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    pub fn from_json(bytes: &[u8]) -> Self {
        let mut parsed: Self = serde_json::from_slice(bytes).unwrap_or_default();
        let max_id = parsed.paths.iter().map(|p| p.id).max().unwrap_or(0);
        if parsed.next_id <= max_id {
            parsed.next_id = max_id + 1;
        }
        parsed
    }

    pub fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec_pretty(self).unwrap_or_default()
    }

    pub fn add_path(&mut self, target: PathTarget, width: f32) -> u64 {
        let id = self.next_id.max(1);
        self.next_id = id + 1;
        self.paths.push(DeformPath {
            id,
            target,
            points: Vec::new(),
            width: width.max(0.0),
        });
        id
    }

    pub fn get(&self, id: u64) -> Option<&DeformPath> {
        self.paths.iter().find(|p| p.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut DeformPath> {
        self.paths.iter_mut().find(|p| p.id == id)
    }

    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.paths.len();
        self.paths.retain(|p| p.id != id);
        self.paths.len() != before
    }

    pub fn for_target<'a>(&'a self, target: &'a PathTarget) -> impl Iterator<Item = &'a DeformPath> {
        self.paths.iter().filter(move |p| &p.target == target)
    }

    pub fn retain_existing(&mut self, model: &Model) {
        self.paths.retain(|p| p.target.exists(model));
    }

    pub fn rename_mesh(&mut self, from: &str, to: &str) {
        for p in &mut self.paths {
            if let PathTarget::Mesh { name } = &mut p.target
                && name == from
            {
                to.clone_into(name);
            }
        }
    }

    pub fn rename_warp(&mut self, from: &str, to: &str) {
        for p in &mut self.paths {
            if let PathTarget::Warp { name } = &mut p.target
                && name == from
            {
                to.clone_into(name);
            }
        }
    }

    pub fn count_for(&self, target: &PathTarget) -> usize {
        self.paths.iter().filter(|p| &p.target == target).count()
    }
}

/// Evaluates a Catmull-Rom spline through `p1` and `p2` at `t` in `0..=1`.
fn catmull_rom(p0: [f64; 2], p1: [f64; 2], p2: [f64; 2], p3: [f64; 2], t: f64) -> [f64; 2] {
    let t2 = t * t;
    let t3 = t2 * t;
    let eval = |a: f64, b: f64, c: f64, d: f64| {
        0.5 * ((2.0 * b)
            + (-a + c) * t
            + (2.0 * a - 5.0 * b + 4.0 * c - d) * t2
            + (-a + 3.0 * b - 3.0 * c + d) * t3)
    };
    [
        eval(p0[0], p1[0], p2[0], p3[0]),
        eval(p0[1], p1[1], p2[1], p3[1]),
    ]
}

fn p64(p: Point) -> [f64; 2] {
    [f64::from(p[0]), f64::from(p[1])]
}

fn pt(p: [f64; 2]) -> Point {
    [p[0] as f32, p[1] as f32]
}

/// Evaluates a curve defined by `control` points at continuous parameter `u`
/// in `0.0 ..= (control.len() - 1) as f64`, returning `(position, unit_tangent)`.
pub fn eval_curve(control: &[Point], u: f64) -> Option<([f64; 2], [f64; 2])> {
    let n = control.len();
    if n < 2 {
        return None;
    }
    let max_u = (n - 1) as f64;
    let u = u.clamp(0.0, max_u);
    let seg = (u.floor() as usize).min(n - 2);
    let t = u - seg as f64;

    let get = |idx: isize| -> [f64; 2] {
        if idx < 0 {
            let a = p64(control[0]);
            let b = p64(control[1]);
            [2.0 * a[0] - b[0], 2.0 * a[1] - b[1]]
        } else if idx >= n as isize {
            let a = p64(control[n - 1]);
            let b = p64(control[n - 2]);
            [2.0 * a[0] - b[0], 2.0 * a[1] - b[1]]
        } else {
            p64(control[idx as usize])
        }
    };

    let p0 = get(seg as isize - 1);
    let p1 = get(seg as isize);
    let p2 = get(seg as isize + 1);
    let p3 = get(seg as isize + 2);
    let pos = catmull_rom(p0, p1, p2, p3, t);

    // Central difference for smooth, singularity-free tangent.
    let eps = 1e-4_f64;
    let u_a = (u - eps).max(0.0);
    let u_b = (u + eps).min(max_u);
    let pos_at = |uu: f64| {
        let s = (uu.floor() as usize).min(n - 2);
        let tt = uu - s as f64;
        catmull_rom(
            get(s as isize - 1),
            get(s as isize),
            get(s as isize + 1),
            get(s as isize + 2),
            tt,
        )
    };
    let a = pos_at(u_a);
    let b = pos_at(u_b);
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = dx.hypot(dy);
    let tangent = if len > 1e-9 {
        [dx / len, dy / len]
    } else {
        let dx2 = p2[0] - p1[0];
        let dy2 = p2[1] - p1[1];
        let len2 = dx2.hypot(dy2);
        if len2 > 1e-9 {
            [dx2 / len2, dy2 / len2]
        } else {
            [1.0, 0.0]
        }
    };
    Some((pos, tangent))
}

/// Samples a curve densely into `(u, point)` pairs for rendering and closest-point search.
pub fn sample_curve(control: &[Point], samples_per_seg: usize) -> Vec<(f64, Point)> {
    let n = control.len();
    if n < 2 {
        return control.iter().enumerate().map(|(i, &p)| (i as f64, p)).collect();
    }
    let steps = samples_per_seg.max(4);
    let total = (n - 1) * steps;
    let mut out = Vec::with_capacity(total + 1);
    for i in 0..=total {
        let u = i as f64 / steps as f64;
        if let Some((pos, _)) = eval_curve(control, u) {
            out.push((u, pt(pos)));
        }
    }
    out
}

/// Binding of one vertex to a rest curve: parameter `u`, local frame offsets `(d_t, d_n)`,
/// and smooth falloff weight in `0..=1`.
#[derive(Clone, Copy, Debug)]
struct VertexBinding {
    u: f64,
    d_t: f64,
    d_n: f64,
    weight: f32,
}

/// Binds each vertex in `vertices` to its closest point on the Catmull-Rom curve
/// `rest_control`, with optional influence `width` (`0.0` = full global influence).
fn bind_vertices(rest_control: &[Point], vertices: &[Point], width: f32) -> Vec<VertexBinding> {
    let samples = sample_curve(rest_control, SAMPLES_PER_SEG);
    if samples.len() < 2 {
        return vec![
            VertexBinding {
                u: 0.0,
                d_t: 0.0,
                d_n: 0.0,
                weight: 0.0,
            };
            vertices.len()
        ];
    }
    vertices
        .iter()
        .map(|&v| {
            let vp = p64(v);
            let mut best_d2 = f64::INFINITY;
            let mut best_u = 0.0_f64;
            for pair in samples.windows(2) {
                let (ua, a) = (pair[0].0, p64(pair[0].1));
                let (ub, b) = (pair[1].0, p64(pair[1].1));
                let ab = [b[0] - a[0], b[1] - a[1]];
                let len2 = ab[0] * ab[0] + ab[1] * ab[1];
                let frac = if len2 > 1e-12 {
                    (((vp[0] - a[0]) * ab[0] + (vp[1] - a[1]) * ab[1]) / len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let q = [a[0] + ab[0] * frac, a[1] + ab[1] * frac];
                let dx = vp[0] - q[0];
                let dy = vp[1] - q[1];
                let d2 = dx * dx + dy * dy;
                if d2 < best_d2 {
                    best_d2 = d2;
                    best_u = ua + (ub - ua) * frac;
                }
            }
            let Some((c0, t0)) = eval_curve(rest_control, best_u) else {
                return VertexBinding {
                    u: 0.0,
                    d_t: 0.0,
                    d_n: 0.0,
                    weight: 0.0,
                };
            };
            let n0 = [-t0[1], t0[0]];
            let diff = [vp[0] - c0[0], vp[1] - c0[1]];
            let d_t = diff[0] * t0[0] + diff[1] * t0[1];
            let d_n = diff[0] * n0[0] + diff[1] * n0[1];
            let dist = best_d2.sqrt() as f32;
            let weight = if width <= 0.0 {
                1.0
            } else if dist >= width {
                0.0
            } else {
                let s = 1.0 - dist / width;
                s * s * (3.0 - 2.0 * s)
            };
            VertexBinding {
                u: best_u,
                d_t,
                d_n,
                weight,
            }
        })
        .collect()
}

/// Applies the deformation from `rest_control` -> `new_control` to `orig_vertices`
/// using precomputed `bindings`.
fn apply_bindings(
    new_control: &[Point],
    orig_vertices: &[Point],
    bindings: &[VertexBinding],
) -> Vec<Point> {
    orig_vertices
        .iter()
        .zip(bindings)
        .map(|(&orig, b)| {
            if b.weight <= 0.0 {
                return orig;
            }
            let Some((c1, t1)) = eval_curve(new_control, b.u) else {
                return orig;
            };
            let n1 = [-t1[1], t1[0]];
            let target = [
                (c1[0] + t1[0] * b.d_t + n1[0] * b.d_n) as f32,
                (c1[1] + t1[1] * b.d_t + n1[1] * b.d_n) as f32,
            ];
            let w = b.weight;
            [
                orig[0] + (target[0] - orig[0]) * w,
                orig[1] + (target[1] - orig[1]) * w,
            ]
        })
        .collect()
}

/// Sub-modes of the Deform Path tool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PathMode {
    /// Drag control points to bend the target (Alt+drag repositions without deforming).
    #[default]
    Edit,
    /// Click on canvas to place control points along a path.
    Add,
}

#[derive(Clone, Debug)]
struct DragState {
    path_id: u64,
    start_screen: [f32; 2],
    now_screen: [f32; 2],
    orig_points: Vec<Point>,
    /// Indices of control points moving together.
    moving: Vec<usize>,
    /// When false (`Alt` held), only moves the path control points without deforming target.
    deform: bool,
    target: PathTarget,
    orig_stored: Vec<Point>,
    bindings: Vec<VertexBinding>,
}

/// Transient state of the Deform Path tool (not saved; paths themselves live in `ViewState::deform_paths`).
#[derive(Clone, Debug, Default)]
pub struct PathTool {
    pub mode: PathMode,
    /// Currently active path id.
    pub active_path: Option<u64>,
    /// Selected control point indices within `active_path`.
    pub selected_points: BTreeSet<usize>,
    /// Default influence width for new paths (`0.0` = whole target).
    pub default_width: f32,
    drag: Option<DragState>,
    pub tuning: crate::options::Tuning,
}

/// Result of releasing a deform-path control-point drag.
///
/// The caller applies `after_points` to [`DeformPaths`] only after `op` (when
/// present) succeeds on the model, so off-key refusals never desynchronize the
/// curve from the mesh/warp and undo/redo can restore `before_points` in lockstep.
#[derive(Clone, Debug)]
pub struct PathRelease {
    pub path_id: u64,
    pub before_points: Vec<Point>,
    pub after_points: Vec<Point>,
    pub op: Option<Op>,
}

impl PathTool {
    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn cancel(&mut self) {
        self.drag = None;
    }

    pub fn sanitize(&mut self, paths: &DeformPaths) {
        self.drag = None;
        if let Some(id) = self.active_path {
            match paths.get(id) {
                Some(p) => self.selected_points.retain(|&i| i < p.points.len()),
                None => {
                    self.active_path = None;
                    self.selected_points.clear();
                }
            }
        } else {
            self.selected_points.clear();
        }
    }

    /// Picks the closest control point of any path on `target` within screen radius.
    pub fn pick_point(
        &self,
        paths: &DeformPaths,
        target: &PathTarget,
        space: &Space,
        mapper: &Mapper,
        screen: [f32; 2],
    ) -> Option<(u64, usize)> {
        let radius = self.tuning.vertex_radius.max(PICK_RADIUS);
        let mut best: Option<(u64, usize, f32)> = None;
        for path in paths.for_target(target) {
            for (i, &p) in path.points.iter().enumerate() {
                let s = mapper.to_screen(space.point_to_world(p));
                let d = (s[0] - screen[0]).hypot(s[1] - screen[1]);
                if d <= radius && best.is_none_or(|(_, _, bd)| d < bd) {
                    best = Some((path.id, i, d));
                }
            }
        }
        best.map(|(id, i, _)| (id, i))
    }

    /// Picks the closest curve segment of any path on `target` within screen radius,
    /// returning `(path_id, insert_index, local_point)` so clicking can select or insert.
    pub fn pick_curve(
        &self,
        paths: &DeformPaths,
        target: &PathTarget,
        space: &Space,
        mapper: &Mapper,
        screen: [f32; 2],
    ) -> Option<(u64, usize, Point)> {
        let radius = self.tuning.edge_radius.max(8.0);
        let mut best: Option<(u64, usize, Point, f32)> = None;
        for path in paths.for_target(target) {
            if path.points.len() < 2 {
                continue;
            }
            let samples = sample_curve(&path.points, 12);
            for pair in samples.windows(2) {
                let a_w = space.point_to_world(pair[0].1);
                let b_w = space.point_to_world(pair[1].1);
                let a = mapper.to_screen(a_w);
                let b = mapper.to_screen(b_w);
                let ab = [b[0] - a[0], b[1] - a[1]];
                let len2 = ab[0] * ab[0] + ab[1] * ab[1];
                let frac = if len2 > 1e-12 {
                    (((screen[0] - a[0]) * ab[0] + (screen[1] - a[1]) * ab[1]) / len2)
                        .clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let q = [a[0] + ab[0] * frac, a[1] + ab[1] * frac];
                let d = (screen[0] - q[0]).hypot(screen[1] - q[1]);
                if d <= radius && best.is_none_or(|(_, _, _, bd)| d < bd) {
                    let u = pair[0].0 + (pair[1].0 - pair[0].0) * f64::from(frac);
                    let insert_at = (u.floor() as usize + 1).min(path.points.len());
                    if let Some((pos, _)) = eval_curve(&path.points, u) {
                        best = Some((path.id, insert_at, pt(pos), d));
                    }
                }
            }
        }
        best.map(|(id, idx, p, _)| (id, idx, p))
    }

    /// Starts dragging the control point under `screen` (if any).
    #[allow(clippy::too_many_arguments)]
    pub fn press(
        &mut self,
        model: &Model,
        paths: &DeformPaths,
        target: &PathTarget,
        space: &Space,
        mapper: &Mapper,
        screen: [f32; 2],
        shift: bool,
        alt: bool,
        at: &dyn Fn(ParameterId) -> f32,
    ) -> bool {
        let Some((path_id, idx)) = self.pick_point(paths, target, space, mapper, screen) else {
            return false;
        };
        let Some(path) = paths.get(path_id) else {
            return false;
        };
        if self.active_path != Some(path_id) {
            self.active_path = Some(path_id);
            self.selected_points.clear();
        }
        if !self.selected_points.contains(&idx) {
            if !shift {
                self.selected_points.clear();
            }
            self.selected_points.insert(idx);
        }
        let moving: Vec<usize> = self.selected_points.iter().copied().collect();
        let deform = !alt && path.points.len() >= 2;
        let (orig_stored, bindings) = if deform {
            let stored = target.stored_points(model, at).unwrap_or_default();
            let bindings = bind_vertices(&path.points, &stored, path.width);
            (stored, bindings)
        } else {
            (Vec::new(), Vec::new())
        };
        self.drag = Some(DragState {
            path_id,
            start_screen: screen,
            now_screen: screen,
            orig_points: path.points.clone(),
            moving,
            deform,
            target: target.clone(),
            orig_stored,
            bindings,
        });
        true
    }

    pub fn drag_to(&mut self, screen: [f32; 2]) {
        if let Some(d) = &mut self.drag {
            d.now_screen = screen;
        }
    }

    /// Computes the preview control points for the path being dragged.
    pub fn preview_path_points(&self, space: &Space, mapper: &Mapper) -> Option<(u64, Vec<Point>)> {
        let d = self.drag.as_ref()?;
        let from_w = mapper.to_model(d.start_screen);
        let to_w = mapper.to_model(d.now_screen);
        let delta_w = [to_w[0] - from_w[0], to_w[1] - from_w[1]];
        let mut next = d.orig_points.clone();
        for &i in &d.moving {
            if let Some(&orig) = d.orig_points.get(i) {
                let w = space.point_to_world(orig);
                if let Ok(moved) = space.point_from_world([w[0] + delta_w[0], w[1] + delta_w[1]]) {
                    next[i] = moved;
                }
            }
        }
        Some((d.path_id, next))
    }

    /// Computes the live viewport [`Preview`] for the target Mesh/Warp while dragging.
    pub fn live_preview(&self, space: &Space, mapper: &Mapper) -> Option<Preview> {
        let d = self.drag.as_ref()?;
        if !d.deform {
            return None;
        }
        if (d.now_screen[0] - d.start_screen[0]).hypot(d.now_screen[1] - d.start_screen[1])
            < DRAG_THRESHOLD
        {
            return None;
        }
        let (_, new_points) = self.preview_path_points(space, mapper)?;
        let deformed = apply_bindings(&new_points, &d.orig_stored, &d.bindings);
        Some(match &d.target {
            PathTarget::Mesh { name } => Preview::Mesh {
                name: name.clone(),
                positions: deformed,
            },
            PathTarget::Warp { name } => Preview::Warp {
                name: name.clone(),
                points: deformed,
            },
        })
    }

    /// Finishes the drag without mutating `DeformPaths`, returning the before/after
    /// control points and optional model command (when `deform` was active and the
    /// pointer moved past threshold).
    pub fn release(&mut self, space: &Space, mapper: &Mapper) -> Option<PathRelease> {
        let d = self.drag.take()?;
        if (d.now_screen[0] - d.start_screen[0]).hypot(d.now_screen[1] - d.start_screen[1])
            < DRAG_THRESHOLD
        {
            return None;
        }
        let from_w = mapper.to_model(d.start_screen);
        let to_w = mapper.to_model(d.now_screen);
        let delta_w = [to_w[0] - from_w[0], to_w[1] - from_w[1]];
        let mut next = d.orig_points.clone();
        for &i in &d.moving {
            if let Some(&orig) = d.orig_points.get(i) {
                let w = space.point_to_world(orig);
                if let Ok(moved) = space.point_from_world([w[0] + delta_w[0], w[1] + delta_w[1]]) {
                    next[i] = moved;
                }
            }
        }
        let op = if d.deform && !d.orig_stored.is_empty() {
            let deformed = apply_bindings(&next, &d.orig_stored, &d.bindings);
            Some(match d.target {
                PathTarget::Mesh { name } => (
                    Command::SetMeshPositions {
                        name: name.clone(),
                        positions: deformed,
                    },
                    format!("path_deform_mesh: {name}"),
                ),
                PathTarget::Warp { name } => (
                    Command::SetWarpBasePoints {
                        name: name.clone(),
                        points: deformed,
                    },
                    format!("path_deform_warp: {name}"),
                ),
            })
        } else {
            None
        };
        Some(PathRelease {
            path_id: d.path_id,
            before_points: d.orig_points,
            after_points: next,
            op,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: Point, b: Point, eps: f32) -> bool {
        (a[0] - b[0]).abs() <= eps && (a[1] - b[1]).abs() <= eps
    }

    #[test]
    fn identity_curve_leaves_vertices_unchanged() {
        let ctrl = vec![[0.0, 0.0], [10.0, 0.0], [20.0, 0.0]];
        let verts = vec![[5.0, 2.0], [15.0, -3.0], [-2.0, 1.0], [23.0, -1.0]];
        let bindings = bind_vertices(&ctrl, &verts, 0.0);
        let out = apply_bindings(&ctrl, &verts, &bindings);
        for (a, b) in verts.iter().zip(&out) {
            assert!(near(*a, *b, 1e-2), "{a:?} -> {b:?}");
        }
    }

    #[test]
    fn bending_curve_deforms_vertices_and_respects_width_falloff() {
        let rest = vec![[0.0, 0.0], [10.0, 0.0], [20.0, 0.0]];
        let bent = vec![[0.0, 0.0], [10.0, 5.0], [20.0, 0.0]];
        // One vertex near middle of curve, one far outside width=4.0.
        let verts = vec![[10.0, 0.0], [10.0, 10.0]];
        let bindings = bind_vertices(&rest, &verts, 4.0);
        let out = apply_bindings(&bent, &verts, &bindings);
        assert!(out[0][1] > 4.5, "vertex on curve follows bend: {:?}", out[0]);
        assert!(
            near(out[1], verts[1], 1e-4),
            "vertex outside width stays fixed: {:?}",
            out[1]
        );
    }

    #[test]
    fn deform_paths_round_trip_json() {
        let mut store = DeformPaths::default();
        let id = store.add_path(PathTarget::Mesh { name: "Hair".into() }, 25.0);
        store.get_mut(id).unwrap().points = vec![[0.0, 0.0], [10.0, 5.0], [20.0, 0.0]];
        let json = store.to_json();
        let back = DeformPaths::from_json(&json);
        assert_eq!(back, store);
    }
}
