// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The deformer tool as plain state and functions: which deformer is being
//! edited, which grid points are selected, and what a drag is doing. Like
//! the mesh tool it never touches the model (ADR-0019): a drag only moves
//! the preview, and its release gives one command (`SetWarpBasePoints` or
//! `SetRotationBase`). Shapes are read at the base pose of the model, in the
//! drawing space; the viewport feeds pointer positions, `panels::deformer_overlay`
//! draws.

use std::collections::BTreeSet;

use tsukumoe_core::command::{Command, RotationBase};
use tsukumoe_core::deformer_space::Space;
use tsukumoe_core::elements::{ParameterId, Point};
use tsukumoe_core::model::Model;
use tsukumoe_core::proportional;
use tsukumoe_core::rig::DeformerRef;

use crate::deformer_ops::OpError;
use crate::mesh_tool::{Mapper, Op};
use crate::proportional::Proportional;

/// The actions of the deformer tool's right-click menu.
pub const MENU_ACTIONS: [&str; 3] = [
    "deformer.create-warp",
    "deformer.create-rotation",
    "deformer.reset",
];

/// A control point or a handle is picked within this many points of the pointer (default).
pub const PICK_RADIUS: f32 = 8.0;
/// A press that moves less than this many points is a click.
const DRAG_THRESHOLD: f32 = 3.0;

/// The handles of a rotation deformer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Handle {
    Origin,
    /// Sets the angle: sits on the local x axis.
    Angle,
    /// Sets the scale: sits on the local y axis, farther out for a bigger scale.
    Scale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Point(u32),
    Handle(Handle),
    Nothing,
}

/// A deformer as the tool edits it.
#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Warp {
        /// Control points in the parent's child space (the stored base).
        points: Vec<Point>,
        rows: u32,
        columns: u32,
        /// Whether Catmull-Rom bicubic smoothing is enabled on this warp.
        bezier: bool,
        /// The parent's child space.
        parent: Space,
    },
    Rotation {
        base: RotationBase,
        parent: Space,
        /// Handle length in the parent's units at scale 1.
        radius: f32,
    },
}

fn p64(p: Point) -> [f64; 2] {
    [f64::from(p[0]), f64::from(p[1])]
}

fn pt(p: [f64; 2]) -> Point {
    [p[0] as f32, p[1] as f32]
}

impl Shape {
    /// The shape of the deformer `name` with every parameter at its default.
    /// `radius_world` is how long the rotation handles are, in drawing units.
    pub fn of(model: &Model, name: &str, radius_world: f32) -> Option<Self> {
        let defaults = |id: ParameterId| model.parameters().get(id).map_or(0.0, |p| p.default);
        Self::of_at(model, name, radius_world, &defaults)
    }

    /// The shape as drawn when each parameter has the value `at` says: what a
    /// deformer with keyforms interpolates there, in the space its own
    /// parents have there (on a key, that keyform).
    pub fn of_at(
        model: &Model,
        name: &str,
        radius_world: f32,
        at: &dyn Fn(ParameterId) -> f32,
    ) -> Option<Self> {
        if let Some(id) = model.warps().find(name) {
            let w = model.warps().get(id)?;
            return Some(Self::Warp {
                points: crate::keyed::warp_stored(model, name, at)?,
                rows: w.rows,
                columns: w.columns,
                bezier: w.bezier,
                parent: Space::of_at(model, w.parent, at).ok()?,
            });
        }
        let id = model.rotations().find(name)?;
        let r = model.rotations().get(id)?;
        let parent = Space::of_at(model, r.parent, at).ok()?;
        let shape = crate::keyed::rotation_stored(model, name, at)?;
        // One parent unit is this long in the drawing space.
        let o = p64(shape.origin);
        let there = parent.to_world([o[0] + 1.0, o[1]]);
        let here = parent.to_world(o);
        let unit = (there[0] - here[0]).hypot(there[1] - here[1]);
        let radius = if unit > 1e-9 {
            radius_world / unit as f32
        } else {
            radius_world
        };
        Some(Self::Rotation {
            base: RotationBase::of(&shape),
            parent,
            radius,
        })
    }

    /// The control points (warp) in the drawing space, row by row.
    pub fn world_points(&self) -> Vec<Point> {
        match self {
            Self::Warp { points, parent, .. } => {
                points.iter().map(|&p| parent.point_to_world(p)).collect()
            }
            Self::Rotation { .. } => Vec::new(),
        }
    }

    /// The handles (rotation) in the drawing space.
    pub fn handles(&self) -> Vec<(Handle, Point)> {
        let Self::Rotation {
            base,
            parent,
            radius,
        } = self
        else {
            return Vec::new();
        };
        let (sin, cos) = f64::from(base.angle_degrees).to_radians().sin_cos();
        let sx = if base.reflect_x { -1.0 } else { 1.0 };
        let sy = if base.reflect_y { -1.0 } else { 1.0 };
        let (o, r, s) = (p64(base.origin), f64::from(*radius), f64::from(base.scale));
        let angle = [o[0] + r * cos * sx, o[1] + r * sin * sx];
        let scale = [o[0] - r * s * sin * sy, o[1] + r * s * cos * sy];
        vec![
            (Handle::Origin, parent.point_to_world(base.origin)),
            (Handle::Angle, parent.point_to_world(pt(angle))),
            (Handle::Scale, parent.point_to_world(pt(scale))),
        ]
    }

    /// The command that stores this shape in the deformer `name`.
    fn command(&self, name: &str) -> Command {
        match self {
            Self::Warp { points, .. } => Command::SetWarpBasePoints {
                name: name.to_owned(),
                points: points.clone(),
            },
            Self::Rotation { base, .. } => Command::SetRotationBase {
                name: name.to_owned(),
                base: *base,
            },
        }
    }

    /// The shape after moving the pointer's grip from `from` to `to` (drawing
    /// space): the selected control points, or the handle that was grabbed.
    fn dragged(
        &self,
        grab: Grab,
        selected: &BTreeSet<u32>,
        from: Point,
        to: Point,
        weights: Option<&[f32]>,
    ) -> Option<Self> {
        let mut out = self.clone();
        match (&mut out, grab) {
            (Self::Warp { points, parent, .. }, Grab::Points) => {
                let (a, b) = (from, to);
                let d = [b[0] - a[0], b[1] - a[1]];
                // With weights every point follows by its weight; else the selected ones whole.
                let follow: Vec<(usize, f32)> = match weights.filter(|w| w.len() == points.len()) {
                    Some(w) => (0..w.len())
                        .filter(|&i| w[i] > 0.0)
                        .map(|i| (i, w[i]))
                        .collect(),
                    None => selected.iter().map(|&i| (i as usize, 1.0)).collect(),
                };
                for (i, k) in follow {
                    let world = parent.point_to_world(*points.get(i)?);
                    points[i] = parent
                        .point_from_world([world[0] + d[0] * k, world[1] + d[1] * k])
                        .ok()?;
                }
            }
            (
                Self::Rotation {
                    base,
                    parent,
                    radius,
                },
                Grab::Handle(handle),
            ) => {
                let o_world = parent.point_to_world(base.origin);
                match handle {
                    Handle::Origin => {
                        let d = [to[0] - from[0], to[1] - from[1]];
                        base.origin = parent
                            .point_from_world([o_world[0] + d[0], o_world[1] + d[1]])
                            .ok()?;
                    }
                    Handle::Angle | Handle::Scale => {
                        let p = parent.point_from_world(to).ok()?;
                        let v = [
                            f64::from(p[0] - base.origin[0]),
                            f64::from(p[1] - base.origin[1]),
                        ];
                        let len = v[0].hypot(v[1]);
                        if len < 1e-9 {
                            return None;
                        }
                        if handle == Handle::Angle {
                            let sx = if base.reflect_x { -1.0 } else { 1.0 };
                            base.angle_degrees = (sx * v[1]).atan2(sx * v[0]).to_degrees() as f32;
                        } else {
                            base.scale = (len / f64::from(*radius)).clamp(0.01, 100.0) as f32;
                        }
                    }
                }
            }
            _ => return None,
        }
        Some(out)
    }
}

/// What a drag holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Grab {
    Points,
    Handle(Handle),
}

#[derive(Clone, Debug, PartialEq)]
enum Gesture {
    Pending {
        at: [f32; 2],
        hit: Hit,
        shift: bool,
    },
    Move {
        grab: Grab,
        from: [f32; 2],
        to: [f32; 2],
    },
    Rect {
        from: [f32; 2],
        to: [f32; 2],
        add: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeformerTool {
    deformer: Option<String>,
    points: BTreeSet<u32>,
    gesture: Option<Gesture>,
    /// Rows and columns of the warp `deformer.create-warp` makes; kept across deformers.
    pub grid: (u32, u32),
    /// Take the grid from the shape of what the warp surrounds (`deformer_ops::auto_grid`).
    pub grid_auto: bool,
    /// Cmd / Ctrl is held: dragging a rotation's origin moves everything
    /// under it too. Without it only the axis moves and what hangs from the
    /// rotation stays where it is drawn. Set by the viewport each frame.
    pub whole: bool,
    /// Proportional edit for grid points; the viewport copies the editor's options here.
    pub proportional: Proportional,
    /// Explicit hit-test thresholds copied from editor options.
    pub tuning: crate::options::Tuning,
}

impl Default for DeformerTool {
    fn default() -> Self {
        Self {
            deformer: None,
            points: BTreeSet::new(),
            gesture: None,
            grid: (4, 4),
            grid_auto: true,
            whole: false,
            proportional: Proportional::default(),
            tuning: crate::options::Tuning::default(),
        }
    }
}

/// The control point or handle under `at` (screen points), using default radius.
pub fn hit_test(shape: &Shape, m: &Mapper, at: [f32; 2]) -> Hit {
    hit_test_with_radius(shape, m, at, PICK_RADIUS)
}

/// The control point or handle under `at` (screen points) within `radius`.
pub fn hit_test_with_radius(shape: &Shape, m: &Mapper, at: [f32; 2], radius: f32) -> Hit {
    let near = |p: Point| {
        let s = m.to_screen(p);
        (s[0] - at[0]).hypot(s[1] - at[1])
    };
    // Handles first: they sit apart from the grid, but the origin may sit on a point.
    let handle = shape
        .handles()
        .into_iter()
        .map(|(h, p)| (h, near(p)))
        .filter(|&(_, d)| d <= radius)
        .min_by(|a, b| a.1.total_cmp(&b.1));
    if let Some((h, _)) = handle {
        return Hit::Handle(h);
    }
    shape
        .world_points()
        .iter()
        .enumerate()
        .map(|(i, &p)| (i, near(p)))
        .filter(|&(_, d)| d <= radius)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map_or(Hit::Nothing, |(i, _)| Hit::Point(i as u32))
}

fn polygon_area(ring: &[Point]) -> f32 {
    let n = ring.len();
    (0..n)
        .map(|i| ring[i][0] * ring[(i + 1) % n][1] - ring[(i + 1) % n][0] * ring[i][1])
        .sum::<f32>()
        .abs()
        / 2.0
}

fn inside(ring: &[Point], p: Point) -> bool {
    let n = ring.len();
    let mut odd = false;
    for i in 0..n {
        let (a, b) = (ring[i], ring[(i + 1) % n]);
        if (a[1] > p[1]) != (b[1] > p[1])
            && p[0] < a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0])
        {
            odd = !odd;
        }
    }
    odd
}

/// The deformer a click at `at` names: the origin of a rotation deformer
/// within reach, else the smallest warp whose grid covers the point.
pub fn pick_deformer(model: &Model, m: &Mapper, at: [f32; 2], radius_world: f32) -> Option<String> {
    let defaults = |id: ParameterId| model.parameters().get(id).map_or(0.0, |p| p.default);
    pick_deformer_at(model, m, at, radius_world, &defaults)
}

/// [`pick_deformer`] with the shapes as drawn at the parameter values `values` says.
pub fn pick_deformer_at(
    model: &Model,
    m: &Mapper,
    at: [f32; 2],
    radius_world: f32,
    values: &dyn Fn(ParameterId) -> f32,
) -> Option<String> {
    pick_deformer_at_with_radius(model, m, at, radius_world, PICK_RADIUS, values)
}

fn dist_to_segment(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let ab = [b[0] - a[0], b[1] - a[1]];
    let len2 = ab[0] * ab[0] + ab[1] * ab[1];
    if len2 <= 1e-12 {
        return (p[0] - a[0]).hypot(p[1] - a[1]);
    }
    let t = (((p[0] - a[0]) * ab[0] + (p[1] - a[1]) * ab[1]) / len2).clamp(0.0, 1.0);
    let q = [a[0] + ab[0] * t, a[1] + ab[1] * t];
    (p[0] - q[0]).hypot(p[1] - q[1])
}

/// All deformers hit at `at` (screen points), filtered by `allow`, tagged with
/// whether the hit was a direct handle/border hit (`true`) vs interior area hit (`false`).
/// Order: rotation handles/arms (nearest first), warp grid borders (nearest first),
/// then warp interiors (smallest area first).
pub fn pick_deformers_all_at(
    model: &Model,
    m: &Mapper,
    at: [f32; 2],
    radius_world: f32,
    pick_radius: f32,
    values: &dyn Fn(ParameterId) -> f32,
    allow: &dyn Fn(&crate::view::Selection) -> bool,
) -> Vec<(crate::view::Selection, bool)> {
    use crate::view::Selection;
    let world = m.to_model(at);
    let mut rotations: Vec<(Selection, f32)> = model
        .rotations()
        .iter()
        .filter_map(|(_, name, _)| {
            let sel = Selection::Rotation(name.to_owned());
            if !allow(&sel) {
                return None;
            }
            let shape = Shape::of_at(model, name, radius_world, values)?;
            let handles = shape.handles();
            let o = m.to_screen(handles.first()?.1);
            let mut best = (o[0] - at[0]).hypot(o[1] - at[1]);
            for &(_, hp) in handles.iter().skip(1) {
                let s = m.to_screen(hp);
                best = best.min((s[0] - at[0]).hypot(s[1] - at[1]));
                best = best.min(dist_to_segment(at, o, s));
            }
            (best <= pick_radius).then_some((sel, best))
        })
        .collect();
    rotations.sort_by(|a, b| a.1.total_cmp(&b.1));

    let border_radius = (pick_radius * 0.85).max(5.0);
    let mut border_warps: Vec<(Selection, f32)> = Vec::new();
    let mut interior_warps: Vec<(Selection, f32)> = Vec::new();
    for (_, name, w) in model.warps().iter() {
        let sel = Selection::Warp(name.to_owned());
        if !allow(&sel) {
            continue;
        }
        let Some(shape) = Shape::of_at(model, name, radius_world, values) else {
            continue;
        };
        let g = shape.world_points();
        let (rows, cols) = (w.rows as usize, w.columns as usize);
        if g.len() < (rows + 1) * (cols + 1) {
            continue;
        }
        let mut ring = Vec::new();
        ring.extend((0..=cols).map(|c| g[c]));
        ring.extend((1..=rows).map(|r| g[r * (cols + 1) + cols]));
        ring.extend((0..cols).rev().map(|c| g[rows * (cols + 1) + c]));
        ring.extend((1..rows).rev().map(|r| g[r * (cols + 1)]));
        let screen_ring: Vec<[f32; 2]> = ring.iter().map(|&p| m.to_screen(p)).collect();
        let mut edge_dist = f32::INFINITY;
        for i in 0..screen_ring.len() {
            let a = screen_ring[i];
            let b = screen_ring[(i + 1) % screen_ring.len()];
            edge_dist = edge_dist.min(dist_to_segment(at, a, b));
        }
        if edge_dist <= border_radius {
            border_warps.push((sel, edge_dist));
        } else if inside(&ring, world) {
            interior_warps.push((sel, polygon_area(&ring)));
        }
    }
    border_warps.sort_by(|a, b| a.1.total_cmp(&b.1));
    interior_warps.sort_by(|a, b| a.1.total_cmp(&b.1));

    let mut out = Vec::new();
    for (sel, _) in rotations {
        out.push((sel, true));
    }
    for (sel, _) in border_warps {
        out.push((sel, true));
    }
    for (sel, _) in interior_warps {
        out.push((sel, false));
    }
    out
}

/// [`pick_deformer_at`] with an explicit screen pick radius.
pub fn pick_deformer_at_with_radius(
    model: &Model,
    m: &Mapper,
    at: [f32; 2],
    radius_world: f32,
    pick_radius: f32,
    values: &dyn Fn(ParameterId) -> f32,
) -> Option<String> {
    pick_deformers_all_at(model, m, at, radius_world, pick_radius, values, &|_| true)
        .into_iter()
        .next()
        .map(|(sel, _)| match sel {
            crate::view::Selection::Warp(n) | crate::view::Selection::Rotation(n) => n,
            _ => unreachable!(),
        })
}

impl DeformerTool {
    pub fn deformer(&self) -> Option<&str> {
        self.deformer.as_deref()
    }

    /// Sets the deformer being edited; a different one drops the selection.
    pub fn set_deformer(&mut self, name: Option<&str>) {
        if self.deformer.as_deref() != name {
            *self = Self {
                deformer: name.map(str::to_owned),
                grid: self.grid,
                grid_auto: self.grid_auto,
                proportional: self.proportional,
                tuning: self.tuning,
                ..Self::default()
            };
        }
    }

    pub fn points(&self) -> &BTreeSet<u32> {
        &self.points
    }

    /// Drops references to deformers or control points that no longer exist in
    /// `model`, and cancels any in-flight drag gesture (e.g. after undo/redo).
    pub fn sanitize_model(&mut self, model: &Model) {
        self.gesture = None;
        let Some(name) = self.deformer.as_deref() else {
            self.points.clear();
            return;
        };
        if let Some(id) = model.warps().find(name) {
            let count = model
                .warps()
                .get(id)
                .map_or(0, |w| w.base_points.len() as u32);
            self.points.retain(|&p| p < count);
        } else if model.rotations().find(name).is_some() {
            self.points.clear();
        } else {
            self.deformer = None;
            self.points.clear();
        }
    }

    /// True while grid points are being dragged (not a handle or a box).
    pub fn is_moving_points(&self) -> bool {
        matches!(
            self.gesture,
            Some(Gesture::Move {
                grab: Grab::Points,
                ..
            })
        )
    }

    pub fn is_dragging(&self) -> bool {
        matches!(
            self.gesture,
            Some(Gesture::Move { .. } | Gesture::Rect { .. })
        )
    }

    pub fn rect(&self) -> Option<([f32; 2], [f32; 2])> {
        match self.gesture {
            Some(Gesture::Rect { from, to, .. }) => Some((from, to)),
            _ => None,
        }
    }

    /// Drops selected points that no longer exist.
    pub fn sanitize(&mut self, point_count: usize) {
        self.points.retain(|&p| (p as usize) < point_count);
    }

    fn select(&mut self, hit: Hit, shift: bool) {
        match hit {
            Hit::Point(i) => {
                if shift {
                    if !self.points.remove(&i) {
                        self.points.insert(i);
                    }
                } else {
                    self.points = BTreeSet::from([i]);
                }
            }
            Hit::Handle(_) | Hit::Nothing => {
                if !shift {
                    self.points.clear();
                }
            }
        }
    }

    pub fn press(&mut self, shape: &Shape, m: &Mapper, at: [f32; 2], shift: bool) {
        let hit = hit_test_with_radius(shape, m, at, self.tuning.vertex_radius);
        self.gesture = Some(Gesture::Pending { at, hit, shift });
    }

    pub fn drag(&mut self, to: [f32; 2]) {
        self.gesture = match self.gesture.take() {
            Some(Gesture::Pending { at, hit, shift }) => {
                if (to[0] - at[0]).hypot(to[1] - at[1]) < DRAG_THRESHOLD {
                    Some(Gesture::Pending { at, hit, shift })
                } else {
                    match hit {
                        Hit::Point(i) => {
                            // A point that is not selected is selected alone
                            // (with Shift, added) before the move.
                            if !self.points.contains(&i) {
                                if !shift {
                                    self.points.clear();
                                }
                                self.points.insert(i);
                            }
                            Some(Gesture::Move {
                                grab: Grab::Points,
                                from: at,
                                to,
                            })
                        }
                        Hit::Handle(h) => Some(Gesture::Move {
                            grab: Grab::Handle(h),
                            from: at,
                            to,
                        }),
                        Hit::Nothing => Some(Gesture::Rect {
                            from: at,
                            to,
                            add: shift,
                        }),
                    }
                }
            }
            Some(Gesture::Move { grab, from, .. }) => Some(Gesture::Move { grab, from, to }),
            Some(Gesture::Rect { from, add, .. }) => Some(Gesture::Rect { from, to, add }),
            None => None,
        };
    }

    pub fn cancel(&mut self) {
        self.gesture = None;
    }

    /// The shape with the drag applied, while a move is on. The model is not changed.
    pub fn preview(&self, shape: &Shape, m: &Mapper) -> Option<Shape> {
        let Some(Gesture::Move { grab, from, to }) = self.gesture else {
            return None;
        };
        let weights = self.weights(shape, grab, m);
        shape.dragged(
            grab,
            &self.points,
            m.to_model(from),
            m.to_model(to),
            weights.as_deref(),
        )
    }

    /// How far each grid point follows a drag of points with proportional
    /// edit on: the selected points whole, their neighbours (along the grid's
    /// rows and columns) less. `None` for handles and with it off.
    fn weights(&self, shape: &Shape, grab: Grab, m: &Mapper) -> Option<Vec<f32>> {
        let Shape::Warp { rows, columns, .. } = shape else {
            return None;
        };
        if grab != Grab::Points || !self.proportional.on {
            return None;
        }
        let base: Vec<u32> = self.points.iter().copied().collect();
        Some(proportional::weights(
            &shape.world_points(),
            &proportional::grid_edges(*rows, *columns),
            &base,
            &self.proportional.influence(m),
        ))
    }

    /// The weights of a points drag in progress, for the overlay's shading.
    pub fn drag_weights(&self, shape: &Shape, m: &Mapper) -> Option<Vec<f32>> {
        let Some(Gesture::Move { grab, .. }) = self.gesture else {
            return None;
        };
        self.weights(shape, grab, m)
    }

    /// The button is released: a click selects, a box selects the points
    /// inside, a move gives its one command.
    pub fn release(&mut self, name: &str, shape: &Shape, m: &Mapper) -> Option<Op> {
        match self.gesture.take()? {
            Gesture::Pending { hit, shift, .. } => {
                self.select(hit, shift);
                None
            }
            Gesture::Rect { from, to, add } => {
                if !add {
                    self.points.clear();
                }
                let (x0, x1) = (from[0].min(to[0]), from[0].max(to[0]));
                let (y0, y1) = (from[1].min(to[1]), from[1].max(to[1]));
                for (i, p) in shape.world_points().into_iter().enumerate() {
                    let s = m.to_screen(p);
                    if (x0..=x1).contains(&s[0]) && (y0..=y1).contains(&s[1]) {
                        self.points.insert(i as u32);
                    }
                }
                None
            }
            Gesture::Move { grab, from, to } => {
                if from == to {
                    return None;
                }
                let weights = self.weights(shape, grab, m);
                let moved = shape.dragged(
                    grab,
                    &self.points,
                    m.to_model(from),
                    m.to_model(to),
                    weights.as_deref(),
                )?;
                let label = match grab {
                    Grab::Points => "deformer_move_points",
                    Grab::Handle(Handle::Origin) => "deformer_move_origin",
                    Grab::Handle(Handle::Angle) => "deformer_rotate",
                    Grab::Handle(Handle::Scale) => "deformer_scale",
                };
                Some((moved.command(name), format!("{label}: {name}")))
            }
        }
    }

    /// While the origin of a rotation is dragged (without `whole`), or warp
    /// control points are dragged with `whole` (`Ctrl/Cmd`), returns the
    /// commands that edit the deformer while keeping its children in place.
    pub fn axis_drag(
        &self,
        name: &str,
        shape: &Shape,
        m: &Mapper,
        model: &Model,
    ) -> Option<Result<Op, OpError>> {
        let Some(Gesture::Move { grab, from, to }) = self.gesture else {
            return None;
        };
        if from == to {
            return None;
        }
        match (grab, shape) {
            (Grab::Handle(Handle::Origin), Shape::Rotation { .. }) if !self.whole => {
                let Shape::Rotation { base, .. } = shape.dragged(
                    Grab::Handle(Handle::Origin),
                    &self.points,
                    m.to_model(from),
                    m.to_model(to),
                    None,
                )?
                else {
                    return None;
                };
                Some(crate::deformer_ops::move_axis(model, name, base.origin))
            }
            (Grab::Points, Shape::Warp { .. }) if self.whole => {
                let weights = self.weights(shape, grab, m);
                let Shape::Warp { points, .. } = shape.dragged(
                    Grab::Points,
                    &self.points,
                    m.to_model(from),
                    m.to_model(to),
                    weights.as_deref(),
                )?
                else {
                    return None;
                };
                Some(crate::deformer_ops::reshape_warp_keeping_children(
                    model, name, points,
                ))
            }
            _ => None,
        }
    }

    /// [`Self::release`] that knows the model: dragging a rotation's origin
    /// moves the axis only (unless `whole`), so it needs the model to keep
    /// what hangs from it in place.
    pub fn release_in(
        &mut self,
        name: &str,
        shape: &Shape,
        m: &Mapper,
        model: &Model,
    ) -> Option<Result<Op, OpError>> {
        if let Some(op) = self.axis_drag(name, shape, m, model) {
            self.gesture = None;
            return Some(op);
        }
        self.release(name, shape, m).map(Ok)
    }

    /// The shape a release now would store, while a move is on.
    pub fn dragging(&self, shape: &Shape, m: &Mapper) -> Option<Shape> {
        let Some(Gesture::Move { from, to, .. }) = self.gesture else {
            return None;
        };
        if from == to {
            return None;
        }
        self.preview(shape, m)
    }

    /// A click that selects, without a press and release in between.
    pub fn click(&mut self, shape: &Shape, m: &Mapper, at: [f32; 2], shift: bool) {
        let hit = hit_test_with_radius(shape, m, at, self.tuning.vertex_radius);
        self.select(hit, shift);
    }
}

impl Shape {
    /// The live preview of this shape for deformer `name`.
    pub fn as_preview(&self, name: &str) -> crate::scene::Preview {
        match self {
            Self::Warp { points, .. } => crate::scene::Preview::Warp {
                name: name.to_owned(),
                points: points.clone(),
            },
            Self::Rotation { base, .. } => crate::scene::Preview::Rotation {
                name: name.to_owned(),
                base: *base,
            },
        }
    }
}

/// How a deformer relates to the one being edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Parent,
    Child,
}

/// The parents (up the chain) and the direct child deformers of `name`, as
/// shapes, for the overlay to show in other colours.
pub fn related(model: &Model, name: &str, radius_world: f32) -> Vec<(Role, Shape)> {
    let defaults = |id: ParameterId| model.parameters().get(id).map_or(0.0, |p| p.default);
    related_at(model, name, radius_world, &defaults)
}

/// [`related`] with the shapes as drawn at the parameter values `values` says.
pub fn related_at(
    model: &Model,
    name: &str,
    radius_world: f32,
    values: &dyn Fn(ParameterId) -> f32,
) -> Vec<(Role, Shape)> {
    let Some(me) = model
        .warps()
        .find(name)
        .map(DeformerRef::Warp)
        .or_else(|| model.rotations().find(name).map(DeformerRef::Rotation))
    else {
        return Vec::new();
    };
    let parent_of = |r: DeformerRef| match r {
        DeformerRef::Warp(id) => model.warps().get(id).and_then(|d| d.parent),
        DeformerRef::Rotation(id) => model.rotations().get(id).and_then(|d| d.parent),
    };
    let mut out = Vec::new();
    let mut up = parent_of(me);
    // Bounded: the model has no loops, but never trust that in a draw loop.
    for _ in 0..16 {
        let Some(r) = up else { break };
        if let Some(shape) =
            name_of(model, r).and_then(|n| Shape::of_at(model, &n, radius_world, values))
        {
            out.push((Role::Parent, shape));
        }
        up = parent_of(r);
    }
    let children = model
        .warps()
        .iter()
        .filter(|(_, _, d)| d.parent == Some(me))
        .map(|(_, n, _)| n.to_owned())
        .chain(
            model
                .rotations()
                .iter()
                .filter(|(_, _, d)| d.parent == Some(me))
                .map(|(_, n, _)| n.to_owned()),
        );
    for n in children {
        if let Some(shape) = Shape::of_at(model, &n, radius_world, values) {
            out.push((Role::Child, shape));
        }
    }
    out
}

/// The deformer a `DeformerRef` names, for callers that hold ids.
pub fn name_of(model: &Model, r: DeformerRef) -> Option<String> {
    match r {
        DeformerRef::Warp(id) => model.warps().name(id),
        DeformerRef::Rotation(id) => model.rotations().name(id),
    }
    .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2 x 2 warp over [0,4] x [0,4], a rotation at (6, 2), and a mesh under the warp.
    fn model() -> Model {
        let mut m = Model::new();
        let mut grid = Vec::new();
        for r in 0..3 {
            for c in 0..3 {
                grid.push([c as f32 * 2.0, r as f32 * 2.0]);
            }
        }
        for command in [
            Command::AddPart {
                name: "P".into(),
                parent: None,
            },
            Command::AddWarpDeformer {
                name: "Warp".into(),
                part: "P".into(),
                parent: None,
                rows: 2,
                columns: 2,
                base_points: grid,
            },
            Command::AddRotationDeformer {
                name: "Rot".into(),
                part: "P".into(),
                parent: None,
                base: RotationBase {
                    origin: [6.0, 2.0],
                    angle_degrees: 0.0,
                    scale: 1.0,
                    reflect_x: false,
                    reflect_y: false,
                },
            },
        ] {
            m.apply(command).unwrap();
        }
        m
    }

    /// Screen = model * 100 with y flipped, over [0, 8] x [0, 6].
    fn mapper() -> Mapper {
        Mapper {
            origin: [0.0, 0.0],
            size: [800.0, 600.0],
            view: [0.0, 0.0, 8.0, 6.0],
        }
    }

    fn at(x: f32, y: f32) -> [f32; 2] {
        mapper().to_screen([x, y])
    }

    fn tool(name: &str) -> DeformerTool {
        let mut t = DeformerTool::default();
        t.set_deformer(Some(name));
        t
    }

    #[test]
    fn clicks_select_points_and_a_box_adds_more() {
        let m = model();
        let shape = Shape::of(&m, "Warp", 0.5).unwrap();
        let mut t = tool("Warp");
        t.click(&shape, &mapper(), at(2.0, 2.0), false);
        assert_eq!(t.points().iter().copied().collect::<Vec<_>>(), [4]);
        t.click(&shape, &mapper(), at(0.0, 0.0), true);
        assert_eq!(t.points().len(), 2);
        t.click(&shape, &mapper(), at(2.0, 2.0), true);
        assert_eq!(t.points().iter().copied().collect::<Vec<_>>(), [0]);
        t.click(&shape, &mapper(), at(1.0, 3.0), false);
        assert!(t.points().is_empty());
        // A box over the right column.
        let a = at(3.5, -0.5);
        t.press(&shape, &mapper(), a, false);
        t.drag(at(4.5, 4.5));
        assert!(t.is_dragging() && t.rect().is_some());
        assert!(t.release("Warp", &shape, &mapper()).is_none());
        assert_eq!(t.points().iter().copied().collect::<Vec<_>>(), [2, 5, 8]);
    }

    #[test]
    fn dragging_a_point_previews_and_ends_in_one_command() {
        let mut m = model();
        let before = Shape::of(&m, "Warp", 0.5).unwrap();
        let mut t = tool("Warp");
        t.press(&before, &mapper(), at(2.0, 2.0), false);
        t.drag(at(2.0, 2.0));
        assert!(!t.is_dragging());
        t.drag(at(2.5, 2.25));
        let preview = t.preview(&before, &mapper()).unwrap();
        assert_ne!(preview, before);
        // The model is untouched until the command is applied.
        assert_eq!(Shape::of(&m, "Warp", 0.5).unwrap(), before);
        let live = t.dragging(&before, &mapper()).unwrap();
        let (command, label) = t.release("Warp", &before, &mapper()).unwrap();
        assert_eq!(command, live.command("Warp"));
        assert!(t.dragging(&before, &mapper()).is_none());
        assert_eq!(label, "deformer_move_points: Warp");
        m.apply(command).unwrap();
        let after = Shape::of(&m, "Warp", 0.5).unwrap().world_points();
        assert!((after[4][0] - 2.5).abs() < 1e-4 && (after[4][1] - 2.25).abs() < 1e-4);
        assert_eq!(after[0], before.world_points()[0]);
        assert!(m.undo());
        assert_eq!(Shape::of(&m, "Warp", 0.5).unwrap(), before);
    }

    #[test]
    fn several_selected_points_move_together_and_cancel_leaves_nothing() {
        let m = model();
        let shape = Shape::of(&m, "Warp", 0.5).unwrap();
        let mut t = tool("Warp");
        t.click(&shape, &mapper(), at(2.0, 2.0), false);
        t.click(&shape, &mapper(), at(4.0, 2.0), true);
        t.press(&shape, &mapper(), at(2.0, 2.0), false);
        t.drag(at(2.0, 3.0));
        let (command, _) = t.release("Warp", &shape, &mapper()).unwrap();
        let Command::SetWarpBasePoints { points, .. } = command else {
            panic!("a warp move sends SetWarpBasePoints");
        };
        assert!((points[4][1] - 3.0).abs() < 1e-4 && (points[5][1] - 3.0).abs() < 1e-4);
        assert_eq!(points[3], [0.0, 2.0]);
        t.press(&shape, &mapper(), at(2.0, 2.0), false);
        t.drag(at(1.0, 1.0));
        t.cancel();
        assert!(t.release("Warp", &shape, &mapper()).is_none());
    }

    #[test]
    fn proportional_edit_moves_the_neighbours_of_a_grid_point_along_the_grid() {
        let m = model();
        let shape = Shape::of(&m, "Warp", 0.5).unwrap();
        let mut t = tool("Warp");
        t.proportional.on = true;
        // 300 points are 3 units; the grid is 2 apart.
        t.proportional.radius = 300.0;
        t.proportional.falloff = proportional::Falloff::Linear;
        t.click(&shape, &mapper(), at(2.0, 2.0), false);
        t.press(&shape, &mapper(), at(2.0, 2.0), false);
        t.drag(at(2.0, 3.0));
        let weights = t.drag_weights(&shape, &mapper()).unwrap();
        assert_eq!(weights[4], 1.0);
        // Along the grid a corner is 4 away: out. A side neighbour is 2 away.
        assert_eq!(weights[0], 0.0);
        assert!((weights[1] - (1.0 - 2.0 / 3.0)).abs() < 1e-5);
        let live = t.dragging(&shape, &mapper()).unwrap();
        let Shape::Warp { points, .. } = &live else {
            panic!("a warp");
        };
        assert!((points[4][1] - 3.0).abs() < 1e-4);
        assert!(
            (points[1][1] - (0.0 + 1.0 / 3.0)).abs() < 1e-4,
            "{:?}",
            points[1]
        );
        assert_eq!(points[0], [0.0, 0.0]);
        let (command, _) = t.release("Warp", &shape, &mapper()).unwrap();
        let Command::SetWarpBasePoints { points: sent, .. } = command else {
            panic!("one SetWarpBasePoints");
        };
        assert_eq!(
            Shape::Warp {
                points: sent,
                rows: 2,
                columns: 2,
                bezier: false,
                parent: Space::Drawing
            },
            live
        );
    }

    #[test]
    fn proportional_edit_is_off_by_default_and_never_touches_handles() {
        let m = model();
        let shape = Shape::of(&m, "Warp", 0.5).unwrap();
        let mut t = tool("Warp");
        t.click(&shape, &mapper(), at(2.0, 2.0), false);
        t.press(&shape, &mapper(), at(2.0, 2.0), false);
        t.drag(at(2.0, 3.0));
        assert!(t.drag_weights(&shape, &mapper()).is_none());
        let live = t.dragging(&shape, &mapper()).unwrap();
        let Shape::Warp { points, .. } = &live else {
            panic!("a warp");
        };
        assert_eq!(points[1], [2.0, 0.0]);
        // A rotation has no weights even with the option on.
        let rot = Shape::of(&m, "Rot", 0.5).unwrap();
        let mut t = tool("Rot");
        t.proportional.on = true;
        let origin = rot
            .handles()
            .into_iter()
            .find(|(h, _)| *h == Handle::Origin)
            .unwrap()
            .1;
        t.press(&rot, &mapper(), mapper().to_screen(origin), false);
        t.drag([
            mapper().to_screen(origin)[0] + 30.0,
            mapper().to_screen(origin)[1],
        ]);
        assert!(t.drag_weights(&rot, &mapper()).is_none());
    }

    #[test]
    fn the_rotation_handles_set_origin_angle_and_scale() {
        let mut m = model();
        let shape = Shape::of(&m, "Rot", 1.0).unwrap();
        let handles: std::collections::BTreeMap<_, _> = shape.handles().into_iter().collect();
        assert_eq!(handles[&Handle::Origin], [6.0, 2.0]);
        assert_eq!(handles[&Handle::Angle], [7.0, 2.0]);
        assert_eq!(handles[&Handle::Scale], [6.0, 3.0]);
        let base = |m: &Model| {
            RotationBase::of(
                &m.rotations()
                    .get(m.rotations().find("Rot").unwrap())
                    .unwrap()
                    .base,
            )
        };
        // Origin.
        let mut t = tool("Rot");
        t.press(&shape, &mapper(), at(6.0, 2.0), false);
        t.drag(at(6.5, 2.5));
        let (c, label) = t.release("Rot", &shape, &mapper()).unwrap();
        assert_eq!(label, "deformer_move_origin: Rot");
        m.apply(c).unwrap();
        assert!((base(&m).origin[0] - 6.5).abs() < 1e-4 && (base(&m).origin[1] - 2.5).abs() < 1e-4);
        // Angle: drag the x handle straight up from the origin: 90 degrees.
        let shape = Shape::of(&m, "Rot", 1.0).unwrap();
        t.press(&shape, &mapper(), at(7.5, 2.5), false);
        t.drag(at(6.5, 3.5));
        let (c, label) = t.release("Rot", &shape, &mapper()).unwrap();
        assert_eq!(label, "deformer_rotate: Rot");
        m.apply(c).unwrap();
        assert!((base(&m).angle_degrees - 90.0).abs() < 1e-3);
        // Scale: the y handle now points left; pull it twice as far.
        let shape = Shape::of(&m, "Rot", 1.0).unwrap();
        let (_, h) = shape.handles()[2];
        t.press(&shape, &mapper(), mapper().to_screen(h), false);
        t.drag(at(4.5, 2.5));
        let (c, label) = t.release("Rot", &shape, &mapper()).unwrap();
        assert_eq!(label, "deformer_scale: Rot");
        m.apply(c).unwrap();
        assert!((base(&m).scale - 2.0).abs() < 1e-3, "{}", base(&m).scale);
    }

    #[test]
    fn a_warp_under_a_turned_rotation_follows_the_pointer_in_the_drawing_space() {
        let mut m = model();
        m.apply(Command::SetDeformerParent {
            name: "Warp".into(),
            parent: Some("Rot".into()),
        })
        .unwrap();
        m.apply(Command::SetRotationBase {
            name: "Rot".into(),
            base: RotationBase {
                origin: [1.0, 1.0],
                angle_degrees: 35.0,
                scale: 1.5,
                reflect_x: false,
                reflect_y: false,
            },
        })
        .unwrap();
        let shape = Shape::of(&m, "Warp", 0.5).unwrap();
        let world = shape.world_points();
        let mut t = tool("Warp");
        let start = mapper().to_screen(world[4]);
        t.press(&shape, &mapper(), start, false);
        t.drag([start[0] + 40.0, start[1] - 30.0]);
        let (c, _) = t.release("Warp", &shape, &mapper()).unwrap();
        m.apply(c).unwrap();
        let now = Shape::of(&m, "Warp", 0.5).unwrap().world_points();
        assert!((now[4][0] - (world[4][0] + 0.4)).abs() < 1e-3);
        assert!((now[4][1] - (world[4][1] + 0.3)).abs() < 1e-3);
    }

    #[test]
    fn a_click_names_the_rotation_origin_or_the_smallest_warp_under_it() {
        let mut m = model();
        let r = 0.5;
        assert_eq!(
            pick_deformer(&m, &mapper(), at(6.0, 2.0), r).as_deref(),
            Some("Rot")
        );
        assert_eq!(
            pick_deformer(&m, &mapper(), at(1.0, 1.0), r).as_deref(),
            Some("Warp")
        );
        assert_eq!(pick_deformer(&m, &mapper(), at(5.0, 5.0), r), None);
        // A smaller warp inside the first one wins over it.
        m.apply(Command::AddWarpDeformer {
            name: "Small".into(),
            part: "P".into(),
            parent: None,
            rows: 1,
            columns: 1,
            base_points: vec![[0.5, 0.5], [1.5, 0.5], [0.5, 1.5], [1.5, 1.5]],
        })
        .unwrap();
        assert_eq!(
            pick_deformer(&m, &mapper(), at(1.0, 1.0), r).as_deref(),
            Some("Small")
        );
        assert_eq!(
            pick_deformer(&m, &mapper(), at(3.0, 3.0), r).as_deref(),
            Some("Warp")
        );
    }

    #[test]
    fn changing_the_deformer_drops_the_selection_but_keeps_the_grid_setting() {
        let m = model();
        let shape = Shape::of(&m, "Warp", 0.5).unwrap();
        let mut t = tool("Warp");
        t.grid = (3, 5);
        t.click(&shape, &mapper(), at(2.0, 2.0), false);
        t.set_deformer(Some("Warp"));
        assert_eq!(t.points().len(), 1);
        t.set_deformer(Some("Rot"));
        assert!(t.points().is_empty());
        assert_eq!(t.grid, (3, 5));
        t.sanitize(0);
        assert_eq!(
            name_of(&m, DeformerRef::Warp(m.warps().find("Warp").unwrap())).as_deref(),
            Some("Warp")
        );
    }

    /// The model with a mesh hanging from the rotation, drawn around (7, 3).
    fn with_child() -> Model {
        let mut m = model();
        m.apply(Command::AddMesh {
            name: "Child".into(),
            part: "P".into(),
            positions: vec![[1.0, 0.0], [2.0, 0.0], [1.0, 1.0]],
            uvs: vec![[0.0, 0.0]; 3],
            indices: vec![0, 1, 2],
        })
        .unwrap();
        m.apply(Command::SetMeshParent {
            name: "Child".into(),
            parent: Some("Rot".into()),
        })
        .unwrap();
        m.apply(Command::SetRotationBase {
            name: "Rot".into(),
            base: RotationBase {
                origin: [6.0, 2.0],
                angle_degrees: 30.0,
                scale: 1.5,
                reflect_x: false,
                reflect_y: true,
            },
        })
        .unwrap();
        m
    }

    fn child_drawn(m: &Model) -> Vec<[f32; 2]> {
        let mesh = m.meshes().get(m.meshes().find("Child").unwrap()).unwrap();
        let space = Space::of(m, mesh.parent).unwrap();
        mesh.positions
            .iter()
            .map(|&p| space.point_to_world(p))
            .collect()
    }

    #[test]
    fn dragging_the_origin_moves_the_axis_and_keeps_the_children_where_they_are() {
        let mut m = with_child();
        let before = child_drawn(&m);
        let shape = Shape::of(&m, "Rot", 1.0).unwrap();
        let mut t = tool("Rot");
        t.press(&shape, &mapper(), at(6.0, 2.0), false);
        t.drag(at(6.8, 2.6));
        // The preview and the commit are the same batch, the child's own coordinates included.
        let live = t.axis_drag("Rot", &shape, &mapper(), &m).unwrap().unwrap();
        assert!(matches!(&live.0, Command::Batch { commands } if commands.len() == 2));
        let (command, label) = t.release_in("Rot", &shape, &mapper(), &m).unwrap().unwrap();
        assert_eq!(label, "deformer_move_axis: Rot");
        assert_eq!(command, live.0);
        m.apply(command).unwrap();
        let origin = m
            .rotations()
            .get(m.rotations().find("Rot").unwrap())
            .unwrap()
            .base
            .origin;
        assert!((origin[0] - 6.8).abs() < 1e-3 && (origin[1] - 2.6).abs() < 1e-3);
        for (a, b) in before.iter().zip(child_drawn(&m)) {
            assert!((a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3);
        }
        assert!(m.undo());
        assert_eq!(child_drawn(&m), before);
    }

    #[test]
    fn with_cmd_or_ctrl_held_the_whole_rotation_moves_as_before() {
        let mut m = with_child();
        let before = child_drawn(&m);
        let shape = Shape::of(&m, "Rot", 1.0).unwrap();
        let mut t = tool("Rot");
        t.whole = true;
        t.press(&shape, &mapper(), at(6.0, 2.0), false);
        t.drag(at(6.8, 2.6));
        assert!(t.axis_drag("Rot", &shape, &mapper(), &m).is_none());
        let (command, label) = t.release_in("Rot", &shape, &mapper(), &m).unwrap().unwrap();
        assert_eq!(label, "deformer_move_origin: Rot");
        assert!(matches!(command, Command::SetRotationBase { .. }));
        m.apply(command).unwrap();
        // The child went with it.
        let after = child_drawn(&m);
        assert!((after[0][0] - before[0][0] - 0.8).abs() < 1e-3);
        assert!((after[0][1] - before[0][1] - 0.6).abs() < 1e-3);
    }

    #[test]
    fn the_other_handles_and_the_grid_are_not_affected_and_a_keyed_child_refuses() {
        let m = with_child();
        let shape = Shape::of(&m, "Rot", 1.0).unwrap();
        let mut t = tool("Rot");
        // The angle handle sends a plain command; there is no axis drag.
        let (_, handle) = shape.handles()[1];
        t.press(&shape, &mapper(), mapper().to_screen(handle), false);
        t.drag(at(5.0, 4.0));
        assert!(t.axis_drag("Rot", &shape, &mapper(), &m).is_none());
        let (command, label) = t.release_in("Rot", &shape, &mapper(), &m).unwrap().unwrap();
        assert_eq!(label, "deformer_rotate: Rot");
        assert!(matches!(command, Command::SetRotationBase { .. }));
        // A click is not a drag.
        t.press(&shape, &mapper(), at(6.0, 2.0), false);
        assert!(t.release_in("Rot", &shape, &mapper(), &m).is_none());
    }
}
