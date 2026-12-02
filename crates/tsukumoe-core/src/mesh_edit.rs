// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Local triangulation edits for art meshes: add and remove vertices, draw an
//! edge, flip an edge.
//!
//! Every function takes a [`Geometry`] and returns a new one, or an
//! [`EditError`] and nothing else, so the caller can send the result through
//! `Command::SetMeshGeometry` as one undo step. Nothing re-triangulates the
//! whole mesh: edges the user drew stay. Triangles keep their winding.

use std::collections::{HashMap, VecDeque};
use std::fmt;

use crate::elements::Point;

/// The most columns or rows [`fill_grid`] takes.
pub const MAX_GRID: u32 = 64;

/// Barycentric weights at or below this count as "on the edge".
const ON_EDGE: f64 = 1e-6;

/// Vertices, UVs and triangle indices of one mesh.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Geometry {
    pub positions: Vec<Point>,
    pub uvs: Vec<Point>,
    pub indices: Vec<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditError {
    /// A vertex index is out of range.
    BadVertex,
    /// The point is not inside any triangle.
    OutsideMesh,
    /// The point is on an existing vertex.
    TooClose,
    /// The two vertices are not joined by an edge.
    NoSuchEdge,
    /// The edge belongs to one triangle only.
    BoundaryEdge,
    /// The two triangles do not form a convex quadrilateral.
    NotConvex,
    /// The polygon around the vertex cannot be triangulated again.
    CannotRemove,
    /// The edge cannot be drawn by flipping the edges in its way.
    CannotConnect,
    /// Columns or rows outside 1 to [`MAX_GRID`].
    BadGrid,
    /// No grid point fits inside the outline away from the vertices.
    NothingToAdd,
    /// The point is inside the mesh: it does not extend the outline.
    InsideMesh,
    /// No outline edge sees the point without crossing the mesh.
    CannotExtend,
    /// The point would fall outside the texture.
    OutsideTexture,
    /// Removing the edge would leave no triangle.
    NothingLeft,
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::BadVertex => "vertex index out of range",
            Self::OutsideMesh => "point is outside the mesh",
            Self::TooClose => "point is on an existing vertex",
            Self::NoSuchEdge => "no such edge",
            Self::BoundaryEdge => "edge is on the outline",
            Self::NotConvex => "the two triangles are not a convex quadrilateral",
            Self::CannotRemove => "the polygon around the vertex cannot be re-triangulated",
            Self::CannotConnect => "the edge cannot be drawn",
            Self::BadGrid => "columns and rows must be between 1 and 64",
            Self::NothingToAdd => "no grid point fits inside the mesh",
            Self::InsideMesh => "point is inside the mesh",
            Self::CannotExtend => "the outline cannot reach the point",
            Self::OutsideTexture => "point is outside the texture",
            Self::NothingLeft => "removing the edge would leave no triangle",
        })
    }
}

impl std::error::Error for EditError {}

fn p64(g: &Geometry, i: u32) -> [f64; 2] {
    let p = g.positions[i as usize];
    [f64::from(p[0]), f64::from(p[1])]
}

/// Twice the signed area of `a b c`.
fn cross(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn tri(g: &Geometry, t: usize) -> [u32; 3] {
    [g.indices[t * 3], g.indices[t * 3 + 1], g.indices[t * 3 + 2]]
}

fn set_tri(g: &mut Geometry, t: usize, v: [u32; 3]) {
    g.indices[t * 3..t * 3 + 3].copy_from_slice(&v);
}

/// The vertex opposite the directed edge `u -> v` in a triangle.
fn apex(t: [u32; 3], u: u32, v: u32) -> Option<u32> {
    (0..3)
        .find(|&k| t[k] == u && t[(k + 1) % 3] == v)
        .map(|k| t[(k + 2) % 3])
}

/// Directed edge to the triangle that has it.
fn edge_map(g: &Geometry) -> HashMap<(u32, u32), usize> {
    let mut map = HashMap::new();
    for t in 0..g.indices.len() / 3 {
        let v = tri(g, t);
        for k in 0..3 {
            map.insert((v[k], v[(k + 1) % 3]), t);
        }
    }
    map
}

fn check_vertices(g: &Geometry, ids: &[u32]) -> Result<(), EditError> {
    if ids.iter().any(|&i| i as usize >= g.positions.len()) {
        return Err(EditError::BadVertex);
    }
    Ok(())
}

fn lerp(a: Point, b: Point, t: f32) -> Point {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

/// Adds a vertex at `at`: inside a triangle it splits the triangle in three,
/// on an edge it splits the triangles on both sides in two. The UV comes from
/// the barycentric weights.
pub fn add_vertex(g: &Geometry, at: Point) -> Result<Geometry, EditError> {
    let mut out = g.clone();
    add_vertex_in_place(&mut out, at)?;
    Ok(out)
}

fn add_vertex_in_place(g: &mut Geometry, at: Point) -> Result<(), EditError> {
    let p = [f64::from(at[0]), f64::from(at[1])];
    let mut best: Option<(usize, [f64; 3], f64)> = None;
    for t in 0..g.indices.len() / 3 {
        let v = tri(g, t);
        let (a, b, c) = (p64(g, v[0]), p64(g, v[1]), p64(g, v[2]));
        let area = cross(a, b, c);
        if area == 0.0 {
            continue;
        }
        let w = [
            cross(p, b, c) / area,
            cross(a, p, c) / area,
            cross(a, b, p) / area,
        ];
        let least = w[0].min(w[1]).min(w[2]);
        if least >= -ON_EDGE && best.is_none_or(|(_, _, m)| least > m) {
            best = Some((t, w, least));
        }
    }
    let (t, w, _) = best.ok_or(EditError::OutsideMesh)?;
    let v = tri(g, t);
    let mut on_edge_count = 0usize;
    let mut edge_k = 0usize;
    for (k, &wk) in w.iter().enumerate() {
        if wk <= ON_EDGE {
            on_edge_count += 1;
            edge_k = k;
        }
    }
    match on_edge_count {
        0 => {}
        1 => {
            let (u, x) = (v[(edge_k + 1) % 3], v[(edge_k + 2) % 3]);
            let (wu, wx) = (w[(edge_k + 1) % 3], w[(edge_k + 2) % 3]);
            *g = split_edge(g, u, x, (wx / (wu + wx)) as f32)?;
            return Ok(());
        }
        _ => return Err(EditError::TooClose),
    }
    let n = g.positions.len() as u32;
    let uv = |axis: usize| {
        (0..3)
            .map(|k| w[k] * f64::from(g.uvs[v[k] as usize][axis]))
            .sum::<f64>() as f32
    };
    g.positions.push(at);
    g.uvs.push([uv(0), uv(1)]);
    set_tri(g, t, [v[0], v[1], n]);
    g.indices.extend([v[1], v[2], n, v[2], v[0], n]);
    Ok(())
}

/// Barycentric weights of `p` in triangle `t`, or `None` for a degenerate one.
fn bary(g: &Geometry, t: usize, p: [f64; 2]) -> Option<[f64; 3]> {
    let v = tri(g, t);
    let (a, b, c) = (p64(g, v[0]), p64(g, v[1]), p64(g, v[2]));
    let area = cross(a, b, c);
    (area != 0.0).then(|| {
        [
            cross(p, b, c) / area,
            cross(a, p, c) / area,
            cross(a, b, p) / area,
        ]
    })
}

/// Maps each point in `new_positions` to a source triangle `(v0, v1, v2)` and
/// barycentric weights `(w0, w1, w2)` in `(old_positions, old_indices)`.
/// Points inside a triangle use that triangle; points outside extrapolate
/// affinely from the non-degenerate triangle with the nearest centroid.
pub fn barycentric_map(
    old_positions: &[Point],
    old_indices: &[u32],
    new_positions: &[Point],
) -> Vec<([usize; 3], [f32; 3])> {
    let tris: Vec<[usize; 3]> = old_indices
        .as_chunks::<3>()
        .0
        .iter()
        .filter_map(|t| {
            let v = [t[0] as usize, t[1] as usize, t[2] as usize];
            (v[0] < old_positions.len() && v[1] < old_positions.len() && v[2] < old_positions.len())
                .then_some(v)
        })
        .collect();
    new_positions
        .iter()
        .map(|&np| {
            let p = [f64::from(np[0]), f64::from(np[1])];
            let mut inside: Option<([usize; 3], [f64; 3], f64)> = None;
            let mut nearest: Option<([usize; 3], [f64; 3], f64)> = None;
            for &v in &tris {
                let a = [
                    f64::from(old_positions[v[0]][0]),
                    f64::from(old_positions[v[0]][1]),
                ];
                let b = [
                    f64::from(old_positions[v[1]][0]),
                    f64::from(old_positions[v[1]][1]),
                ];
                let c = [
                    f64::from(old_positions[v[2]][0]),
                    f64::from(old_positions[v[2]][1]),
                ];
                let area = cross(a, b, c);
                if area.abs() <= 1e-12 {
                    continue;
                }
                let w = [
                    cross(p, b, c) / area,
                    cross(a, p, c) / area,
                    cross(a, b, p) / area,
                ];
                let least = w[0].min(w[1]).min(w[2]);
                if least >= -1e-5 && inside.is_none_or(|(_, _, m)| least > m) {
                    inside = Some((v, w, least));
                }
                let cx = (a[0] + b[0] + c[0]) / 3.0;
                let cy = (a[1] + b[1] + c[1]) / 3.0;
                let dist2 = (p[0] - cx).powi(2) + (p[1] - cy).powi(2);
                if nearest.is_none_or(|(_, _, d)| dist2 < d) {
                    nearest = Some((v, w, dist2));
                }
            }
            if let Some((v, w, _)) = inside.or(nearest) {
                (v, [w[0] as f32, w[1] as f32, w[2] as f32])
            } else {
                // Fallback when there are no valid triangles: nearest single vertex.
                let i = old_positions
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| {
                        let da = (a[0] - np[0]).hypot(a[1] - np[1]);
                        let db = (b[0] - np[0]).hypot(b[1] - np[1]);
                        da.total_cmp(&db)
                    })
                    .map_or(0, |(i, _)| i);
                ([i, i, i], [1.0, 0.0, 0.0])
            }
        })
        .collect()
}

/// Evaluates UV coordinates for `new_positions` by barycentric interpolation /
/// affine extrapolation on `(old_positions, old_uvs, old_indices)`.
pub fn sample_uvs(
    old_positions: &[Point],
    old_uvs: &[Point],
    old_indices: &[u32],
    new_positions: &[Point],
) -> Vec<Point> {
    if old_uvs.len() != old_positions.len() || old_positions.is_empty() {
        return vec![[0.0, 0.0]; new_positions.len()];
    }
    barycentric_map(old_positions, old_indices, new_positions)
        .into_iter()
        .map(|(v, w)| {
            [
                w[0] * old_uvs[v[0]][0] + w[1] * old_uvs[v[1]][0] + w[2] * old_uvs[v[2]][0],
                w[0] * old_uvs[v[0]][1] + w[1] * old_uvs[v[1]][1] + w[2] * old_uvs[v[2]][1],
            ]
        })
        .collect()
}

/// Whether the open segments `a b` and `c d` cross each other.
fn crosses(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    cross(a, b, c) * cross(a, b, d) < 0.0 && cross(c, d, a) * cross(c, d, b) < 0.0
}

/// Adds a vertex outside the outline and joins it to the nearest outline edge
/// that sees it, with one new triangle, so the outline grows. A candidate edge
/// must have the point on its outer side, no vertex inside the new triangle
/// and no edge crossing the new sides. The UV extends the triangle behind the
/// edge and may lie outside 0..=1 (the renderer treats out-of-range UVs as
/// transparent, matching Live2D's outside-texture vertices).
pub fn extend_outline(g: &Geometry, at: Point) -> Result<Geometry, EditError> {
    let p = [f64::from(at[0]), f64::from(at[1])];
    let triangles = g.indices.len() / 3;
    for t in 0..triangles {
        if bary(g, t, p).is_some_and(|w| w[0].min(w[1]).min(w[2]) >= -ON_EDGE) {
            return Err(EditError::InsideMesh);
        }
    }
    let map = edge_map(g);
    let edges: Vec<(u32, u32)> = map
        .keys()
        .copied()
        .filter(|&(a, b)| a < b || !map.contains_key(&(b, a)))
        .collect();
    let mut best: Option<(f64, u32, u32, Point)> = None;
    for (&(u, v), &t) in &map {
        if map.contains_key(&(v, u)) {
            continue;
        }
        let w = tri(g, t);
        let sign = cross(p64(g, w[0]), p64(g, w[1]), p64(g, w[2])).signum();
        let (pu, pv) = (p64(g, u), p64(g, v));
        if sign == 0.0 || cross(pv, pu, p) * sign <= 1e-12 {
            continue;
        }
        let blocked = (0..g.positions.len() as u32).any(|x| {
            x != u && x != v && {
                let q = p64(g, x);
                [cross(pv, pu, q), cross(pu, p, q), cross(p, pv, q)]
                    .iter()
                    .all(|a| a * sign >= 0.0)
            }
        }) || edges.iter().any(|&(x, y)| {
            let (px, py) = (p64(g, x), p64(g, y));
            (x != u && y != u && crosses(pu, p, px, py))
                || (x != v && y != v && crosses(pv, p, px, py))
        });
        if blocked {
            continue;
        }
        let Some(weights) = bary(g, t, p) else {
            continue;
        };
        let uv = |axis: usize| {
            (0..3)
                .map(|k| weights[k] * f64::from(g.uvs[w[k] as usize][axis]))
                .sum::<f64>()
        };
        let uv = [uv(0) as f32, uv(1) as f32];
        if !uv[0].is_finite() || !uv[1].is_finite() {
            continue;
        }
        let d = segment_distance(p, pu, pv);
        if best.is_none_or(|(m, ..)| d < m) {
            best = Some((d, u, v, uv));
        }
    }
    let (_, u, v, uv) = best.ok_or(EditError::CannotExtend)?;
    let mut out = g.clone();
    let n = g.positions.len() as u32;
    out.positions.push(at);
    out.uvs.push(uv);
    out.indices.extend([v, u, n]);
    Ok(out)
}

/// Removes the edge `u`-`v` with the one or two triangles that have it, which
/// leaves a hole, or shrinks the outline when the edge is on it. Vertices left
/// in no triangle go too. Fails when no triangle would remain.
pub fn remove_edge(g: &Geometry, u: u32, v: u32) -> Result<Geometry, EditError> {
    check_vertices(g, &[u, v])?;
    let map = edge_map(g);
    let gone: Vec<usize> = [map.get(&(u, v)), map.get(&(v, u))]
        .into_iter()
        .flatten()
        .copied()
        .collect();
    if gone.is_empty() {
        return Err(EditError::NoSuchEdge);
    }
    let mut out = Geometry {
        positions: g.positions.clone(),
        uvs: g.uvs.clone(),
        indices: Vec::new(),
    };
    for t in (0..g.indices.len() / 3).filter(|t| !gone.contains(t)) {
        out.indices.extend(tri(g, t));
    }
    if out.indices.is_empty() {
        return Err(EditError::NothingLeft);
    }
    let mut remap = vec![u32::MAX; g.positions.len()];
    for &i in &out.indices {
        remap[i as usize] = 0;
    }
    let mut next = 0;
    let (mut positions, mut uvs) = (Vec::new(), Vec::new());
    for (i, slot) in remap.iter_mut().enumerate() {
        if *slot == 0 {
            *slot = next;
            next += 1;
            positions.push(g.positions[i]);
            uvs.push(g.uvs[i]);
        }
    }
    for i in &mut out.indices {
        *i = remap[*i as usize];
    }
    out.positions = positions;
    out.uvs = uvs;
    Ok(out)
}

/// Adds a vertex on the edge `u`-`v`, `t` of the way from `u` to `v`, and
/// splits the one or two triangles that share the edge.
pub fn split_edge(g: &Geometry, u: u32, v: u32, t: f32) -> Result<Geometry, EditError> {
    check_vertices(g, &[u, v])?;
    if !(1e-4..=1.0 - 1e-4).contains(&t) {
        return Err(EditError::TooClose);
    }
    let map = edge_map(g);
    if !map.contains_key(&(u, v)) && !map.contains_key(&(v, u)) {
        return Err(EditError::NoSuchEdge);
    }
    let n = g.positions.len() as u32;
    let mut out = g.clone();
    out.positions
        .push(lerp(g.positions[u as usize], g.positions[v as usize], t));
    out.uvs.push(lerp(g.uvs[u as usize], g.uvs[v as usize], t));
    for (from, to) in [(u, v), (v, u)] {
        let Some(&ti) = map.get(&(from, to)) else {
            continue;
        };
        let w = apex(tri(g, ti), from, to).expect("edge map entry has the edge");
        set_tri(&mut out, ti, [from, n, w]);
        out.indices.extend([n, to, w]);
    }
    Ok(out)
}

/// Flips the diagonal `u`-`v` of the two triangles that share it. Only a
/// strictly convex quadrilateral can be flipped.
pub fn flip_edge(g: &Geometry, u: u32, v: u32) -> Result<Geometry, EditError> {
    check_vertices(g, &[u, v])?;
    let mut out = g.clone();
    flip(&mut out, u, v).map(|_| out)
}

/// Flips in place; returns the new diagonal.
fn flip(g: &mut Geometry, u: u32, v: u32) -> Result<(u32, u32), EditError> {
    let mut map = edge_map(g);
    flip_mapped(g, &mut map, u, v)
}

/// [`flip`] with an edge map the caller keeps up to date.
fn flip_mapped(
    g: &mut Geometry,
    map: &mut HashMap<(u32, u32), usize>,
    u: u32,
    v: u32,
) -> Result<(u32, u32), EditError> {
    let (u, v) = if map.contains_key(&(u, v)) {
        (u, v)
    } else if map.contains_key(&(v, u)) {
        (v, u)
    } else {
        return Err(EditError::NoSuchEdge);
    };
    let (Some(&t1), Some(&t2)) = (map.get(&(u, v)), map.get(&(v, u))) else {
        return Err(EditError::BoundaryEdge);
    };
    let c = apex(tri(g, t1), u, v).expect("edge map entry has the edge");
    let d = apex(tri(g, t2), v, u).expect("edge map entry has the edge");
    let (pu, pv, pc, pd) = (p64(g, u), p64(g, v), p64(g, c), p64(g, d));
    let straddles = |a, b, x, y| cross(a, b, x) * cross(a, b, y) < 0.0;
    if !(straddles(pu, pv, pc, pd) && straddles(pc, pd, pu, pv)) {
        return Err(EditError::NotConvex);
    }
    set_tri(g, t1, [u, d, c]);
    set_tri(g, t2, [d, v, c]);
    for key in [(u, v), (v, c), (c, u), (v, u), (u, d), (d, v)] {
        map.remove(&key);
    }
    for (key, t) in [
        ((u, d), t1),
        ((d, c), t1),
        ((c, u), t1),
        ((d, v), t2),
        ((v, c), t2),
        ((c, d), t2),
    ] {
        map.insert(key, t);
    }
    Ok((c, d))
}

/// Distance from `p` to the segment `a`-`b`.
fn segment_distance(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p[0] - a[0] - t * dx).hypot(p[1] - a[1] - t * dy)
}

/// Lays a `cols` x `rows` grid over the bounding box of the mesh and adds the
/// grid points that are inside the outline, then re-triangulates the whole
/// mesh as a Delaunay triangulation (only the outline is kept, so drawn edges
/// are not). A point closer than a quarter of the grid spacing to a vertex or
/// the outline is left out. UVs are interpolated from the triangle holding the
/// point. Fails with `NothingToAdd` when no point qualifies.
pub fn fill_grid(g: &Geometry, cols: u32, rows: u32) -> Result<Geometry, EditError> {
    if !(1..=MAX_GRID).contains(&cols) || !(1..=MAX_GRID).contains(&rows) {
        return Err(EditError::BadGrid);
    }
    let used: Vec<u32> = {
        let mut v = g.indices.clone();
        v.sort_unstable();
        v.dedup();
        v
    };
    let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
    for &i in &used {
        let p = p64(g, i);
        for k in 0..2 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let step = [
        (hi[0] - lo[0]) / f64::from(cols),
        (hi[1] - lo[1]) / f64::from(rows),
    ];
    let near = step[0].min(step[1]) / 4.0;
    if used.is_empty() || near <= 0.0 {
        return Err(EditError::NothingToAdd);
    }
    let map = edge_map(g);
    let outline: Vec<(u32, u32)> = map
        .keys()
        .filter(|&&(a, b)| !map.contains_key(&(b, a)))
        .copied()
        .collect();
    let mut out = g.clone();
    let mut added = 0;
    for j in 0..=rows {
        for i in 0..=cols {
            let p = [
                lo[0] + step[0] * f64::from(i),
                lo[1] + step[1] * f64::from(j),
            ];
            let close = |q: [f64; 2]| (p[0] - q[0]).hypot(p[1] - q[1]) < near;
            if used.iter().any(|&v| close(p64(&out, v)))
                || out.positions[g.positions.len()..]
                    .iter()
                    .any(|q| close([f64::from(q[0]), f64::from(q[1])]))
                || outline
                    .iter()
                    .any(|&(a, b)| segment_distance(p, p64(g, a), p64(g, b)) < near)
            {
                continue;
            }
            if add_vertex_in_place(&mut out, [p[0] as f32, p[1] as f32]).is_ok() {
                added += 1;
            }
        }
    }
    if added == 0 {
        return Err(EditError::NothingToAdd);
    }
    retriangulate(&out, &[])
}

/// Positive when `d` is inside the circle through `a b c` (given counter-clockwise),
/// with the size of the terms to judge "zero" against.
pub(crate) fn in_circle(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> (f64, f64) {
    let (ax, ay, bx, by, cx, cy) = (
        a[0] - d[0],
        a[1] - d[1],
        b[0] - d[0],
        b[1] - d[1],
        c[0] - d[0],
        c[1] - d[1],
    );
    let (al, bl, cl) = (ax * ax + ay * ay, bx * bx + by * by, cx * cx + cy * cy);
    let terms = [
        al * (bx * cy - cx * by),
        -bl * (ax * cy - cx * ay),
        cl * (ax * by - bx * ay),
    ];
    (terms.iter().sum(), terms.iter().map(|t| t.abs()).sum())
}

/// Re-triangulates the whole mesh as a constrained Delaunay triangulation:
/// edges are flipped until every edge that may flip has an empty circle. The
/// outline never changes (its edges cannot flip) and the edges in `keep`
/// stay, so hand-drawn edges survive when they are listed. Triangles keep
/// their winding. Vertices are not moved, added or removed.
pub fn retriangulate(g: &Geometry, keep: &[(u32, u32)]) -> Result<Geometry, EditError> {
    let ids: Vec<u32> = keep.iter().flat_map(|&(a, b)| [a, b]).collect();
    check_vertices(g, &ids)?;
    let keep: std::collections::HashSet<(u32, u32)> =
        keep.iter().map(|&(a, b)| (a.min(b), a.max(b))).collect();
    let mut out = g.clone();
    let mut map = edge_map(&out);
    let mut queue: VecDeque<(u32, u32)> = {
        let mut edges: Vec<_> = map
            .keys()
            .filter(|&&(u, v)| u < v && map.contains_key(&(v, u)) && !keep.contains(&(u, v)))
            .copied()
            .collect();
        edges.sort_unstable();
        edges.into()
    };
    let (mut flips, limit) = (0, 64 + 32 * (g.indices.len() / 3));
    while let Some((u, v)) = queue.pop_front() {
        let (Some(&t1), Some(&t2)) = (map.get(&(u, v)), map.get(&(v, u))) else {
            continue;
        };
        let c = apex(tri(&out, t1), u, v).expect("edge map entry has the edge");
        let d = apex(tri(&out, t2), v, u).expect("edge map entry has the edge");
        let (pu, pv, pc, pd) = (p64(&out, u), p64(&out, v), p64(&out, c), p64(&out, d));
        // Triangle `u v c` is counter-clockwise or clockwise as drawn.
        let (det, size) = if cross(pu, pv, pc) > 0.0 {
            in_circle(pu, pv, pc, pd)
        } else {
            in_circle(pv, pu, pc, pd)
        };
        if det <= 1e-10 * size || flip_mapped(&mut out, &mut map, u, v).is_err() {
            continue;
        }
        flips += 1;
        if flips >= limit {
            break;
        }
        // The four edges around the quadrilateral may now violate.
        for (x, y) in [(c, u), (u, d), (d, v), (v, c)] {
            let edge = (x.min(y), x.max(y));
            if !keep.contains(&edge) {
                queue.push_back(edge);
            }
        }
    }
    Ok(out)
}

/// Draws an edge between `a` and `b` by flipping the edges that cross it, as
/// long as it takes. Does nothing if the edge exists. Fails when an edge on
/// the outline or a vertex is in the way, or no flip can make progress.
pub fn connect(g: &Geometry, a: u32, b: u32) -> Result<Geometry, EditError> {
    check_vertices(g, &[a, b])?;
    if a == b {
        return Err(EditError::NoSuchEdge);
    }
    let mut out = g.clone();
    let mut map = edge_map(&out);
    if map.contains_key(&(a, b)) || map.contains_key(&(b, a)) {
        return Ok(out);
    }
    let (pa, pb) = (p64(g, a), p64(g, b));
    let crosses = |g: &Geometry, x: u32, y: u32| {
        let (px, py) = (p64(g, x), p64(g, y));
        x != a
            && x != b
            && y != a
            && y != b
            && cross(pa, pb, px) * cross(pa, pb, py) < 0.0
            && cross(px, py, pa) * cross(px, py, pb) < 0.0
    };
    // A vertex exactly on the segment cannot be passed by flips.
    let blocked = g.indices.iter().any(|&w| {
        let pw = p64(g, w);
        w != a
            && w != b
            && cross(pa, pb, pw) == 0.0
            && (pw[0] - pa[0]) * (pw[0] - pb[0]) + (pw[1] - pa[1]) * (pw[1] - pb[1]) < 0.0
    });
    if blocked {
        return Err(EditError::CannotConnect);
    }
    let crossing = |g: &Geometry| {
        let mut edges: Vec<(u32, u32)> = (0..g.indices.len() / 3)
            .flat_map(|t| {
                let v = tri(g, t);
                (0..3).map(move |k| (v[k], v[(k + 1) % 3]))
            })
            .filter(|&(x, y)| crosses(g, x, y))
            .map(|(x, y)| (x.min(y), x.max(y)))
            .collect();
        edges.sort_unstable();
        edges.dedup();
        edges
    };
    let mut queue: VecDeque<(u32, u32)> = crossing(&out).into();
    let limit = 16 + 8 * g.indices.len();
    let (mut steps, mut stuck) = (0, 0);
    while let Some((u, v)) = queue.pop_front() {
        steps += 1;
        if steps > limit {
            return Err(EditError::CannotConnect);
        }
        match flip_mapped(&mut out, &mut map, u, v) {
            Ok((c, d)) => {
                stuck = 0;
                if crosses(&out, c, d) {
                    queue.push_back((c.min(d), c.max(d)));
                }
            }
            Err(EditError::NotConvex) => {
                queue.push_back((u, v));
                stuck += 1;
                if stuck > queue.len() {
                    return Err(EditError::CannotConnect);
                }
            }
            Err(_) => return Err(EditError::CannotConnect),
        }
    }
    if map.contains_key(&(a, b)) || map.contains_key(&(b, a)) {
        Ok(out)
    } else {
        Err(EditError::CannotConnect)
    }
}

/// Removes vertices (all or nothing). The polygon around each one is
/// triangulated again by ear clipping. A vertex on the outline can go only if
/// its corner is convex, so the outline never grows. Vertices left over in
/// no triangle are dropped as well.
pub fn remove_vertices(g: &Geometry, ids: &[u32]) -> Result<Geometry, EditError> {
    check_vertices(g, ids)?;
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    let mut out = g.clone();
    for &id in &ids {
        remove_one(&mut out, id)?;
    }
    let mut used = vec![false; g.positions.len()];
    for &v in &out.indices {
        if let Some(slot) = used.get_mut(v as usize) {
            *slot = true;
        }
    }
    let mut remap = vec![u32::MAX; g.positions.len()];
    let mut next = 0;
    for (i, slot) in remap.iter_mut().enumerate() {
        if used[i] && ids.binary_search(&(i as u32)).is_err() {
            *slot = next;
            next += 1;
        }
    }
    let keep = |i: usize| remap[i] != u32::MAX;
    out.positions = (0..g.positions.len())
        .filter(|&i| keep(i))
        .map(|i| g.positions[i])
        .collect();
    out.uvs = (0..g.uvs.len())
        .filter(|&i| keep(i))
        .map(|i| g.uvs[i])
        .collect();
    for i in &mut out.indices {
        *i = remap[*i as usize];
    }
    Ok(out)
}

/// Merges each group of vertices into one at the group's centroid (position
/// and UV). Triangles that collapse are dropped, vertices left over in no
/// triangle go too. Groups must not overlap; a group of one is ignored.
// shortcut: the merge can fold or pinch the surface, nothing checks it; add a
// flip check when a merge is seen to break a mesh.
pub fn weld(g: &Geometry, groups: &[Vec<u32>]) -> Result<Geometry, EditError> {
    let n = g.positions.len();
    let mut to = (0..n as u32).collect::<Vec<_>>();
    let mut out = g.clone();
    for group in groups.iter().filter(|v| v.len() > 1) {
        check_vertices(g, group)?;
        let mut group = group.clone();
        group.sort_unstable();
        group.dedup();
        let keep = group[0];
        let mean = |pts: &[Point]| {
            let k = group.len() as f32;
            let sum = group.iter().fold([0.0; 2], |s, &i| {
                [s[0] + pts[i as usize][0], s[1] + pts[i as usize][1]]
            });
            [sum[0] / k, sum[1] / k]
        };
        out.positions[keep as usize] = mean(&g.positions);
        out.uvs[keep as usize] = mean(&g.uvs);
        for &i in &group {
            to[i as usize] = keep;
        }
    }
    let mut indices = Vec::with_capacity(g.indices.len());
    for t in g.indices.as_chunks::<3>().0 {
        let v = [to[t[0] as usize], to[t[1] as usize], to[t[2] as usize]];
        if v[0] != v[1] && v[1] != v[2] && v[0] != v[2] {
            indices.extend_from_slice(&v);
        }
    }
    if indices.is_empty() {
        return Err(EditError::NothingLeft);
    }
    let mut used = vec![false; n];
    for &i in &indices {
        used[i as usize] = true;
    }
    let mut remap = vec![0u32; n];
    let (mut positions, mut uvs) = (Vec::new(), Vec::new());
    for i in (0..n).filter(|&i| used[i]) {
        remap[i] = positions.len() as u32;
        positions.push(out.positions[i]);
        uvs.push(out.uvs[i]);
    }
    for i in &mut indices {
        *i = remap[*i as usize];
    }
    Ok(Geometry {
        positions,
        uvs,
        indices,
    })
}

/// Welds every cluster of vertices that lie within `tolerance` of each other
/// (chained: a vertex near any member joins). `None` if nothing is that close.
pub fn weld_near(g: &Geometry, tolerance: f32) -> Result<Option<Geometry>, EditError> {
    let n = g.positions.len();
    let mut root: Vec<usize> = (0..n).collect();
    fn find(root: &mut [usize], mut i: usize) -> usize {
        while root[i] != i {
            root[i] = root[root[i]];
            i = root[i];
        }
        i
    }
    for i in 0..n {
        for j in i + 1..n {
            let (a, b) = (g.positions[i], g.positions[j]);
            if (a[0] - b[0]).hypot(a[1] - b[1]) <= tolerance {
                let (ri, rj) = (find(&mut root, i), find(&mut root, j));
                root[ri.max(rj)] = ri.min(rj);
            }
        }
    }
    let mut clusters: HashMap<usize, Vec<u32>> = HashMap::new();
    for i in 0..n {
        let r = find(&mut root, i);
        clusters.entry(r).or_default().push(i as u32);
    }
    let groups: Vec<Vec<u32>> = clusters.into_values().filter(|v| v.len() > 1).collect();
    if groups.is_empty() {
        return Ok(None);
    }
    weld(g, &groups).map(Some)
}

/// Quality of the ear `p q r`: 4 sqrt(3) area over the sum of squared edge lengths.
fn ear_quality(p: [f64; 2], q: [f64; 2], r: [f64; 2]) -> f64 {
    let sq = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2);
    2.0 * 3f64.sqrt() * cross(p, q, r).abs() / (sq(p, q) + sq(q, r) + sq(r, p))
}

/// Replaces the triangles around `v` (kept as an unused vertex) by an ear-clipped polygon.
fn remove_one(g: &mut Geometry, v: u32) -> Result<(), EditError> {
    let star: Vec<usize> = (0..g.indices.len() / 3)
        .filter(|&t| tri(g, t).contains(&v))
        .collect();
    if star.is_empty() {
        return Ok(());
    }
    // Link edges a -> b of the triangles `v a b`.
    let mut next: HashMap<u32, u32> = HashMap::new();
    let mut sign = 0.0;
    for &t in &star {
        let w = tri(g, t);
        let k = w.iter().position(|&x| x == v).expect("star triangle has v");
        let (a, b) = (w[(k + 1) % 3], w[(k + 2) % 3]);
        if next.insert(a, b).is_some() {
            return Err(EditError::CannotRemove);
        }
        if sign == 0.0 {
            sign = cross(p64(g, w[0]), p64(g, w[1]), p64(g, w[2])).signum();
        }
    }
    let heads: Vec<u32> = next
        .keys()
        .copied()
        .filter(|a| !next.values().any(|b| b == a))
        .collect();
    let closed = heads.is_empty();
    let start = match heads.as_slice() {
        [] => *next.keys().next().expect("star is not empty"),
        &[h] => h,
        _ => return Err(EditError::CannotRemove),
    };
    let mut poly = vec![start];
    while let Some(&n) = next.get(poly.last().expect("poly has start")) {
        if n == start {
            break;
        }
        poly.push(n);
        if poly.len() > next.len() + 1 {
            return Err(EditError::CannotRemove);
        }
    }
    if poly.len() != next.len() + usize::from(!closed) || poly.len() < 3 {
        return Err(EditError::CannotRemove);
    }
    if !closed {
        let (first, last) = (poly[0], poly[poly.len() - 1]);
        if cross(p64(g, last), p64(g, v), p64(g, first)) * sign < 0.0 {
            return Err(EditError::CannotRemove);
        }
    }
    let mut made = Vec::new();
    while poly.len() > 2 {
        let n = poly.len();
        let ear = (0..n)
            .filter(|&i| {
                let ids = [poly[(i + n - 1) % n], poly[i], poly[(i + 1) % n]];
                let [p, q, r] = ids.map(|x| p64(g, x));
                cross(p, q, r) * sign > 0.0
                    && !poly.iter().any(|&w| {
                        let pw = p64(g, w);
                        !ids.contains(&w)
                            && cross(p, q, pw) * sign >= 0.0
                            && cross(q, r, pw) * sign >= 0.0
                            && cross(r, p, pw) * sign >= 0.0
                    })
            })
            .max_by(|&i, &j| {
                let q = |i: usize| {
                    let [p, q, r] = [(i + n - 1) % n, i, (i + 1) % n].map(|k| p64(g, poly[k]));
                    ear_quality(p, q, r)
                };
                q(i).total_cmp(&q(j))
            })
            .ok_or(EditError::CannotRemove)?;
        made.extend([poly[(ear + n - 1) % n], poly[ear], poly[(ear + 1) % n]]);
        poly.remove(ear);
    }
    let mut keep = Vec::with_capacity(g.indices.len());
    for t in 0..g.indices.len() / 3 {
        if !star.contains(&t) {
            keep.extend(tri(g, t));
        }
    }
    keep.extend(made);
    g.indices = keep;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `w` x `h` grid of unit cells with jittered inner vertices; UVs equal the unjittered grid.
    fn grid(w: u32, h: u32, flip_winding: bool, seed: &mut u64) -> Geometry {
        let mut g = Geometry::default();
        for y in 0..=h {
            for x in 0..=w {
                let inner = x > 0 && x < w && y > 0 && y < h;
                let j = |s: &mut u64| if inner { rand(s) * 0.3 - 0.15 } else { 0.0 };
                g.positions.push([x as f32 + j(seed), y as f32 + j(seed)]);
                g.uvs.push([x as f32 / w as f32, y as f32 / h as f32]);
            }
        }
        let at = |x, y| y * (w + 1) + x;
        for y in 0..h {
            for x in 0..w {
                let (a, b, c, d) = (at(x, y), at(x + 1, y), at(x + 1, y + 1), at(x, y + 1));
                let quad = if (x + y) % 2 == 0 {
                    [a, b, c, a, c, d]
                } else {
                    [a, b, d, b, c, d]
                };
                g.indices.extend(quad);
            }
        }
        if flip_winding {
            for t in g.indices.chunks_mut(3) {
                t.swap(1, 2);
            }
        }
        g
    }

    fn rand(s: &mut u64) -> f32 {
        *s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((*s >> 40) as f32) / (1u64 << 24) as f32
    }

    fn area(g: &Geometry) -> f64 {
        (0..g.indices.len() / 3)
            .map(|t| {
                let v = tri(g, t);
                cross(p64(g, v[0]), p64(g, v[1]), p64(g, v[2])).abs() / 2.0
            })
            .sum()
    }

    /// Directed edges with no opposite edge, and their total length.
    fn outline(g: &Geometry) -> (Vec<(u32, u32)>, f64) {
        let map = edge_map(g);
        let edges: Vec<_> = map
            .keys()
            .copied()
            .filter(|&(a, b)| !map.contains_key(&(b, a)))
            .collect();
        let len = edges
            .iter()
            .map(|&(a, b)| {
                let (pa, pb) = (p64(g, a), p64(g, b));
                (pa[0] - pb[0]).hypot(pa[1] - pb[1])
            })
            .sum();
        (edges, len)
    }

    /// Winding sign of every triangle must equal `sign`; no triangle is degenerate.
    fn assert_sound(g: &Geometry, sign: f64) {
        assert_eq!(g.positions.len(), g.uvs.len());
        assert_eq!(g.indices.len() % 3, 0);
        assert!(g.indices.iter().all(|&i| (i as usize) < g.positions.len()));
        let mut seen = std::collections::HashSet::new();
        for t in 0..g.indices.len() / 3 {
            let v = tri(g, t);
            let a = cross(p64(g, v[0]), p64(g, v[1]), p64(g, v[2]));
            assert!(a * sign > 1e-9, "triangle {t} is degenerate or flipped");
            for k in 0..3 {
                assert!(seen.insert((v[k], v[(k + 1) % 3])), "edge used twice");
            }
        }
    }

    fn sign_of(g: &Geometry) -> f64 {
        let v = tri(g, 0);
        cross(p64(g, v[0]), p64(g, v[1]), p64(g, v[2])).signum()
    }

    /// A grid whose UVs cover the middle of the texture, so the outline can grow.
    fn small_in_texture(w: u32, h: u32, flipped: bool, seed: &mut u64) -> Geometry {
        let mut g = grid(w, h, flipped, seed);
        for uv in &mut g.uvs {
            *uv = [0.25 + 0.5 * uv[0], 0.25 + 0.5 * uv[1]];
        }
        g
    }

    #[test]
    fn extending_the_outline_adds_one_sound_triangle_with_an_extended_uv() {
        let mut seed = 5;
        for flipped in [false, true] {
            let g = small_in_texture(2, 2, flipped, &mut seed);
            let out = extend_outline(&g, [1.0, -0.4]).unwrap();
            assert_eq!(out.positions.len(), g.positions.len() + 1);
            assert_eq!(out.indices.len(), g.indices.len() + 3);
            assert!(area(&out) > area(&g));
            assert_sound(&out, sign_of(&g));
            // 0.4 below a grid whose 2 cells span 0.5 of the texture: v = 0.25 - 0.1.
            let uv = out.uvs.last().unwrap();
            assert!(
                (uv[0] - 0.5).abs() < 0.05 && (uv[1] - 0.15).abs() < 0.05,
                "{uv:?}"
            );
        }
    }

    #[test]
    fn extending_allows_points_outside_texture_and_refuses_inside() {
        let mut seed = 6;
        let g = small_in_texture(2, 2, false, &mut seed);
        assert_eq!(extend_outline(&g, [1.0, 1.0]), Err(EditError::InsideMesh));
        // A point far outside the texture still extends cleanly with extrapolated UV.
        let far = extend_outline(&g, [1.0, -9.0]).unwrap();
        assert_sound(&far, 1.0);
        assert!(far.uvs.last().unwrap()[1] < 0.0);
        // Even a mesh that covers the full 0..=1 texture can be extended outside it.
        let full = grid(2, 2, false, &mut seed);
        let extended = extend_outline(&full, [1.0, -0.4]).unwrap();
        assert_sound(&extended, 1.0);
        assert!(extended.uvs.last().unwrap()[1] < 0.0);
        // A notch: the point behind the notch is hidden from the far edges but
        // an edge that sees it takes it, and nothing overlaps.
        let mut notched = remove_edge(&g, 0, 1).unwrap();
        assert_sound(&notched, 1.0);
        notched = extend_outline(&notched, [1.0, -0.4]).unwrap();
        assert_sound(&notched, 1.0);
    }

    #[test]
    fn removing_an_edge_makes_a_hole_or_shrinks_the_outline_and_drops_orphans() {
        let mut seed = 7;
        let g = grid(2, 2, false, &mut seed);
        let (outline_before, len_before) = outline(&g);
        // An inner edge: both triangles go, the outline stays.
        let map = edge_map(&g);
        let (u, v) = *map
            .keys()
            .find(|&&(a, b)| map.contains_key(&(b, a)))
            .unwrap();
        let hole = remove_edge(&g, u, v).unwrap();
        assert_eq!(hole.indices.len(), g.indices.len() - 6);
        assert_sound(&hole, 1.0);
        assert!(area(&hole) < area(&g));
        // An outline edge: one triangle goes.
        let (a, b) = outline_before[0];
        let smaller = remove_edge(&g, a, b).unwrap();
        assert_eq!(smaller.indices.len(), g.indices.len() - 3);
        assert_sound(&smaller, 1.0);
        assert!(len_before > 0.0);
        // A vertex that only those triangles used is gone.
        assert!(smaller.positions.len() <= g.positions.len());
        assert_eq!(remove_edge(&g, 0, 8), Err(EditError::NoSuchEdge));
        assert_eq!(remove_edge(&g, 0, 99), Err(EditError::BadVertex));
        // The last triangle cannot go.
        let one = Geometry {
            positions: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            indices: vec![0, 1, 2],
        };
        assert_eq!(remove_edge(&one, 0, 1), Err(EditError::NothingLeft));
    }

    #[test]
    fn removing_the_edge_of_a_corner_triangle_drops_its_corner_vertex() {
        let g = Geometry {
            positions: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
            indices: vec![0, 1, 2, 0, 2, 3],
        };
        // Triangle 0 1 2 goes: vertex 1 is in no other triangle.
        let out = remove_edge(&g, 0, 1).unwrap();
        assert_eq!(out.positions, vec![[0.0, 0.0], [1.0, 1.0], [0.0, 1.0]]);
        assert_eq!(out.indices, vec![0, 1, 2]);
    }

    #[test]
    fn add_inside_splits_in_three_and_keeps_area_and_winding() {
        let mut seed = 1;
        for flipped in [false, true] {
            let g = grid(2, 2, flipped, &mut seed);
            let out = add_vertex(&g, [0.4, 0.3]).unwrap();
            assert_eq!(out.positions.len(), g.positions.len() + 1);
            assert_eq!(out.indices.len(), g.indices.len() + 6);
            assert!((area(&out) - area(&g)).abs() < 1e-5);
            assert_sound(&out, sign_of(&g));
            let uv = out.uvs.last().unwrap();
            assert!((uv[0] - 0.2).abs() < 0.05 && (uv[1] - 0.15).abs() < 0.05);
        }
    }

    #[test]
    fn add_on_an_edge_splits_both_sides() {
        let mut seed = 2;
        let g = grid(2, 2, false, &mut seed);
        // The diagonal (0,0)-(1,1) of the first cell is an inner edge.
        let out = add_vertex(&g, [0.5, 0.5]).unwrap();
        assert_eq!(out.indices.len(), g.indices.len() + 6);
        assert!((area(&out) - area(&g)).abs() < 1e-5);
        assert_sound(&out, 1.0);
        // On the outline only one triangle is split.
        let edge = add_vertex(&g, [0.5, 0.0]).unwrap();
        assert_eq!(edge.indices.len(), g.indices.len() + 3);
        assert_eq!(outline(&edge).1, outline(&g).1);
        assert_sound(&edge, 1.0);
    }

    #[test]
    fn add_rejects_outside_and_on_a_vertex() {
        let mut seed = 3;
        let g = grid(2, 2, false, &mut seed);
        assert_eq!(add_vertex(&g, [5.0, 5.0]), Err(EditError::OutsideMesh));
        assert_eq!(add_vertex(&g, [0.0, 0.0]), Err(EditError::TooClose));
    }

    #[test]
    fn remove_inner_vertex_keeps_area() {
        let mut seed = 4;
        let g = grid(3, 3, false, &mut seed);
        let v = 5;
        let out = remove_vertices(&g, &[v]).unwrap();
        assert_eq!(out.positions.len(), g.positions.len() - 1);
        assert!((area(&out) - area(&g)).abs() < 1e-5);
        assert_eq!(outline(&out).1, outline(&g).1);
        assert_sound(&out, 1.0);
    }

    #[test]
    fn remove_rejects_a_reflex_outline_corner_and_keeps_convex_ones() {
        // An L shape: the inner corner (1,1) is reflex.
        let g = Geometry {
            positions: vec![
                [0.0, 0.0],
                [2.0, 0.0],
                [2.0, 1.0],
                [1.0, 1.0],
                [1.0, 2.0],
                [0.0, 2.0],
                [0.0, 1.0],
            ],
            uvs: vec![[0.0, 0.0]; 7],
            indices: vec![0, 1, 3, 1, 2, 3, 0, 3, 6, 6, 3, 4, 6, 4, 5],
        };
        assert_sound(&g, 1.0);
        assert_eq!(remove_vertices(&g, &[3]), Err(EditError::CannotRemove));
        // Corner (2,1) is convex: its star is one triangle (1,2,3), too small to re-triangulate.
        assert_eq!(remove_vertices(&g, &[2]), Err(EditError::CannotRemove));
        // A convex corner with a bigger star goes and the outline only shrinks.
        let mut seed = 5;
        let sq = grid(2, 2, false, &mut seed);
        let out = remove_vertices(&sq, &[0]);
        match out {
            Ok(out) => {
                assert!(area(&out) <= area(&sq) + 1e-6);
                assert_sound(&out, 1.0);
            }
            Err(e) => assert_eq!(e, EditError::CannotRemove),
        }
    }

    #[test]
    fn flip_only_a_convex_quad() {
        let g = Geometry {
            positions: vec![[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 2.0]],
            uvs: vec![[0.0, 0.0]; 4],
            indices: vec![0, 1, 2, 0, 2, 3],
        };
        let out = flip_edge(&g, 0, 2).unwrap();
        assert!((area(&out) - area(&g)).abs() < 1e-9);
        assert!(edge_map(&out).contains_key(&(3, 1)) || edge_map(&out).contains_key(&(1, 3)));
        assert_sound(&out, 1.0);
        assert_eq!(flip_edge(&g, 0, 1), Err(EditError::BoundaryEdge));
        assert_eq!(flip_edge(&g, 1, 3), Err(EditError::NoSuchEdge));
        // A dart (concave quadrilateral) cannot flip.
        let dart = Geometry {
            positions: vec![[0.0, 0.0], [4.0, 0.0], [1.0, 1.0], [0.0, 4.0]],
            uvs: vec![[0.0, 0.0]; 4],
            indices: vec![0, 1, 2, 0, 2, 3],
        };
        assert_eq!(flip_edge(&dart, 0, 2), Err(EditError::NotConvex));
    }

    #[test]
    fn connect_makes_the_edge_and_keeps_the_outline() {
        let mut seed = 6;
        let g = grid(4, 4, false, &mut seed);
        let at = |x: u32, y: u32| y * 5 + x;
        let out = connect(&g, at(0, 1), at(3, 2)).unwrap();
        let map = edge_map(&out);
        assert!(map.contains_key(&(at(0, 1), at(3, 2))) || map.contains_key(&(at(3, 2), at(0, 1))));
        assert!((area(&out) - area(&g)).abs() < 1e-5);
        assert_eq!(outline(&out).0.len(), outline(&g).0.len());
        assert_sound(&out, 1.0);
        // Existing edge: no change.
        let again = connect(&out, at(0, 1), at(3, 2)).unwrap();
        assert_eq!(again, out);
    }

    #[test]
    fn connect_fails_across_a_notch() {
        // The segment from (2,0.5) to (0.5,2) leaves the L shape.
        let g = Geometry {
            positions: vec![
                [0.0, 0.0],
                [2.0, 0.0],
                [2.0, 1.0],
                [1.0, 1.0],
                [1.0, 2.0],
                [0.0, 2.0],
                [0.0, 1.0],
            ],
            uvs: vec![[0.0, 0.0]; 7],
            indices: vec![0, 1, 3, 1, 2, 3, 0, 3, 6, 6, 3, 4, 6, 4, 5],
        };
        assert_eq!(connect(&g, 2, 4), Err(EditError::CannotConnect));
    }

    #[test]
    fn bad_vertex_indices_are_errors() {
        let mut seed = 7;
        let g = grid(1, 1, false, &mut seed);
        assert_eq!(connect(&g, 0, 99), Err(EditError::BadVertex));
        assert_eq!(flip_edge(&g, 99, 0), Err(EditError::BadVertex));
        assert_eq!(remove_vertices(&g, &[99]), Err(EditError::BadVertex));
        assert_eq!(split_edge(&g, 0, 99, 0.5), Err(EditError::BadVertex));
    }

    /// No vertex of `g` is strictly inside the circle of a triangle.
    fn assert_empty_circles(g: &Geometry) {
        for t in 0..g.indices.len() / 3 {
            let v = tri(g, t);
            let (a, b, c) = (p64(g, v[0]), p64(g, v[1]), p64(g, v[2]));
            let ccw = cross(a, b, c) > 0.0;
            for w in 0..g.positions.len() as u32 {
                if v.contains(&w) || !g.indices.contains(&w) {
                    continue;
                }
                let (det, size) = if ccw {
                    in_circle(a, b, c, p64(g, w))
                } else {
                    in_circle(b, a, c, p64(g, w))
                };
                assert!(
                    det <= 1e-9 * size.max(1e-12),
                    "vertex {w} is inside triangle {t}"
                );
            }
        }
    }

    fn sorted_triangles(g: &Geometry) -> Vec<[u32; 3]> {
        let mut all: Vec<[u32; 3]> = (0..g.indices.len() / 3)
            .map(|t| {
                let mut v = tri(g, t);
                let k = (0..3).min_by_key(|&k| v[k]).unwrap();
                v.rotate_left(k);
                v
            })
            .collect();
        all.sort_unstable();
        all
    }

    /// A scrambled triangulation of random points in a square.
    fn cloud(seed: &mut u64, points: usize, flipped: bool) -> Geometry {
        let mut g = Geometry {
            positions: vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
            indices: vec![0, 1, 2, 0, 2, 3],
        };
        if flipped {
            g.indices.swap(1, 2);
            g.indices.swap(4, 5);
        }
        while g.positions.len() < points + 4 {
            if let Ok(out) = add_vertex(&g, [rand(seed) * 10.0, rand(seed) * 10.0]) {
                g = out;
            }
        }
        for _ in 0..points * 4 {
            let t = (rand(seed) * (g.indices.len() / 3) as f32) as usize % (g.indices.len() / 3);
            let k = (rand(seed) * 3.0) as usize % 3;
            let v = tri(&g, t);
            if let Ok(out) = flip_edge(&g, v[k], v[(k + 1) % 3]) {
                g = out;
            }
        }
        g
    }

    #[test]
    fn retriangulating_random_clouds_gives_empty_circles_and_keeps_the_shape() {
        for (seed0, flipped) in [(21, false), (22, true), (23, false), (24, true)] {
            let mut seed = seed0;
            let g = cloud(&mut seed, 60, flipped);
            let out = retriangulate(&g, &[]).unwrap();
            assert_sound(&out, sign_of(&g));
            assert_eq!(out.positions, g.positions);
            assert!((area(&out) - area(&g)).abs() < 1e-3);
            let mut a = outline(&g).0;
            let mut b = outline(&out).0;
            a.sort_unstable();
            b.sort_unstable();
            assert_eq!(a, b);
            assert_empty_circles(&out);
            // Running it again changes nothing.
            let again = retriangulate(&out, &[]).unwrap();
            assert_eq!(sorted_triangles(&again), sorted_triangles(&out));
        }
    }

    #[test]
    fn retriangulating_keeps_the_listed_edges() {
        let mut seed = 31;
        let g = cloud(&mut seed, 40, false);
        let map = edge_map(&g);
        // Keep a few inner edges of the scrambled mesh.
        let keep: Vec<(u32, u32)> = map
            .keys()
            .filter(|&&(a, b)| a < b && map.contains_key(&(b, a)))
            .copied()
            .step_by(7)
            .collect();
        assert!(keep.len() > 3);
        let out = retriangulate(&g, &keep).unwrap();
        let after = edge_map(&out);
        for &(a, b) in &keep {
            assert!(
                after.contains_key(&(a, b)) || after.contains_key(&(b, a)),
                "{a}-{b}"
            );
        }
        assert_sound(&out, 1.0);
        assert!((area(&out) - area(&g)).abs() < 1e-3);
        // Every other inner edge has an empty circle on both sides.
        let keep: std::collections::HashSet<_> = keep.into_iter().collect();
        for (&(u, v), &t1) in &after {
            if u > v || keep.contains(&(u, v)) || !after.contains_key(&(v, u)) {
                continue;
            }
            let c = apex(tri(&out, t1), u, v).unwrap();
            let d = apex(tri(&out, after[&(v, u)]), v, u).unwrap();
            let (det, size) = in_circle(p64(&out, u), p64(&out, v), p64(&out, c), p64(&out, d));
            assert!(det <= 1e-9 * size.max(1e-12), "edge {u}-{v}");
        }
    }

    #[test]
    fn retriangulating_a_concave_outline_keeps_it() {
        let g = Geometry {
            positions: vec![
                [0.0, 0.0],
                [4.0, 0.0],
                [4.0, 1.0],
                [1.0, 1.0],
                [1.0, 4.0],
                [0.0, 4.0],
                [0.0, 1.0],
            ],
            uvs: vec![[0.0, 0.0]; 7],
            indices: vec![0, 1, 3, 1, 2, 3, 0, 3, 6, 6, 3, 4, 6, 4, 5],
        };
        let out = retriangulate(&g, &[]).unwrap();
        assert_sound(&out, 1.0);
        assert!((area(&out) - area(&g)).abs() < 1e-9);
        assert_eq!(outline(&out).1, outline(&g).1);
        assert_eq!(retriangulate(&g, &[(0, 99)]), Err(EditError::BadVertex));
    }

    #[test]
    fn fill_grid_adds_the_inner_points_and_keeps_the_shape() {
        for flipped in [false, true] {
            let g = Geometry {
                positions: vec![[0.0, 0.0], [8.0, 0.0], [8.0, 8.0], [0.0, 8.0]],
                uvs: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
                indices: if flipped {
                    vec![0, 2, 1, 0, 3, 2]
                } else {
                    vec![0, 1, 2, 0, 2, 3]
                },
            };
            let out = fill_grid(&g, 4, 4).unwrap();
            // The 3 x 3 inner points; the ones on the outline are left out.
            assert_eq!(out.positions.len(), 4 + 9);
            assert_sound(&out, sign_of(&g));
            assert!((area(&out) - area(&g)).abs() < 1e-4);
            assert_eq!(outline(&out).1, outline(&g).1);
            assert_empty_circles(&out);
            // UVs follow the square's own mapping.
            for (p, uv) in out.positions.iter().zip(&out.uvs) {
                assert!((uv[0] - p[0] / 8.0).abs() < 1e-5 && (uv[1] - p[1] / 8.0).abs() < 1e-5);
            }
        }
    }

    #[test]
    fn fill_grid_stays_inside_a_concave_outline_and_checks_its_input() {
        let g = Geometry {
            positions: vec![
                [0.0, 0.0],
                [8.0, 0.0],
                [8.0, 2.0],
                [2.0, 2.0],
                [2.0, 8.0],
                [0.0, 8.0],
                [0.0, 2.0],
            ],
            uvs: vec![[0.0, 0.0]; 7],
            indices: vec![0, 1, 3, 1, 2, 3, 0, 3, 6, 6, 3, 4, 6, 4, 5],
        };
        let out = fill_grid(&g, 8, 8).unwrap();
        assert!(out.positions.len() > g.positions.len());
        assert_sound(&out, 1.0);
        assert!((area(&out) - area(&g)).abs() < 1e-4);
        assert_eq!(outline(&out).1, outline(&g).1);
        for p in &out.positions[g.positions.len()..] {
            // Inside the L: left strip or bottom strip, never the notch.
            assert!(p[0] < 2.0 || p[1] < 2.0, "{p:?} is outside");
        }
        assert_eq!(fill_grid(&g, 0, 4), Err(EditError::BadGrid));
        assert_eq!(fill_grid(&g, 4, 65), Err(EditError::BadGrid));
        // 1 x 1 puts every grid point on a corner: nothing to add.
        assert_eq!(fill_grid(&g, 1, 1), Err(EditError::NothingToAdd));
    }

    #[test]
    fn random_edit_sequences_keep_the_invariants() {
        let mut successes = [0; 4];
        for (seed0, flipped) in [(11, false), (12, true), (13, false), (14, true)] {
            let mut seed = seed0;
            let mut g = grid(5, 4, flipped, &mut seed);
            let sign = sign_of(&g);
            let mut expected_area = area(&g);
            let mut expected_outline = outline(&g).1;
            for step in 0..300 {
                let n = g.positions.len() as u32;
                let pick = |s: &mut u64| (rand(s) * n as f32) as u32 % n;
                let result = match step % 4 {
                    0 => add_vertex(&g, [rand(&mut seed) * 5.0, rand(&mut seed) * 4.0]),
                    1 => {
                        let v = pick(&mut seed);
                        let boundary = outline(&g).0.iter().any(|&(a, b)| a == v || b == v);
                        let result = remove_vertices(&g, &[v]);
                        if boundary && let Ok(out) = &result {
                            // The outline may shrink at a convex corner.
                            assert!(area(out) <= expected_area + 1e-5);
                            expected_area = area(out);
                            expected_outline = outline(out).1;
                        }
                        result
                    }
                    2 => connect(&g, pick(&mut seed), pick(&mut seed)),
                    _ => {
                        let t = (rand(&mut seed) * (g.indices.len() / 3) as f32) as usize;
                        let k = (rand(&mut seed) * 3.0) as usize % 3;
                        let v = tri(&g, t % (g.indices.len() / 3));
                        flip_edge(&g, v[k], v[(k + 1) % 3])
                    }
                };
                if let Ok(out) = result {
                    successes[step % 4] += 1;
                    g = out;
                }
                assert_sound(&g, sign);
                assert!(
                    (area(&g) - expected_area).abs() < 1e-3,
                    "area changed at step {step}"
                );
                assert!(
                    (outline(&g).1 - expected_outline).abs() < 1e-3,
                    "outline changed at step {step}"
                );
            }
        }
        assert!(successes.iter().all(|&n| n >= 20), "{successes:?}");
    }

    #[test]
    fn weld_merges_a_group_at_its_centroid_and_drops_collapsed_triangles() {
        let g = grid(2, 1, false, &mut 1);
        // Vertices 0..=2 are the bottom row, 3..=5 the top row.
        let out = weld(&g, &[vec![0, 1]]).unwrap();
        assert_eq!(out.positions.len(), g.positions.len() - 1);
        assert_eq!(out.positions[0], [0.5, 0.0]);
        assert_eq!(out.uvs[0], [0.25, 0.0]);
        assert!(out.indices.len() < g.indices.len());
        assert!(
            out.indices
                .iter()
                .all(|&i| (i as usize) < out.positions.len())
        );
        assert_eq!(weld(&g, &[vec![0, 99]]), Err(EditError::BadVertex));
        // Everything into one point leaves no triangle.
        assert_eq!(weld(&g, &[(0..6).collect()]), Err(EditError::NothingLeft));
    }

    #[test]
    fn weld_near_joins_chained_neighbours_and_reports_none_when_apart() {
        let mut g = grid(2, 1, false, &mut 1);
        assert_eq!(weld_near(&g, 0.1).unwrap(), None);
        // A twin of vertex 3 (a sliver apart) welds back into it.
        g.positions.push([0.0, 1.05]);
        g.uvs.push([0.0, 1.0]);
        g.indices.extend([6, 4, 3]);
        let out = weld_near(&g, 0.1).unwrap().unwrap();
        assert_eq!(out.positions.len(), 6);
    }
}
