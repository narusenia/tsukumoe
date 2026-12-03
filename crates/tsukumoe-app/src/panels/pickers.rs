// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Model-aware item builders for searchable pickers (parent deformers, parts,
//! clipping masks, meshes, bones) with hierarchy indentation, type icons, and
//! cycle-safe descendant exclusion.

use std::collections::HashSet;

use tsukumoe_core::elements::PartId;
use tsukumoe_core::model::Model;
use tsukumoe_core::rig::{DeformerRef, MeshId};
use tsukumoe_ui::{Icon, PickerItem};

/// Owned variant of [`PickerItem`] built from a [`Model`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedPickerItem<T> {
    pub value: T,
    pub label: String,
    pub secondary: Option<String>,
    pub icon: Option<Icon>,
    pub depth: usize,
}

/// Borrows a slice of [`OwnedPickerItem`] into [`PickerItem`]s for `tsukumoe_ui`.
pub fn borrow_items<T: Clone>(items: &[OwnedPickerItem<T>]) -> Vec<PickerItem<'_, T>> {
    items
        .iter()
        .map(|it| PickerItem {
            value: it.value.clone(),
            label: it.label.as_str(),
            secondary: it.secondary.as_deref(),
            icon: it.icon,
            depth: it.depth,
        })
        .collect()
}

/// All deformers in hierarchy order (roots first, children indented), excluding
/// `exclude_subtrees` and their descendants so parent loops cannot be picked.
pub fn deformer_items(
    model: &Model,
    exclude_subtrees: &[DeformerRef],
    none_label: Option<&str>,
) -> Vec<OwnedPickerItem<Option<String>>> {
    let mut out = Vec::new();
    if let Some(label) = none_label {
        out.push(OwnedPickerItem {
            value: None,
            label: label.to_owned(),
            secondary: None,
            icon: Some(Icon::Unlink),
            depth: 0,
        });
    }
    let excluded: Vec<DeformerRef> = exclude_subtrees.to_vec();
    let mut all: Vec<(DeformerRef, String, Option<DeformerRef>, Icon, Option<String>)> = Vec::new();
    for (id, name, w) in model.warps().iter() {
        all.push((
            DeformerRef::Warp(id),
            name.to_owned(),
            w.parent,
            Icon::Grid,
            model.parts().name(w.part).map(str::to_owned),
        ));
    }
    for (id, name, r) in model.rotations().iter() {
        all.push((
            DeformerRef::Rotation(id),
            name.to_owned(),
            r.parent,
            Icon::Rotate,
            model.parts().name(r.part).map(str::to_owned),
        ));
    }
    let known: Vec<DeformerRef> = all.iter().map(|e| e.0).collect();
    let mut visited: Vec<DeformerRef> = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn visit(
        parent: Option<DeformerRef>,
        depth: usize,
        all: &[(DeformerRef, String, Option<DeformerRef>, Icon, Option<String>)],
        known: &[DeformerRef],
        excluded: &[DeformerRef],
        visited: &mut Vec<DeformerRef>,
        out: &mut Vec<OwnedPickerItem<Option<String>>>,
    ) {
        for (r, name, p, icon, part) in all {
            let matches_parent = match parent {
                None => p.is_none() || p.is_some_and(|pr| !known.contains(&pr)),
                Some(want) => *p == Some(want),
            };
            if !matches_parent || excluded.contains(r) || visited.contains(r) {
                continue;
            }
            visited.push(*r);
            out.push(OwnedPickerItem {
                value: Some(name.clone()),
                label: name.clone(),
                secondary: part.clone(),
                icon: Some(*icon),
                depth,
            });
            visit(Some(*r), depth + 1, all, known, excluded, visited, out);
        }
    }

    visit(None, 0, &all, &known, &excluded, &mut visited, &mut out);
    out
}

/// All parts in hierarchy order (roots first, children indented), excluding
/// `exclude_subtree` and its descendants.
pub fn part_items(
    model: &Model,
    exclude_subtree: Option<PartId>,
    none_label: Option<&str>,
) -> Vec<OwnedPickerItem<Option<String>>> {
    let mut out = Vec::new();
    if let Some(label) = none_label {
        out.push(OwnedPickerItem {
            value: None,
            label: label.to_owned(),
            secondary: None,
            icon: Some(Icon::Unlink),
            depth: 0,
        });
    }
    let all: Vec<(PartId, String, Option<PartId>)> = model
        .parts()
        .iter()
        .map(|(id, name, p)| (id, name.to_owned(), p.parent))
        .collect();
    let known: HashSet<PartId> = all.iter().map(|e| e.0).collect();
    let mut visited: HashSet<PartId> = HashSet::new();

    fn visit(
        parent: Option<PartId>,
        depth: usize,
        all: &[(PartId, String, Option<PartId>)],
        known: &HashSet<PartId>,
        exclude: Option<PartId>,
        visited: &mut HashSet<PartId>,
        out: &mut Vec<OwnedPickerItem<Option<String>>>,
    ) {
        for (id, name, p) in all {
            let matches_parent = match parent {
                None => p.is_none() || p.is_some_and(|pp| !known.contains(&pp)),
                Some(want) => *p == Some(want),
            };
            if !matches_parent || exclude == Some(*id) || !visited.insert(*id) {
                continue;
            }
            out.push(OwnedPickerItem {
                value: Some(name.clone()),
                label: name.clone(),
                secondary: None,
                icon: Some(Icon::Folder),
                depth,
            });
            visit(Some(*id), depth + 1, all, known, exclude, visited, out);
        }
    }

    visit(
        None,
        0,
        &all,
        &known,
        exclude_subtree,
        &mut visited,
        &mut out,
    );
    out
}

/// All meshes eligible to mask every mesh in `targets` (includes currently
/// assigned masks so they can be unchecked in a multi-picker, while excluding
/// any target itself and any mesh transitively masked by a target).
pub fn mask_items(model: &Model, targets: &[String]) -> Vec<OwnedPickerItem<String>> {
    let target_ids: Vec<MeshId> = targets
        .iter()
        .filter_map(|n| model.meshes().find(n))
        .collect();
    let masked_by_any_target = |start: MeshId| -> bool {
        let mut stack = vec![start];
        let mut seen = HashSet::new();
        while let Some(id) = stack.pop() {
            if target_ids.contains(&id) {
                return true;
            }
            if !seen.insert(id) {
                continue;
            }
            if let Some(m) = model.meshes().get(id) {
                stack.extend(m.masks.iter().copied());
            }
        }
        false
    };
    let mut out: Vec<OwnedPickerItem<String>> = model
        .meshes()
        .iter()
        .filter(|(id, _, _)| !target_ids.contains(id) && !masked_by_any_target(*id))
        .map(|(_, name, m)| OwnedPickerItem {
            value: name.to_owned(),
            label: name.to_owned(),
            secondary: model.parts().name(m.part).map(str::to_owned),
            icon: Some(Icon::Image),
            depth: 0,
        })
        .collect();
    out.sort_by(|a, b| {
        a.secondary
            .as_deref()
            .unwrap_or("")
            .cmp(b.secondary.as_deref().unwrap_or(""))
            .then_with(|| a.label.cmp(&b.label))
    });
    out
}

/// All meshes in the model (useful for Bone weight target picker, etc.).
pub fn mesh_items(model: &Model) -> Vec<OwnedPickerItem<String>> {
    let mut out: Vec<OwnedPickerItem<String>> = model
        .meshes()
        .iter()
        .map(|(_, name, m)| OwnedPickerItem {
            value: name.to_owned(),
            label: name.to_owned(),
            secondary: model.parts().name(m.part).map(str::to_owned),
            icon: Some(Icon::Image),
            depth: 0,
        })
        .collect();
    out.sort_by(|a, b| {
        a.secondary
            .as_deref()
            .unwrap_or("")
            .cmp(b.secondary.as_deref().unwrap_or(""))
            .then_with(|| a.label.cmp(&b.label))
    });
    out
}

/// All bones in hierarchy order (roots first, children indented).
pub fn bone_items(model: &Model) -> Vec<OwnedPickerItem<String>> {
    use tsukumoe_core::rig::BoneId;
    let all: Vec<(BoneId, String, Option<BoneId>)> = model
        .bones()
        .iter()
        .map(|(id, name, b)| (id, name.to_owned(), b.parent))
        .collect();
    let known: HashSet<BoneId> = all.iter().map(|e| e.0).collect();
    let mut visited: HashSet<BoneId> = HashSet::new();
    let mut out = Vec::new();

    fn visit(
        parent: Option<BoneId>,
        depth: usize,
        all: &[(BoneId, String, Option<BoneId>)],
        known: &HashSet<BoneId>,
        visited: &mut HashSet<BoneId>,
        out: &mut Vec<OwnedPickerItem<String>>,
    ) {
        for (id, name, p) in all {
            let matches_parent = match parent {
                None => p.is_none() || p.is_some_and(|pp| !known.contains(&pp)),
                Some(want) => *p == Some(want),
            };
            if !matches_parent || !visited.insert(*id) {
                continue;
            }
            out.push(OwnedPickerItem {
                value: name.clone(),
                label: name.clone(),
                secondary: None,
                icon: Some(Icon::Bone),
                depth,
            });
            visit(Some(*id), depth + 1, all, known, visited, out);
        }
    }

    visit(None, 0, &all, &known, &mut visited, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tsukumoe_core::command::{Command, RotationBase};

    #[test]
    fn deformer_items_indent_hierarchy_and_exclude_descendants() {
        let mut m = Model::new();
        m.apply(Command::AddPart {
            name: "P".into(),
            parent: None,
        })
        .unwrap();
        let rect = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
        m.apply(Command::AddWarpDeformer {
            name: "Root".into(),
            part: "P".into(),
            parent: None,
            rows: 1,
            columns: 1,
            base_points: rect.clone(),
        })
        .unwrap();
        m.apply(Command::AddRotationDeformer {
            name: "Child".into(),
            part: "P".into(),
            parent: Some("Root".into()),
            base: RotationBase {
                origin: [0.0, 0.0],
                angle_degrees: 0.0,
                scale: 1.0,
                reflect_x: false,
                reflect_y: false,
            },
        })
        .unwrap();
        m.apply(Command::AddWarpDeformer {
            name: "GrandChild".into(),
            part: "P".into(),
            parent: Some("Child".into()),
            rows: 1,
            columns: 1,
            base_points: rect,
        })
        .unwrap();

        let all = deformer_items(&m, &[], Some("None"));
        let pairs: Vec<(Option<&str>, usize)> = all
            .iter()
            .map(|i| (i.value.as_deref(), i.depth))
            .collect();
        assert_eq!(
            pairs,
            vec![
                (None, 0),
                (Some("Root"), 0),
                (Some("Child"), 1),
                (Some("GrandChild"), 2),
            ]
        );

        let child_ref = DeformerRef::Rotation(m.rotations().find("Child").unwrap());
        let without_child = deformer_items(&m, &[child_ref], Some("None"));
        let names: Vec<Option<&str>> = without_child.iter().map(|i| i.value.as_deref()).collect();
        assert_eq!(names, vec![None, Some("Root")]);
    }

    #[test]
    fn part_items_exclude_self_and_descendants() {
        let mut m = Model::new();
        for (name, parent) in [
            ("Body", None),
            ("Head", Some("Body")),
            ("Hair", Some("Head")),
            ("Arm", Some("Body")),
        ] {
            m.apply(Command::AddPart {
                name: name.into(),
                parent: parent.map(str::to_owned),
            })
            .unwrap();
        }
        let head = m.parts().find("Head").unwrap();
        let items = part_items(&m, Some(head), Some("None"));
        let pairs: Vec<(Option<&str>, usize)> = items
            .iter()
            .map(|i| (i.value.as_deref(), i.depth))
            .collect();
        assert_eq!(pairs, vec![(None, 0), (Some("Body"), 0), (Some("Arm"), 1)]);
    }

    #[test]
    fn mask_items_include_assigned_masks_and_exclude_cycles() {
        let mut m = Model::new();
        m.apply(Command::AddPart {
            name: "P".into(),
            parent: None,
        })
        .unwrap();
        let tri = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        for name in ["A", "B", "C"] {
            m.apply(Command::AddMesh {
                name: name.into(),
                part: "P".into(),
                positions: tri.clone(),
                uvs: tri.clone(),
                indices: vec![0, 1, 2],
            })
            .unwrap();
        }
        // A is masked by B; C is masked by A -> C cannot mask A (cycle), B stays listed.
        m.apply(Command::SetMeshMasks {
            name: "A".into(),
            masks: vec!["B".into()],
            inverted: false,
        })
        .unwrap();
        m.apply(Command::SetMeshMasks {
            name: "C".into(),
            masks: vec!["A".into()],
            inverted: false,
        })
        .unwrap();

        let items = mask_items(&m, &["A".into()]);
        let names: Vec<&str> = items.iter().map(|i| i.value.as_str()).collect();
        assert_eq!(names, vec!["B"]);
    }
}
