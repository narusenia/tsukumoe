// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The space a deformer gives its children, at the base shape of the model
//! (no parameter, no keyforms): a point in a child space to the drawing space
//! and back. An editor uses it to move an element under another deformer, or
//! out from under it, without changing how it looks.
//!
//! A warp deformer's children live in `(u, v)`, the grid normalised to
//! `0..=1`; a rotation deformer's children live in coordinates measured from
//! its origin along its scaled axes. The forward maps are the ones of
//! `evaluation.md`: bilinear in the cell, the nearest cell extended outside
//! the grid; a rotation under a warp takes its axes from the warp at its
//! origin. The inverse of a cell is solved by Newton's method.

use std::fmt;

use crate::command::RotationBase;
use crate::elements::{ParameterId, Point};
use crate::keyform_edit::sample_at;
use crate::model::Model;
use crate::rig::{BlendTarget, DeformerRef};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpaceError {
    /// A cell of the grid, or the axes of a rotation, are flat: no inverse.
    Degenerate,
    /// The parent chain is too long (a cycle).
    TooDeep,
}

impl fmt::Display for SpaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Degenerate => "the deformer is flat here: its shape cannot be inverted",
            Self::TooDeep => "the deformer parents loop",
        })
    }
}

impl std::error::Error for SpaceError {}

type P = [f64; 2];

fn p64(p: Point) -> P {
    [f64::from(p[0]), f64::from(p[1])]
}

fn point(p: P) -> Point {
    [p[0] as f32, p[1] as f32]
}

/// Bilinear lookup in a grid of `(rows + 1) * (columns + 1)` points (row by
/// row), the way the evaluation does it.
pub fn warp_forward(grid: &[P], rows: usize, columns: usize, uv: P) -> P {
    if rows == 0 || columns == 0 || grid.len() < (rows + 1) * (columns + 1) {
        return [0.0, 0.0];
    }
    let fu = uv[0] * columns as f64;
    let fv = uv[1] * rows as f64;
    let i = (fu.floor().max(0.0) as usize).min(columns - 1);
    let j = (fv.floor().max(0.0) as usize).min(rows - 1);
    let (s, t) = (fu - i as f64, fv - j as f64);
    let at = |r: usize, c: usize| grid[r * (columns + 1) + c];
    let (a, b, c, d) = (at(j, i), at(j, i + 1), at(j + 1, i), at(j + 1, i + 1));
    let mix = |k: usize| {
        (1.0 - s) * (1.0 - t) * a[k] + s * (1.0 - t) * b[k] + (1.0 - s) * t * c[k] + s * t * d[k]
    };
    [mix(0), mix(1)]
}

/// Catmull-Rom spline through `p1` and `p2` at `t` (0 at `p1`, 1 at `p2`).
fn catmull_rom(p0: f64, p1: f64, p2: f64, p3: f64, t: f64) -> f64 {
    0.5 * (2.0 * p1
        + (p2 - p0) * t
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t * t
        + (3.0 * p1 - p0 - 3.0 * p2 + p3) * t * t * t)
}

/// Grid coordinate at `(r, c)`, extrapolating linearly past the edges just like `eval.rs`.
fn grid_coord(grid: &[P], rows: usize, columns: usize, r: isize, c: isize, k: usize) -> f64 {
    let at = |r: isize, c: isize| grid_coord(grid, rows, columns, r, c, k);
    if r < 0 {
        2.0 * at(0, c) - at(1, c)
    } else if r > rows as isize {
        2.0 * at(rows as isize, c) - at(rows as isize - 1, c)
    } else if c < 0 {
        2.0 * at(r, 0) - at(r, 1)
    } else if c > columns as isize {
        2.0 * at(r, columns as isize) - at(r, columns as isize - 1)
    } else {
        grid[r as usize * (columns + 1) + c as usize][k]
    }
}

/// Bicubic Catmull-Rom lookup in a warp grid, matching `eval.rs` when `warp.bezier == true`.
pub fn warp_forward_bezier(grid: &[P], rows: usize, columns: usize, uv: P) -> P {
    if rows == 0 || columns == 0 || grid.len() < (rows + 1) * (columns + 1) {
        return [0.0, 0.0];
    }
    let fu = uv[0] * columns as f64;
    let fv = uv[1] * rows as f64;
    let i = (fu.floor().max(0.0) as usize).min(columns - 1);
    let j = (fv.floor().max(0.0) as usize).min(rows - 1);
    let (tu, tv) = (fu - i as f64, fv - j as f64);
    let mix = |k: usize| {
        let row = |dr: isize| {
            let (r, c) = (j as isize + dr, i as isize);
            let g = |dc: isize| grid_coord(grid, rows, columns, r, c + dc, k);
            catmull_rom(g(-1), g(0), g(1), g(2), tu)
        };
        catmull_rom(row(-1), row(0), row(1), row(2), tv)
    };
    [mix(0), mix(1)]
}

/// Inverse of [`warp_forward_bezier`]: uses the bilinear inverse as a starting
/// guess and refines `(u, v)` with damped 2D Newton-Raphson.
pub fn warp_inverse_bezier(
    grid: &[P],
    rows: usize,
    columns: usize,
    world: P,
) -> Result<P, SpaceError> {
    if rows == 0 || columns == 0 || grid.len() < (rows + 1) * (columns + 1) {
        return Err(SpaceError::Degenerate);
    }
    let mut uv = warp_inverse(grid, rows, columns, world)?;
    const H: f64 = 1e-6;
    for _ in 0..32 {
        let cur = warp_forward_bezier(grid, rows, columns, uv);
        let f = [cur[0] - world[0], cur[1] - world[1]];
        if f[0].hypot(f[1]) < 1e-10 {
            return Ok(uv);
        }
        let pu = warp_forward_bezier(grid, rows, columns, [uv[0] + H, uv[1]]);
        let mu = warp_forward_bezier(grid, rows, columns, [uv[0] - H, uv[1]]);
        let pv = warp_forward_bezier(grid, rows, columns, [uv[0], uv[1] + H]);
        let mv = warp_forward_bezier(grid, rows, columns, [uv[0], uv[1] - H]);
        let du = [(pu[0] - mu[0]) / (2.0 * H), (pu[1] - mu[1]) / (2.0 * H)];
        let dv = [(pv[0] - mv[0]) / (2.0 * H), (pv[1] - mv[1]) / (2.0 * H)];
        let det = du[0] * dv[1] - du[1] * dv[0];
        let scale = du[0].hypot(du[1]) * dv[0].hypot(dv[1]);
        if scale == 0.0 || det.abs() <= 1e-12 * scale {
            return Err(SpaceError::Degenerate);
        }
        let step_u = (f[0] * dv[1] - f[1] * dv[0]) / det;
        let step_v = (du[0] * f[1] - du[1] * f[0]) / det;
        // Backtrack slightly if a full Newton step overshoots on sharp curvature.
        let err0 = f[0].hypot(f[1]);
        let mut alpha = 1.0;
        let mut next = [uv[0] - step_u, uv[1] - step_v];
        for _ in 0..4 {
            let cand = warp_forward_bezier(grid, rows, columns, next);
            if (cand[0] - world[0]).hypot(cand[1] - world[1]) <= err0 {
                break;
            }
            alpha *= 0.5;
            next = [uv[0] - alpha * step_u, uv[1] - alpha * step_v];
        }
        uv = next;
        if (alpha * step_u).abs() < 1e-11 && (alpha * step_v).abs() < 1e-11 {
            return Ok(uv);
        }
    }
    Ok(uv)
}

/// The `(s, t)` in the cell with corners `a b / c d` that bilinear-maps to
/// `target`, if Newton's method converges; `ratio` is how far from flat the
/// map is there (1 for a square, near 0 for a collapsed cell).
fn solve_cell(a: P, b: P, c: P, d: P, target: P) -> Option<(f64, f64, f64)> {
    let (mut s, mut t) = (0.5, 0.5);
    for _ in 0..50 {
        let f = [
            (1.0 - s) * (1.0 - t) * a[0]
                + s * (1.0 - t) * b[0]
                + (1.0 - s) * t * c[0]
                + s * t * d[0]
                - target[0],
            (1.0 - s) * (1.0 - t) * a[1]
                + s * (1.0 - t) * b[1]
                + (1.0 - s) * t * c[1]
                + s * t * d[1]
                - target[1],
        ];
        let ds = [
            (1.0 - t) * (b[0] - a[0]) + t * (d[0] - c[0]),
            (1.0 - t) * (b[1] - a[1]) + t * (d[1] - c[1]),
        ];
        let dt = [
            (1.0 - s) * (c[0] - a[0]) + s * (d[0] - b[0]),
            (1.0 - s) * (c[1] - a[1]) + s * (d[1] - b[1]),
        ];
        let det = ds[0] * dt[1] - ds[1] * dt[0];
        let scale = ds[0].hypot(ds[1]) * dt[0].hypot(dt[1]);
        if scale == 0.0 || det.abs() <= 1e-12 * scale {
            return None;
        }
        let ratio = det.abs() / scale;
        let step_s = (f[0] * dt[1] - f[1] * dt[0]) / det;
        let step_t = (ds[0] * f[1] - ds[1] * f[0]) / det;
        s -= step_s;
        t -= step_t;
        if step_s.abs() < 1e-12 && step_t.abs() < 1e-12 {
            return Some((s, t, ratio));
        }
    }
    None
}

/// `(u, v)` such that [`warp_forward`] gives `world`: the cell holding the
/// point, or, outside the grid, the nearest edge cell extended. `Degenerate`
/// when that cell is collapsed.
pub fn warp_inverse(grid: &[P], rows: usize, columns: usize, world: P) -> Result<P, SpaceError> {
    if rows == 0 || columns == 0 || grid.len() < (rows + 1) * (columns + 1) {
        return Err(SpaceError::Degenerate);
    }
    let at = |r: usize, c: usize| grid[r * (columns + 1) + c];
    let mut best: Option<(f64, usize, usize, f64, f64)> = None;
    for j in 0..rows {
        for i in 0..columns {
            let (a, b, c, d) = (at(j, i), at(j, i + 1), at(j + 1, i), at(j + 1, i + 1));
            let Some((s, t, ratio)) = solve_cell(a, b, c, d, world) else {
                continue;
            };
            // Beyond a side is allowed only on the edge of the grid.
            let over = |v: f64, first: bool, last: bool| {
                if v < 0.0 {
                    if first { 0.0 } else { -v }
                } else if v > 1.0 {
                    if last { 0.0 } else { v - 1.0 }
                } else {
                    0.0
                }
            };
            let miss = over(s, i == 0, i + 1 == columns).max(over(t, j == 0, j + 1 == rows));
            // Inside the cell wins; otherwise the least outside.
            let outside = s.min(t) < -1e-9 || s.max(t) > 1.0 + 1e-9;
            let score = if outside { 1.0 + miss } else { 0.0 };
            if miss > 1e-9 || ratio < 1e-6 {
                continue;
            }
            if best.is_none_or(|(b, ..)| score < b) {
                best = Some((score, i, j, s, t));
            }
        }
    }
    best.map(|(_, i, j, s, t)| {
        [
            (i as f64 + s) / columns as f64,
            (j as f64 + t) / rows as f64,
        ]
    })
    .ok_or(SpaceError::Degenerate)
}

/// A child space seen from the drawing space.
#[derive(Clone, Debug, PartialEq)]
pub enum Space {
    /// No deformer: the drawing space itself.
    Drawing,
    Warp {
        /// The control points in the drawing space.
        grid: Vec<[f64; 2]>,
        rows: usize,
        columns: usize,
        /// Whether this warp uses bicubic Catmull-Rom interpolation (`warp.bezier`).
        bezier: bool,
    },
    Rotation {
        origin: [f64; 2],
        /// Images of the local axes in the drawing space.
        ex: [f64; 2],
        ey: [f64; 2],
    },
}

fn apply_param(model: &Model, id: ParameterId, value: f32) -> f32 {
    let Some(p) = model.parameters().get(id) else {
        return value;
    };
    if p.repeat {
        let span = f64::from(p.max) - f64::from(p.min);
        if span > 0.0 {
            return (f64::from(p.min) + (f64::from(value) - f64::from(p.min)).rem_euclid(span))
                as f32;
        }
    }
    value.clamp(p.min, p.max)
}

fn blend_weight(keys: &[f32], weights: &[f32], value: f32) -> f32 {
    if keys.is_empty() || weights.len() != keys.len() {
        return 0.0;
    }
    if keys.len() == 1 || value <= keys[0] {
        return weights[0];
    }
    let last = keys.len() - 1;
    if value >= keys[last] {
        return weights[last];
    }
    let hi = keys.partition_point(|&k| k <= value);
    let lo = hi - 1;
    let t = (value - keys[lo]) / (keys[hi] - keys[lo]);
    weights[lo] + (weights[hi] - weights[lo]) * t
}

impl Space {
    /// The space the children of `parent` live in, with every parameter at its
    /// default (a deformer with keyforms gives the shape they interpolate there).
    pub fn of(model: &Model, parent: Option<DeformerRef>) -> Result<Self, SpaceError> {
        let defaults = |id: ParameterId| model.parameters().get(id).map_or(0.0, |p| p.default);
        Self::build(model, parent, 0, &defaults)
    }

    /// The space of `parent` when each parameter has the value `at` says: what
    /// the picture shows, so a point can be placed or picked where it is drawn.
    pub fn of_at(
        model: &Model,
        parent: Option<DeformerRef>,
        at: &dyn Fn(ParameterId) -> f32,
    ) -> Result<Self, SpaceError> {
        Self::build(model, parent, 0, at)
    }

    fn build(
        model: &Model,
        parent: Option<DeformerRef>,
        depth: usize,
        at: &dyn Fn(ParameterId) -> f32,
    ) -> Result<Self, SpaceError> {
        if depth > 64 {
            return Err(SpaceError::TooDeep);
        }
        let norm_at = |id: ParameterId| apply_param(model, id, at(id));
        match parent {
            None => Ok(Self::Drawing),
            Some(DeformerRef::Warp(id)) => {
                let Some(warp) = model.warps().get(id) else {
                    return Ok(Self::Drawing);
                };
                let up = Self::build(model, warp.parent, depth + 1, at)?;
                let mut local = warp
                    .keyforms
                    .as_ref()
                    .and_then(|g| {
                        let binding = model.bindings().get(g.binding)?;
                        Some(sample_at(binding, &g.keyforms, &norm_at).points)
                    })
                    .unwrap_or_else(|| warp.base_points.clone());
                for (_, _, bs) in model.blend_shapes().iter() {
                    if bs.target == BlendTarget::Warp(id) && bs.deltas.len() == local.len() {
                        let w = blend_weight(&bs.keys, &bs.weights, norm_at(bs.parameter));
                        if w != 0.0 {
                            for (p, d) in local.iter_mut().zip(&bs.deltas) {
                                p[0] += d[0] * w;
                                p[1] += d[1] * w;
                            }
                        }
                    }
                }
                Ok(Self::Warp {
                    grid: local.iter().map(|&p| up.to_world(p64(p))).collect(),
                    rows: warp.rows as usize,
                    columns: warp.columns as usize,
                    bezier: warp.bezier,
                })
            }
            Some(DeformerRef::Rotation(id)) => {
                let Some(rot) = model.rotations().get(id) else {
                    return Ok(Self::Drawing);
                };
                let up = Self::build(model, rot.parent, depth + 1, at)?;
                let sampled = rot.keyforms.as_ref().and_then(|g| {
                    let binding = model.bindings().get(g.binding)?;
                    Some(sample_at(binding, &g.keyforms, &norm_at))
                });
                Ok(Self::rotation(
                    &up,
                    &RotationBase::of(sampled.as_ref().unwrap_or(&rot.base)),
                ))
            }
        }
    }

    /// The space a rotation deformer with base shape `base` gives its
    /// children, under the parent space `up`.
    pub fn rotation(up: &Self, base: &RotationBase) -> Self {
        let (sin, cos) = f64::from(base.angle_degrees).to_radians().sin_cos();
        let (sx, sy) = (
            if base.reflect_x { -1.0 } else { 1.0 },
            if base.reflect_y { -1.0 } else { 1.0 },
        );
        let s = f64::from(base.scale);
        let (lex, ley) = ([s * cos * sx, s * sin * sx], [-s * sin * sy, s * cos * sy]);
        Self::axes(up, p64(base.origin), lex, ley)
    }

    /// The rotation space with origin `o` and local axes `ex`, `ey` in `up`:
    /// axes follow the parent from a small step, as the evaluation does.
    fn axes(up: &Self, o: P, ex: P, ey: P) -> Self {
        const STEP: f64 = 0.01;
        let ow = up.to_world(o);
        let image = |axis: P| {
            let p = up.to_world([o[0] + STEP * axis[0], o[1] + STEP * axis[1]]);
            [(p[0] - ow[0]) / STEP, (p[1] - ow[1]) / STEP]
        };
        Self::Rotation {
            origin: ow,
            ex: image(ex),
            ey: image(ey),
        }
    }

    pub fn to_world(&self, p: P) -> P {
        match self {
            Self::Drawing => p,
            Self::Warp {
                grid,
                rows,
                columns,
                bezier: true,
            } => warp_forward_bezier(grid, *rows, *columns, p),
            Self::Warp {
                grid,
                rows,
                columns,
                bezier: false,
            } => warp_forward(grid, *rows, *columns, p),
            Self::Rotation { origin, ex, ey } => [
                origin[0] + p[0] * ex[0] + p[1] * ey[0],
                origin[1] + p[0] * ex[1] + p[1] * ey[1],
            ],
        }
    }

    pub fn from_world(&self, w: P) -> Result<P, SpaceError> {
        match self {
            Self::Drawing => Ok(w),
            Self::Warp {
                grid,
                rows,
                columns,
                bezier: true,
            } => warp_inverse_bezier(grid, *rows, *columns, w),
            Self::Warp {
                grid,
                rows,
                columns,
                bezier: false,
            } => warp_inverse(grid, *rows, *columns, w),
            Self::Rotation { origin, ex, ey } => {
                let det = ex[0] * ey[1] - ex[1] * ey[0];
                let scale = ex[0].hypot(ex[1]) * ey[0].hypot(ey[1]);
                if scale == 0.0 || det.abs() <= 1e-12 * scale {
                    return Err(SpaceError::Degenerate);
                }
                let d = [w[0] - origin[0], w[1] - origin[1]];
                Ok([
                    (d[0] * ey[1] - d[1] * ey[0]) / det,
                    (ex[0] * d[1] - ex[1] * d[0]) / det,
                ])
            }
        }
    }

    /// A [`Point`] in this space to the drawing space.
    pub fn point_to_world(&self, p: Point) -> Point {
        point(self.to_world(p64(p)))
    }

    pub fn point_from_world(&self, w: Point) -> Result<Point, SpaceError> {
        self.from_world(p64(w)).map(point)
    }
}

/// `points` given in the child space of `from`, expressed in the child space
/// of `to`, so that they stay where they are in the drawing space.
pub fn convert(
    model: &Model,
    from: Option<DeformerRef>,
    to: Option<DeformerRef>,
    points: &[Point],
) -> Result<Vec<Point>, SpaceError> {
    let (from, to) = (Space::of(model, from)?, Space::of(model, to)?);
    points
        .iter()
        .map(|&p| to.from_world(from.to_world(p64(p))).map(point))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{Command, RotationBase};
    use crate::compiled::CompiledModel;
    use crate::eval::Frame;

    fn model() -> Model {
        let mut m = Model::new();
        let commands = [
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
                // A skewed 2 x 2 grid.
                base_points: vec![
                    [0.0, 0.0],
                    [1.2, -0.1],
                    [2.0, 0.1],
                    [-0.1, 1.0],
                    [1.0, 1.1],
                    [2.2, 0.9],
                    [0.1, 2.0],
                    [0.9, 2.2],
                    [2.0, 2.0],
                ],
            },
            Command::AddRotationDeformer {
                name: "Rot".into(),
                part: "P".into(),
                parent: Some("Warp".into()),
                base: RotationBase {
                    origin: [0.5, 0.5],
                    angle_degrees: 30.0,
                    scale: 0.5,
                    reflect_x: false,
                    reflect_y: true,
                },
            },
            Command::AddMesh {
                name: "Skin".into(),
                part: "P".into(),
                positions: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [-1.0, 0.5], [3.0, 2.0]],
                uvs: vec![[0.0, 0.0]; 5],
                indices: vec![0, 1, 2, 0, 2, 3, 3, 2, 4],
            },
            Command::SetMeshParent {
                name: "Skin".into(),
                parent: Some("Rot".into()),
            },
        ];
        for c in commands {
            m.apply(c).unwrap();
        }
        m
    }

    #[test]
    fn the_space_matches_the_evaluation_of_a_warp_and_rotation_chain() {
        let m = model();
        let mesh = m.meshes().get(m.meshes().find("Skin").unwrap()).unwrap();
        let space = Space::of(&m, mesh.parent).unwrap();
        let compiled: CompiledModel = m.compile().unwrap();
        let mut frame = Frame::new(&compiled);
        frame.evaluate(&compiled);
        let drawn = frame.positions();
        for (i, p) in mesh.positions.iter().enumerate() {
            let w = space.point_to_world(*p);
            assert!(
                (w[0] - drawn[2 * i]).abs() < 1e-4 && (w[1] - drawn[2 * i + 1]).abs() < 1e-4,
                "{i}: {w:?}"
            );
        }
    }

    #[test]
    fn points_round_trip_through_every_space_including_outside_the_grid() {
        let m = model();
        for parent in [
            None,
            Some(DeformerRef::Warp(m.warps().find("Warp").unwrap())),
            Some(DeformerRef::Rotation(m.rotations().find("Rot").unwrap())),
        ] {
            let space = Space::of(&m, parent).unwrap();
            for p in [
                [0.3, 0.7],
                [0.0, 0.0],
                [1.0, 1.0],
                [-0.4, 1.3],
                [1.5, -0.2],
                [3.0, 2.0],
            ] {
                let w = space.point_to_world(p);
                let back = space.point_from_world(w).unwrap();
                assert!(
                    (back[0] - p[0]).abs() < 1e-4 && (back[1] - p[1]).abs() < 1e-4,
                    "{parent:?} {p:?} {back:?}"
                );
            }
        }
    }

    #[test]
    fn converting_between_parents_keeps_the_drawn_position() {
        let m = model();
        let warp = Some(DeformerRef::Warp(m.warps().find("Warp").unwrap()));
        let rot = Some(DeformerRef::Rotation(m.rotations().find("Rot").unwrap()));
        let points = vec![[0.2, 0.4], [0.9, 0.1], [-0.3, 0.6]];
        for to in [None, warp] {
            let there = convert(&m, rot, to, &points).unwrap();
            let before = Space::of(&m, rot).unwrap();
            let after = Space::of(&m, to).unwrap();
            for (p, q) in points.iter().zip(&there) {
                let (a, b) = (before.point_to_world(*p), after.point_to_world(*q));
                assert!((a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() < 1e-4);
            }
            let back = convert(&m, to, rot, &there).unwrap();
            for (p, q) in points.iter().zip(&back) {
                assert!((p[0] - q[0]).abs() < 1e-4 && (p[1] - q[1]).abs() < 1e-4);
            }
        }
    }

    #[test]
    fn a_collapsed_cell_or_flat_axes_are_refused() {
        // All four corners of the only cell are one point.
        let grid = vec![[1.0, 1.0]; 4];
        assert_eq!(
            warp_inverse(&grid, 1, 1, [1.0, 1.0]),
            Err(SpaceError::Degenerate)
        );
        let flat = Space::Rotation {
            origin: [0.0, 0.0],
            ex: [1.0, 0.0],
            ey: [2.0, 0.0],
        };
        assert_eq!(flat.from_world([1.0, 1.0]), Err(SpaceError::Degenerate));
        // A cell squeezed to a line.
        let line = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 0.0], [1.0, 0.0]];
        assert_eq!(
            warp_inverse(&line, 1, 1, [0.5, 0.0]),
            Err(SpaceError::Degenerate)
        );
        // Zero-sized grids return Degenerate instead of panicking.
        assert_eq!(warp_forward(&[], 0, 1, [0.5, 0.5]), [0.0, 0.0]);
        assert_eq!(
            warp_inverse(&[], 0, 1, [0.5, 0.5]),
            Err(SpaceError::Degenerate)
        );
    }

    #[test]
    fn bezier_warp_space_matches_eval_and_inverts_cleanly() {
        let mut m = Model::new();
        m.apply(Command::AddPart {
            name: "P".into(),
            parent: None,
        })
        .unwrap();
        // A 2x2 curved warp grid where Catmull-Rom differs from bilinear.
        let pts = vec![
            [0.0, 0.0],
            [1.0, 0.4],
            [2.0, 0.0],
            [0.0, 1.0],
            [1.1, 1.5],
            [2.2, 1.0],
            [0.0, 2.0],
            [1.0, 2.3],
            [2.0, 2.0],
        ];
        m.apply(Command::AddWarpDeformer {
            name: "W".into(),
            part: "P".into(),
            parent: None,
            rows: 2,
            columns: 2,
            base_points: pts,
        })
        .unwrap();
        m.apply(Command::SetWarpBezier {
            name: "W".into(),
            bezier: true,
        })
        .unwrap();
        let mesh_pts = vec![[0.25, 0.25], [0.75, 0.3], [0.5, 0.8]];
        m.apply(Command::AddMesh {
            name: "M".into(),
            part: "P".into(),
            positions: mesh_pts.clone(),
            uvs: mesh_pts.clone(),
            indices: vec![0, 1, 2],
        })
        .unwrap();
        m.apply(Command::SetMeshParent {
            name: "M".into(),
            parent: Some("W".into()),
        })
        .unwrap();
        let compiled = m.compile().unwrap();
        let mut frame = crate::eval::Frame::new(&compiled);
        frame.evaluate(&compiled);
        let drawn: Vec<[f32; 2]> = frame
            .draw_list(&compiled)
            .drawable(0)
            .positions
            .as_chunks::<2>()
            .0
            .to_vec();
        let warp = Some(DeformerRef::Warp(m.warps().find("W").unwrap()));
        let space = Space::of(&m, warp).unwrap();
        for (local, expected) in mesh_pts.iter().zip(&drawn) {
            let world = space.point_to_world(*local);
            assert!(
                (world[0] - expected[0]).abs() < 1e-4 && (world[1] - expected[1]).abs() < 1e-4,
                "bezier forward mismatch: {world:?} vs {expected:?}"
            );
            let back = space.point_from_world(world).unwrap();
            assert!(
                (back[0] - local[0]).abs() < 1e-4 && (back[1] - local[1]).abs() < 1e-4,
                "bezier inverse mismatch: {back:?} vs {local:?}"
            );
        }
    }
}
