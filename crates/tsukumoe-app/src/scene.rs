// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The evaluated model behind the viewport, without any GPU state: the model
//! compiled for evaluation, one frame of its pose, and the fit of the view.
//! Parameter values come from the view state, not from the model.

use tsukumoe_core::command::{BoneBase, RotationBase};
use tsukumoe_core::compiled::{CompiledModel, RotationKf};
use tsukumoe_core::eval::Frame;
use tsukumoe_core::model::Model;
use tsukumoe_core::rig::BoneTransform;

use crate::view::ViewState;

/// Used when the model draws nothing at its default pose.
const FALLBACK_VIEW: [f32; 4] = [-1.0, -1.0, 1.0, 1.0];
/// Space around the model, as a fraction of its size.
const MARGIN: f32 = 0.05;

/// The bounding box `[x0, y0, x1, y1]` of `x, y` pairs, or `None` when empty.
pub fn bounds(positions: &[f32]) -> Option<[f32; 4]> {
    let points = positions.as_chunks::<2>().0;
    let (first, rest) = points.split_first()?;
    let init = [first[0], first[1], first[0], first[1]];
    Some(rest.iter().fold(init, |b, p| {
        [
            b[0].min(p[0]),
            b[1].min(p[1]),
            b[2].max(p[0]),
            b[3].max(p[1]),
        ]
    }))
}

/// Grows `bounds` by a margin and widens one side so the view has the aspect
/// ratio of a `width` x `height` target, keeping the center.
pub fn fit_view(bounds: [f32; 4], width: u32, height: u32) -> [f32; 4] {
    let aspect = width.max(1) as f32 / height.max(1) as f32;
    let cx = (bounds[0] + bounds[2]) / 2.0;
    let cy = (bounds[1] + bounds[3]) / 2.0;
    let w = ((bounds[2] - bounds[0]) * (1.0 + 2.0 * MARGIN)).max(1e-3);
    let h = ((bounds[3] - bounds[1]) * (1.0 + 2.0 * MARGIN)).max(1e-3);
    let (w, h) = if w / h < aspect {
        (h * aspect, h)
    } else {
        (w, w / aspect)
    };
    [cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0]
}

/// A shape shown while it is being dragged, before it is committed. It is
/// laid over the compiled copy of the model that the scene draws; the edited
/// model is not touched (ADR-0019), and a rebuilt scene starts without one.
#[derive(Clone, Debug, PartialEq)]
pub enum Preview {
    /// The stored vertex positions of a mesh.
    Mesh {
        name: String,
        positions: Vec<[f32; 2]>,
    },
    /// The base control points of a warp deformer.
    Warp { name: String, points: Vec<[f32; 2]> },
    /// The base shape of a rotation deformer.
    Rotation { name: String, base: RotationBase },
    /// One keyform of a mesh, by its position in the dense grid.
    MeshKeyform {
        name: String,
        key: usize,
        positions: Vec<[f32; 2]>,
        opacity: f32,
        draw_order: f32,
    },
    /// One keyform of a warp deformer.
    WarpKeyform {
        name: String,
        key: usize,
        points: Vec<[f32; 2]>,
        opacity: f32,
    },
    /// One keyform of a rotation deformer.
    RotationKeyform {
        name: String,
        key: usize,
        base: RotationBase,
        opacity: f32,
    },
    /// The base transform of a bone.
    Bone { name: String, base: BoneBase },
    /// One keyform of a bone.
    BoneKeyform {
        name: String,
        key: usize,
        base: BoneBase,
    },
}

/// What a preview replaced, to put back.
enum Saved {
    Floats {
        warp: bool,
        start: usize,
        data: Vec<f32>,
    },
    Rotation {
        index: usize,
        base: RotationKf,
    },
    MeshKeyform {
        start: usize,
        data: Vec<f32>,
        attr: usize,
        attrs: [f32; 8],
    },
    WarpKeyform {
        start: usize,
        data: Vec<f32>,
        opacity: usize,
        old_opacity: f32,
    },
    RotationKeyform {
        index: usize,
        kf: RotationKf,
    },
    Bone {
        index: usize,
        base: BoneTransform,
    },
    BoneKeyform {
        index: usize,
        kf: BoneTransform,
    },
}

type BoundaryEdges = std::sync::Arc<[(u32, u32)]>;
type BoundaryCache = std::cell::RefCell<std::collections::HashMap<usize, BoundaryEdges>>;

pub struct Scene {
    pub model: CompiledModel<'static>,
    pub frame: Frame,
    bounds: [f32; 4],
    part_names: Vec<String>,
    warp_names: Vec<String>,
    rotation_names: Vec<String>,
    previews: Vec<Preview>,
    saved: Vec<Saved>,
    boundaries: BoundaryCache,
}

impl Scene {
    pub fn new(source: &Model) -> Result<Self, String> {
        Self::new_solo(source, None)
    }

    /// [`Scene::new`] drawing only the meshes named in `keep` (when given), on top
    /// of the ones the model already hides. The model is not changed.
    pub fn new_solo(source: &Model, keep: Option<&[String]>) -> Result<Self, String> {
        let mut model = source.compile().map_err(|e| e.to_string())?;
        if let Some(keep) = keep {
            let kept: Vec<u32> = keep
                .iter()
                .filter_map(|n| model.mesh_index(n))
                .map(|i| i as u32)
                .collect();
            let mut hidden: Vec<u32> = (0..model.meshes.len() as u32)
                .filter(|i| !kept.contains(i))
                .chain(model.mesh_hidden.iter().copied())
                .collect();
            hidden.sort_unstable();
            hidden.dedup();
            model.mesh_hidden = std::borrow::Cow::Owned(hidden);
        }
        let mut frame = Frame::new(&model);
        frame.evaluate(&model);
        let bounds = bounds(frame.draw_list(&model).positions()).unwrap_or(FALLBACK_VIEW);
        Ok(Self {
            model,
            frame,
            bounds,
            part_names: source.part_order_names(),
            warp_names: source
                .warps()
                .iter()
                .map(|(_, n, _)| n.to_owned())
                .collect(),
            rotation_names: source
                .rotations()
                .iter()
                .map(|(_, n, _)| n.to_owned())
                .collect(),
            previews: Vec::new(),
            saved: Vec::new(),
            boundaries: std::cell::RefCell::new(std::collections::HashMap::new()),
        })
    }

    /// Cached boundary edges of mesh `mesh_index` for this compiled scene so
    /// hover and multi-select outlines avoid sorting `3 * triangles` every frame.
    pub fn boundary_edges(
        &self,
        mesh_index: usize,
        indices: &[u32],
    ) -> std::sync::Arc<[(u32, u32)]> {
        if let Some(hit) = self.boundaries.borrow().get(&mesh_index) {
            return hit.clone();
        }
        let edges: std::sync::Arc<[(u32, u32)]> =
            crate::panels::selection_overlay::boundary_edges(indices).into();
        self.boundaries
            .borrow_mut()
            .insert(mesh_index, edges.clone());
        edges
    }

    /// Shows `preview` (or, with `None`, the model as it is). True if that
    /// changed what is drawn; the next [`Scene::advance`] evaluates it.
    pub fn set_preview(&mut self, preview: Option<&Preview>) -> bool {
        self.set_previews(preview.map(std::slice::from_ref).unwrap_or_default())
    }

    /// Shows several previews at once (a drag that moves a shape and what
    /// hangs from it). An empty list shows the model as it is.
    pub fn set_previews(&mut self, previews: &[Preview]) -> bool {
        if self.previews == previews {
            return false;
        }
        // Put back what the last previews replaced, in the opposite order.
        for saved in std::mem::take(&mut self.saved).into_iter().rev() {
            match saved {
                Saved::Floats { warp, start, data } => {
                    let target = if warp {
                        self.model.warp_base_points.to_mut()
                    } else {
                        self.model.mesh_base_positions.to_mut()
                    };
                    target[start..start + data.len()].copy_from_slice(&data);
                }
                Saved::Rotation { index, base } => {
                    self.model.rotations.to_mut()[index].base = base;
                }
                Saved::MeshKeyform {
                    start,
                    data,
                    attr,
                    attrs,
                } => {
                    self.model.mesh_kf_positions.to_mut()[start..start + data.len()]
                        .copy_from_slice(&data);
                    self.model.mesh_kf_attrs.to_mut()[attr] = attrs;
                }
                Saved::WarpKeyform {
                    start,
                    data,
                    opacity,
                    old_opacity,
                } => {
                    self.model.warp_kf_points.to_mut()[start..start + data.len()]
                        .copy_from_slice(&data);
                    self.model.warp_kf_opacity.to_mut()[opacity] = old_opacity;
                }
                Saved::RotationKeyform { index, kf } => {
                    self.model.rotation_kf.to_mut()[index] = kf;
                }
                Saved::Bone { index, base } => {
                    self.model.bones.to_mut()[index].base = base;
                }
                Saved::BoneKeyform { index, kf } => {
                    self.model.bone_kf.to_mut()[index] = kf;
                }
            }
        }
        self.previews = previews.to_vec();
        for preview in previews {
            let saved = self.apply_preview(preview);
            self.saved.extend(saved);
        }
        true
    }

    /// Lays one preview over the compiled model; what it replaced, if it applied.
    fn apply_preview(&mut self, preview: &Preview) -> Option<Saved> {
        match preview {
            Preview::Mesh { name, positions } => self.model.mesh_index(name).and_then(|i| {
                let def = self.model.meshes[i];
                let (start, n) = (def.vertex_start as usize * 2, def.vertex_count as usize);
                (n == positions.len()).then(|| {
                    let target = self.model.mesh_base_positions.to_mut();
                    let data = target[start..start + n * 2].to_vec();
                    for (k, p) in positions.iter().enumerate() {
                        target[start + 2 * k] = p[0];
                        target[start + 2 * k + 1] = p[1];
                    }
                    Saved::Floats {
                        warp: false,
                        start,
                        data,
                    }
                })
            }),
            Preview::Warp { name, points } => {
                let i = self.warp_names.iter().position(|n| n == name);
                i.and_then(|i| {
                    let def = self.model.warps[i];
                    let (start, n) = (def.point_start as usize, def.point_count as usize);
                    (n == points.len()).then(|| {
                        let target = self.model.warp_base_points.to_mut();
                        let data = target[start..start + n * 2].to_vec();
                        for (k, p) in points.iter().enumerate() {
                            target[start + 2 * k] = p[0];
                            target[start + 2 * k + 1] = p[1];
                        }
                        Saved::Floats {
                            warp: true,
                            start,
                            data,
                        }
                    })
                })
            }
            Preview::MeshKeyform {
                name,
                key,
                positions,
                opacity,
                draw_order,
            } => {
                let i = self.model.mesh_index(name)?;
                let def = self.model.meshes[i];
                let first = def.keyforms.get()?.first as usize;
                let n = def.vertex_count as usize;
                let start = def.kf_positions as usize + key * n * 2;
                let attr = first + key;
                if positions.len() != n
                    || start + n * 2 > self.model.mesh_kf_positions.len()
                    || attr >= self.model.mesh_kf_attrs.len()
                {
                    return None;
                }
                let target = self.model.mesh_kf_positions.to_mut();
                let data = target[start..start + n * 2].to_vec();
                for (k, p) in positions.iter().enumerate() {
                    target[start + 2 * k] = p[0];
                    target[start + 2 * k + 1] = p[1];
                }
                let attrs = self.model.mesh_kf_attrs[attr];
                let mut changed = attrs;
                changed[0] = *opacity;
                changed[1] = *draw_order;
                self.model.mesh_kf_attrs.to_mut()[attr] = changed;
                Some(Saved::MeshKeyform {
                    start,
                    data,
                    attr,
                    attrs,
                })
            }
            Preview::WarpKeyform {
                name,
                key,
                points,
                opacity,
            } => {
                let i = self.warp_names.iter().position(|n| n == name)?;
                let def = self.model.warps[i];
                let first = def.keyforms.get()?.first as usize;
                let n = def.point_count as usize;
                let start = def.kf_points as usize + key * n * 2;
                let at = first + key;
                if points.len() != n
                    || start + n * 2 > self.model.warp_kf_points.len()
                    || at >= self.model.warp_kf_opacity.len()
                {
                    return None;
                }
                let target = self.model.warp_kf_points.to_mut();
                let data = target[start..start + n * 2].to_vec();
                for (k, p) in points.iter().enumerate() {
                    target[start + 2 * k] = p[0];
                    target[start + 2 * k + 1] = p[1];
                }
                let old_opacity = self.model.warp_kf_opacity[at];
                self.model.warp_kf_opacity.to_mut()[at] = *opacity;
                Some(Saved::WarpKeyform {
                    start,
                    data,
                    opacity: at,
                    old_opacity,
                })
            }
            Preview::RotationKeyform {
                name,
                key,
                base,
                opacity,
            } => {
                let i = self.rotation_names.iter().position(|n| n == name)?;
                let first = self.model.rotations[i].keyforms.get()?.first as usize;
                let index = first + key;
                if index >= self.model.rotation_kf.len() {
                    return None;
                }
                let old = self.model.rotation_kf[index];
                self.model.rotation_kf.to_mut()[index] = RotationKf {
                    origin: base.origin,
                    angle_degrees: base.angle_degrees,
                    scale: base.scale,
                    reflect_x: base.reflect_x.into(),
                    reflect_y: base.reflect_y.into(),
                    opacity: *opacity,
                };
                Some(Saved::RotationKeyform { index, kf: old })
            }
            Preview::Rotation { name, base } => {
                let i = self.rotation_names.iter().position(|n| n == name);
                i.map(|i| {
                    let old = self.model.rotations[i].base;
                    self.model.rotations.to_mut()[i].base = RotationKf {
                        origin: base.origin,
                        angle_degrees: base.angle_degrees,
                        scale: base.scale,
                        reflect_x: base.reflect_x.into(),
                        reflect_y: base.reflect_y.into(),
                        opacity: old.opacity,
                    };
                    Saved::Rotation {
                        index: i,
                        base: old,
                    }
                })
            }
            Preview::Bone { name, base } => {
                let i = (0..self.model.bones.len()).find(|&i| self.model.bone_name(i) == name)?;
                let old = self.model.bones[i].base;
                self.model.bones.to_mut()[i].base = BoneTransform {
                    translation: base.translation,
                    rotation_degrees: base.rotation_degrees,
                    scale: base.scale,
                };
                Some(Saved::Bone {
                    index: i,
                    base: old,
                })
            }
            Preview::BoneKeyform { name, key, base } => {
                let i = (0..self.model.bones.len()).find(|&i| self.model.bone_name(i) == name)?;
                let first = self.model.bones[i].keyforms.get()?.first as usize;
                let index = first + key;
                if index >= self.model.bone_kf.len() {
                    return None;
                }
                let old = self.model.bone_kf[index];
                self.model.bone_kf.to_mut()[index] = BoneTransform {
                    translation: base.translation,
                    rotation_degrees: base.rotation_degrees,
                    scale: base.scale,
                };
                Some(Saved::BoneKeyform { index, kf: old })
            }
        }
    }

    pub fn bounds(&self) -> [f32; 4] {
        self.bounds
    }

    /// Sets every parameter and part opacity override of the frame from the
    /// view state (the model defaults when the view has no override).
    pub fn apply(&mut self, view: &ViewState) {
        for i in 0..self.model.parameters.len() {
            let default = self.model.parameters[i].default;
            self.frame.set_parameter(i, default);
        }
        for (name, value) in view.set_values() {
            if let Some(i) = self.model.parameter_index(name) {
                self.frame.set_parameter(i, value);
            }
        }
        for i in 0..self.model.part_opacity.len() {
            let default = self.model.part_opacity[i];
            self.frame.set_part_opacity(i, default);
        }
        for (name, value) in view.part_opacities() {
            if let Some(i) = self.part_names.iter().position(|n| n == name) {
                self.frame.set_part_opacity(i, value);
            }
        }
    }

    /// The vertices of the mesh `name` as drawn now: deformers, keyforms and
    /// the current parameter values applied.
    pub fn drawn_positions(&self, name: &str) -> Option<Vec<[f32; 2]>> {
        let mesh = self.model.mesh_index(name)?;
        let list = self.frame.draw_list(&self.model);
        Some(list.drawable(mesh).positions.as_chunks::<2>().0.to_vec())
    }

    /// `[x0, y0, x1, y1]` around the vertices as drawn now of the meshes named,
    /// leaving out the ones not drawn (hidden, or under a hidden part). `None`
    /// if nothing is left.
    pub fn drawn_bounds<'n>(&self, names: impl IntoIterator<Item = &'n str>) -> Option<[f32; 4]> {
        let list = self.frame.draw_list(&self.model);
        let shown = list.order();
        let mut b: Option<[f32; 4]> = None;
        for name in names {
            let Some(i) = self.model.mesh_index(name) else {
                continue;
            };
            if !shown.contains(&(i as u32)) {
                continue;
            }
            for p in list.drawable(i).positions.as_chunks::<2>().0 {
                b = Some(b.map_or([p[0], p[1], p[0], p[1]], |b| {
                    [
                        b[0].min(p[0]),
                        b[1].min(p[1]),
                        b[2].max(p[0]),
                        b[3].max(p[1]),
                    ]
                }));
            }
        }
        b
    }

    pub fn advance(&mut self, dt: f32) {
        self.frame.advance(&self.model, dt);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tsukumoe_core::command::Command;

    #[test]
    fn bounds_and_fit_keep_the_aspect_and_the_center() {
        assert_eq!(bounds(&[]), None);
        assert_eq!(
            bounds(&[1.0, 5.0, -2.0, 3.0, 4.0, -1.0]),
            Some([-2.0, -1.0, 4.0, 5.0])
        );
        let b = [0.0, 0.0, 2.0, 1.0];
        for (w, h) in [(200, 100), (100, 200), (100, 100)] {
            let v = fit_view(b, w, h);
            assert!((((v[2] - v[0]) / (v[3] - v[1])) - w as f32 / h as f32).abs() < 1e-4);
            assert!(v[0] <= 0.0 && v[2] >= 2.0 && v[1] <= 0.0 && v[3] >= 1.0);
        }
        let v = fit_view([3.0, 3.0, 3.0, 3.0], 0, 0);
        assert!(v[2] > v[0] && v[3] > v[1]);
    }

    #[test]
    fn a_view_value_reaches_the_frame_and_missing_ones_use_the_default() {
        let mut m = Model::new();
        for (n, d) in [("A", 0.25), ("B", 0.75)] {
            m.apply(Command::AddParameter {
                name: n.into(),
                min: 0.0,
                max: 1.0,
                default: d,
                repeat: false,
            })
            .unwrap();
        }
        let mut scene = Scene::new(&m).unwrap();
        let mut view = ViewState::default();
        let p = m
            .parameters()
            .get(m.parameters().find("A").unwrap())
            .unwrap();
        view.set_param("A", p, 1.0);
        scene.apply(&view);
        let a = scene.model.parameter_index("A").unwrap();
        let b = scene.model.parameter_index("B").unwrap();
        assert_eq!(
            (
                scene.frame.parameters_mut()[a],
                scene.frame.parameters_mut()[b]
            ),
            (1.0, 0.75)
        );
        view.reset_params();
        scene.apply(&view);
        assert_eq!(scene.frame.parameters_mut()[a], 0.25);
    }

    #[test]
    fn the_drawn_positions_follow_a_keyform_driven_warp_and_the_parameter() {
        use tsukumoe_core::elements::{Parameter, Part};
        use tsukumoe_core::keyform::{Axis, Binding, KeyformGrid};
        use tsukumoe_core::model::ModelParts;
        use tsukumoe_core::rig::{ArtMesh, DeformerRef, WarpDeformer, WarpKeyform};
        let mut parts = ModelParts::default();
        let p = parts
            .parameters
            .insert("P", Parameter::new(0.0, 1.0, 0.0))
            .unwrap();
        let part = parts.parts.insert("Part", Part::default()).unwrap();
        let binding = parts.bindings.insert(
            Binding::new(vec![Axis {
                parameter: p,
                keys: vec![0.0, 1.0],
            }])
            .unwrap(),
        );
        let flat = vec![[0.0, 0.0], [2.0, 0.0], [0.0, 2.0], [2.0, 2.0]];
        // At P = 1 the whole grid slides two units to the right.
        let moved: Vec<[f32; 2]> = flat.iter().map(|q| [q[0] + 2.0, q[1]]).collect();
        let key = |points: Vec<[f32; 2]>| WarpKeyform {
            points,
            opacity: 1.0,
        };
        let warp = parts
            .warps
            .insert(
                "Warp",
                WarpDeformer {
                    part,
                    parent: None,
                    rows: 1,
                    columns: 1,
                    bezier: false,
                    base_points: flat.clone(),
                    rest_points: None,
                    keyforms: Some(KeyformGrid::new(binding, vec![key(flat), key(moved)])),
                },
            )
            .unwrap();
        let mut mesh = ArtMesh::new(
            part,
            vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            vec![[0.0, 0.0]; 3],
            vec![0, 1, 2],
        );
        mesh.parent = Some(DeformerRef::Warp(warp));
        parts.meshes.insert("Skin", mesh).unwrap();
        let model = Model::from_parts(parts).unwrap();
        let mut scene = Scene::new(&model).unwrap();
        let mut view = ViewState::default();
        let at_rest = scene.drawn_positions("Skin").unwrap();
        assert_eq!(at_rest[1], [2.0, 0.0]);
        // Moving the parameter moves where the vertices are drawn.
        let param = model
            .parameters()
            .get(model.parameters().find("P").unwrap())
            .unwrap();
        view.set_param("P", param, 1.0);
        scene.apply(&view);
        scene.advance(0.0);
        let moved = scene.drawn_positions("Skin").unwrap();
        assert!(
            (moved[1][0] - 4.0).abs() < 1e-4 && moved[1][1].abs() < 1e-4,
            "{:?}",
            moved[1]
        );
        assert!(scene.drawn_positions("Nope").is_none());
    }

    fn live_model() -> Model {
        use tsukumoe_core::command::RotationBase;
        let tri = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        let mut m = Model::new();
        for c in [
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
                base_points: vec![[0.0, 0.0], [4.0, 0.0], [0.0, 4.0], [4.0, 4.0]],
            },
            Command::AddRotationDeformer {
                name: "R".into(),
                part: "P".into(),
                parent: None,
                base: RotationBase {
                    origin: [10.0, 0.0],
                    angle_degrees: 0.0,
                    scale: 1.0,
                    reflect_x: false,
                    reflect_y: false,
                },
            },
            Command::AddMesh {
                name: "Skin".into(),
                part: "P".into(),
                positions: tri.clone(),
                uvs: tri.clone(),
                indices: vec![0, 1, 2],
            },
            Command::AddMesh {
                name: "Spin".into(),
                part: "P".into(),
                positions: vec![[1.0, 0.0], [2.0, 0.0], [1.0, 1.0]],
                uvs: tri.clone(),
                indices: vec![0, 1, 2],
            },
            Command::AddMesh {
                name: "Clipped".into(),
                part: "P".into(),
                positions: tri.clone(),
                uvs: tri,
                indices: vec![0, 1, 2],
            },
            Command::SetMeshParent {
                name: "Skin".into(),
                parent: Some("W".into()),
            },
            Command::SetMeshParent {
                name: "Spin".into(),
                parent: Some("R".into()),
            },
            Command::SetMeshMasks {
                name: "Clipped".into(),
                masks: vec!["Skin".into()],
                inverted: false,
            },
        ] {
            m.apply(c).unwrap();
        }
        m
    }

    type Drawn = Vec<Vec<[f32; 2]>>;

    fn drawn_all(scene: &Scene) -> Drawn {
        ["Skin", "Spin", "Clipped"]
            .iter()
            .map(|n| scene.drawn_positions(n).unwrap())
            .collect()
    }

    fn settle(scene: &mut Scene) {
        scene.advance(0.0);
    }

    #[test]
    fn a_preview_changes_what_is_drawn_not_the_model_and_clears_back() {
        use crate::dispatcher::Dispatcher;
        let d = Dispatcher::new(live_model());
        let (steps, rev) = (d.log().len(), d.revision());
        let mut scene = Scene::new(d.model()).unwrap();
        settle(&mut scene);
        let before = drawn_all(&scene);
        let preview = Preview::Mesh {
            name: "Clipped".into(),
            positions: vec![[5.0, 5.0], [6.0, 5.0], [5.0, 6.0]],
        };
        assert!(scene.set_preview(Some(&preview)));
        assert!(
            !scene.set_preview(Some(&preview)),
            "the same preview changes nothing"
        );
        settle(&mut scene);
        assert_eq!(scene.drawn_positions("Clipped").unwrap()[0], [5.0, 5.0]);
        // The edited model, its history and its saved flag are untouched.
        assert_eq!(
            (d.log().len(), d.revision(), d.dirty()),
            (steps, rev, false)
        );
        assert!(scene.set_preview(None));
        settle(&mut scene);
        assert_eq!(drawn_all(&scene), before);
        // A preview of the wrong size or for an unknown name is ignored.
        let bad = Preview::Mesh {
            name: "Clipped".into(),
            positions: vec![[0.0, 0.0]],
        };
        scene.set_preview(Some(&bad));
        settle(&mut scene);
        assert_eq!(drawn_all(&scene), before);
        scene.set_preview(Some(&Preview::Warp {
            name: "Nope".into(),
            points: vec![],
        }));
        assert_eq!(drawn_all(&scene), before);
    }

    /// Previews `preview`, then commits `command` and draws the new model: the
    /// two pictures are the same.
    fn preview_matches_commit(preview: Preview, command: Command) -> (Drawn, Drawn) {
        let mut d = crate::dispatcher::Dispatcher::new(live_model());
        let mut scene = Scene::new(d.model()).unwrap();
        settle(&mut scene);
        let before = drawn_all(&scene);
        scene.set_preview(Some(&preview));
        settle(&mut scene);
        let live = drawn_all(&scene);
        assert_ne!(live, before, "the preview changes the picture");
        d.submit(command).unwrap();
        let mut committed = Scene::new(d.model()).unwrap();
        settle(&mut committed);
        let after = drawn_all(&committed);
        // Esc: dropping the preview returns the old picture.
        scene.set_preview(None);
        settle(&mut scene);
        assert_eq!(drawn_all(&scene), before);
        (live, after)
    }

    fn close(a: &Drawn, b: &Drawn) {
        for (x, y) in a.iter().flatten().zip(b.iter().flatten()) {
            assert!(
                (x[0] - y[0]).abs() < 1e-4 && (x[1] - y[1]).abs() < 1e-4,
                "{x:?} vs {y:?}"
            );
        }
    }

    #[test]
    fn a_mesh_preview_is_the_committed_picture() {
        let positions = vec![[0.5, 0.5], [1.5, 0.0], [0.0, 1.0]];
        let (live, after) = preview_matches_commit(
            Preview::Mesh {
                name: "Skin".into(),
                positions: positions.clone(),
            },
            Command::SetMeshPositions {
                name: "Skin".into(),
                positions,
            },
        );
        close(&live, &after);
    }

    #[test]
    fn a_warp_preview_moves_its_children_and_is_the_committed_picture() {
        let points = vec![[0.0, 0.0], [6.0, 0.0], [0.0, 4.0], [6.0, 5.0]];
        let (live, after) = preview_matches_commit(
            Preview::Warp {
                name: "W".into(),
                points: points.clone(),
            },
            Command::SetWarpBasePoints {
                name: "W".into(),
                points,
            },
        );
        close(&live, &after);
        // The child (Skin, index 0) moved with its parent.
        assert!(live[0][1][0] > 1.0 + 1e-3);
    }

    #[test]
    fn a_rotation_preview_turns_its_children_and_is_the_committed_picture() {
        use tsukumoe_core::command::RotationBase;
        let base = RotationBase {
            origin: [10.0, 1.0],
            angle_degrees: 90.0,
            scale: 2.0,
            reflect_x: false,
            reflect_y: true,
        };
        let (live, after) = preview_matches_commit(
            Preview::Rotation {
                name: "R".into(),
                base,
            },
            Command::SetRotationBase {
                name: "R".into(),
                base,
            },
        );
        close(&live, &after);
    }

    #[test]
    fn a_solo_scene_draws_only_the_kept_meshes_and_leaves_the_model_alone() {
        use tsukumoe_core::command::Command;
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
                uvs: tri.clone(),
                indices: vec![0, 1, 2],
            },
            Command::AddMesh {
                name: "B".into(),
                part: "P".into(),
                positions: tri.clone(),
                uvs: tri,
                indices: vec![0, 1, 2],
            },
        ] {
            m.apply(c).unwrap();
        }
        let drawn = |scene: &Scene| {
            let list = scene.frame.draw_list(&scene.model);
            list.order().to_vec()
        };
        assert_eq!(drawn(&Scene::new(&m).unwrap()).len(), 2);
        let solo = Scene::new_solo(&m, Some(&["B".to_owned()])).unwrap();
        let b = solo.model.mesh_index("B").unwrap() as u32;
        assert_eq!(drawn(&solo), vec![b]);
        // A name the model does not have keeps nothing drawn rather than failing.
        assert!(drawn(&Scene::new_solo(&m, Some(&["Nope".to_owned()])).unwrap()).is_empty());
    }
}
