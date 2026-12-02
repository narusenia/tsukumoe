// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The command list for the palette, generated from the `Command` JSON Schema
//! (`tsukumoe-core`'s `schema` feature). `tsukumoe-cli` builds the same list
//! for MCP; this is a small separate reading of the schema so the editor does
//! not depend on the CLI crate. Moving the shared generator into a common
//! crate is an open item.

use schemars::schema_for;
use serde_json::{Map, Value, json};
use tsukumoe_core::command::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    Text,
    Number,
    Bool,
    /// Arrays and objects: typed as JSON.
    Json,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub kind: FieldKind,
    pub required: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandInfo {
    /// The `type` tag, such as `add_parameter`.
    pub name: String,
    pub description: String,
    pub fields: Vec<Field>,
}

fn kind_of(schema: &Value) -> FieldKind {
    let types: Vec<&str> = match &schema["type"] {
        Value::String(s) => vec![s.as_str()],
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    };
    let non_null: Vec<&&str> = types.iter().filter(|t| **t != "null").collect();
    match non_null.as_slice() {
        [t] if **t == "string" => FieldKind::Text,
        [t] if **t == "number" || **t == "integer" => FieldKind::Number,
        [t] if **t == "boolean" => FieldKind::Bool,
        _ => FieldKind::Json,
    }
}

/// Every command with its fields, in the enum's order.
pub fn all() -> Vec<CommandInfo> {
    let root = serde_json::to_value(schema_for!(Command)).expect("schema is JSON");
    let variants = root["oneOf"].as_array().cloned().unwrap_or_default();
    variants
        .iter()
        .filter_map(|v| {
            let name = v["properties"]["type"]["const"].as_str()?.to_owned();
            let required: Vec<&str> = v["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let fields = v["properties"]
                .as_object()?
                .iter()
                .filter(|(k, _)| *k != "type")
                .map(|(k, s)| Field {
                    name: k.clone(),
                    kind: kind_of(s),
                    required: required.contains(&k.as_str()),
                })
                .collect();
            Some(CommandInfo {
                name,
                description: v["description"].as_str().unwrap_or_default().to_owned(),
                fields,
            })
        })
        .collect()
}

/// Builds a command from the text typed for each field (same order as
/// `info.fields`). An empty optional field is left out; the result is checked
/// by deserializing into `Command`, so a wrong type is an error message.
pub fn build(info: &CommandInfo, inputs: &[String]) -> Result<Command, String> {
    let mut object = Map::new();
    object.insert("type".into(), json!(info.name));
    for (field, text) in info.fields.iter().zip(inputs) {
        let text = text.trim();
        if text.is_empty() {
            if field.required {
                return Err(format!("{}: required", field.name));
            }
            continue;
        }
        let value = match field.kind {
            FieldKind::Text => json!(text),
            FieldKind::Number => json!(
                text.parse::<f64>()
                    .map_err(|_| format!("{}: not a number", field.name))?
            ),
            FieldKind::Bool => json!(
                text.parse::<bool>()
                    .map_err(|_| format!("{}: true or false", field.name))?
            ),
            FieldKind::Json => {
                serde_json::from_str(text).map_err(|e| format!("{}: {e}", field.name))?
            }
        };
        object.insert(field.name.clone(), value);
    }
    serde_json::from_value(Value::Object(object)).map_err(|e| e.to_string())
}

/// Commands whose name or description contains `query` (case-insensitive).
pub fn search<'a>(list: &'a [CommandInfo], query: &str) -> Vec<&'a CommandInfo> {
    let q = query.trim().to_lowercase();
    list.iter()
        .filter(|c| {
            q.is_empty()
                || c.name.contains(&q)
                || c.name.replace('_', " ").contains(&q)
                || c.description.to_lowercase().contains(&q)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tsukumoe_core::command::{ElementRef, MotionTarget, RotationBase};
    use tsukumoe_core::rig::GlueNode;

    /// Adding a variant to `Command` makes this match fail to compile; add it
    /// here and the palette test below then checks the schema lists it.
    fn tag(c: &Command) -> &'static str {
        match c {
            Command::AddParameter { .. } => "add_parameter",
            Command::RemoveParameter { .. } => "remove_parameter",
            Command::SetParameterRange { .. } => "set_parameter_range",
            Command::AddPart { .. } => "add_part",
            Command::RemovePart { .. } => "remove_part",
            Command::SetPartOpacity { .. } => "set_part_opacity",
            Command::SetPartVisible { .. } => "set_part_visible",
            Command::AddMesh { .. } => "add_mesh",
            Command::RemoveMesh { .. } => "remove_mesh",
            Command::SetMeshPositions { .. } => "set_mesh_positions",
            Command::SetMeshGeometry { .. } => "set_mesh_geometry",
            Command::AddWarpDeformer { .. } => "add_warp_deformer",
            Command::AddRotationDeformer { .. } => "add_rotation_deformer",
            Command::RemoveDeformer { .. } => "remove_deformer",
            Command::SetDeformerParent { .. } => "set_deformer_parent",
            Command::SetMeshParent { .. } => "set_mesh_parent",
            Command::SetWarpBasePoints { .. } => "set_warp_base_points",
            Command::ClearWarpRestPoints { .. } => "clear_warp_rest_points",
            Command::SetWarpBezier { .. } => "set_warp_bezier",
            Command::SetWarpGridSize { .. } => "set_warp_grid_size",
            Command::RenameParameter { .. } => "rename_parameter",
            Command::SetParameterRepeat { .. } => "set_parameter_repeat",
            Command::SetParameterGroup { .. } => "set_parameter_group",
            Command::MoveParameter { .. } => "move_parameter",
            Command::MoveParameterKeyforms { .. } => "move_parameter_keyforms",
            Command::BindParameter { .. } => "bind_parameter",
            Command::UnbindParameter { .. } => "unbind_parameter",
            Command::AddParameterKey { .. } => "add_parameter_key",
            Command::SetAxisOrder { .. } => "set_axis_order",
            Command::RemoveParameterKey { .. } => "remove_parameter_key",
            Command::SetParameterKeys { .. } => "set_parameter_keys",
            Command::SetMeshKeyform { .. } => "set_mesh_keyform",
            Command::SetMeshKeyformColors { .. } => "set_mesh_keyform_colors",
            Command::SetMeshColors { .. } => "set_mesh_colors",
            Command::SetWarpKeyform { .. } => "set_warp_keyform",
            Command::SetRotationKeyform { .. } => "set_rotation_keyform",
            Command::SetRotationBase { .. } => "set_rotation_base",
            Command::SetGlueKeyform { .. } => "set_glue_keyform",
            Command::AddGlue { .. } => "add_glue",
            Command::RemoveGlue { .. } => "remove_glue",
            Command::SetGlueIntensity { .. } => "set_glue_intensity",
            Command::SetGlueNodes { .. } => "set_glue_nodes",
            Command::RenamePart { .. } => "rename_part",
            Command::RenameMesh { .. } => "rename_mesh",
            Command::RenameWarp { .. } => "rename_warp",
            Command::RenameRotation { .. } => "rename_rotation",
            Command::RenameGlue { .. } => "rename_glue",
            Command::SetMeshPart { .. } => "set_mesh_part",
            Command::SetDeformerPart { .. } => "set_deformer_part",
            Command::SetPartParent { .. } => "set_part_parent",
            Command::SetMeshTexture { .. } => "set_mesh_texture",
            Command::SetMeshBlendMode { .. } => "set_mesh_blend_mode",
            Command::SetMeshOpacity { .. } => "set_mesh_opacity",
            Command::SetMeshDrawOrder { .. } => "set_mesh_draw_order",
            Command::SetMeshUvs { .. } => "set_mesh_uvs",
            Command::SetMeshMasks { .. } => "set_mesh_masks",
            Command::SetMeshVisible { .. } => "set_mesh_visible",
            Command::Batch { .. } => "batch",
            Command::AddMotion { .. } => "add_motion",
            Command::RemoveMotion { .. } => "remove_motion",
            Command::RenameMotion { .. } => "rename_motion",
            Command::SetMotionTiming { .. } => "set_motion_timing",
            Command::AddMotionCurve { .. } => "add_motion_curve",
            Command::RemoveMotionCurve { .. } => "remove_motion_curve",
            Command::SetMotionCurveFade { .. } => "set_motion_curve_fade",
            Command::SetMotionCurve { .. } => "set_motion_curve",
            Command::AddExpression { .. } => "add_expression",
            Command::RemoveExpression { .. } => "remove_expression",
            Command::RenameExpression { .. } => "rename_expression",
            Command::SetExpressionFade { .. } => "set_expression_fade",
            Command::SetExpressionParameter { .. } => "set_expression_parameter",
            Command::RemoveExpressionParameter { .. } => "remove_expression_parameter",
            Command::AddPendulum { .. } => "add_pendulum",
            Command::RemovePendulum { .. } => "remove_pendulum",
            Command::RenamePendulum { .. } => "rename_pendulum",
            Command::SetPendulum { .. } => "set_pendulum",
            Command::AddPhysicsChain { .. } => "add_physics_chain",
            Command::RemovePhysicsChain { .. } => "remove_physics_chain",
            Command::RenamePhysicsChain { .. } => "rename_physics_chain",
            Command::SetPhysicsChain { .. } => "set_physics_chain",
            Command::AddBone { .. } => "add_bone",
            Command::RemoveBone { .. } => "remove_bone",
            Command::RenameBone { .. } => "rename_bone",
            Command::SetBoneParent { .. } => "set_bone_parent",
            Command::SetBoneBase { .. } => "set_bone_base",
            Command::SetBoneKeyform { .. } => "set_bone_keyform",
            Command::SetMeshInfluences { .. } => "set_mesh_influences",
            Command::SetModelInfo { .. } => "set_model_info",
            Command::AddHitArea { .. } => "add_hit_area",
            Command::RemoveHitArea { .. } => "remove_hit_area",
            Command::RenameHitArea { .. } => "rename_hit_area",
            Command::SetHitAreaMesh { .. } => "set_hit_area_mesh",
            Command::SetStandardParameter { .. } => "set_standard_parameter",
            Command::SetMeshDoubleSided { .. } => "set_mesh_double_sided",
            Command::SetParameterDisplayName { .. } => "set_parameter_display_name",
            Command::SetRotationOpacity { .. } => "set_rotation_opacity",
            Command::AddDriver { .. } => "add_driver",
            Command::SetDriverExpression { .. } => "set_driver_expression",
            Command::RemoveDriver { .. } => "remove_driver",
            Command::AddBlendShape { .. } => "add_blend_shape",
            Command::SetBlendShape { .. } => "set_blend_shape",
            Command::RemoveBlendShape { .. } => "remove_blend_shape",
            Command::SetPose { .. } => "set_pose",
        }
    }

    #[test]
    fn every_command_variant_is_in_the_list() {
        let samples = [
            Command::AddParameter {
                name: String::new(),
                min: 0.0,
                max: 0.0,
                default: 0.0,
                repeat: false,
            },
            Command::RemoveParameter {
                name: String::new(),
            },
            Command::SetParameterRange {
                name: String::new(),
                min: 0.0,
                max: 0.0,
                default: 0.0,
            },
            Command::AddPart {
                name: String::new(),
                parent: None,
            },
            Command::RemovePart {
                name: String::new(),
            },
            Command::SetPartOpacity {
                name: String::new(),
                opacity: 0.0,
            },
            Command::SetPartVisible {
                name: String::new(),
                visible: true,
            },
            Command::AddMesh {
                name: String::new(),
                part: String::new(),
                positions: vec![],
                uvs: vec![],
                indices: vec![],
            },
            Command::RemoveMesh {
                name: String::new(),
            },
            Command::SetMeshPositions {
                name: String::new(),
                positions: vec![],
            },
            Command::AddGlue {
                name: "Seam".into(),
                mesh_a: "Skin".into(),
                mesh_b: "Clip".into(),
                nodes: vec![GlueNode {
                    index_a: 0,
                    index_b: 1,
                    weight: 0.5,
                }],
                intensity: 1.0,
            },
            Command::RemoveGlue {
                name: "Seam".into(),
            },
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
            Command::AddWarpDeformer {
                name: "FaceWarp".into(),
                part: "Face".into(),
                parent: None,
                rows: 1,
                columns: 1,
                base_points: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            },
            Command::AddRotationDeformer {
                name: "HeadRotation".into(),
                part: "Face".into(),
                parent: Some("FaceWarp".into()),
                base: tsukumoe_core::command::RotationBase {
                    origin: [0.0, 0.0],
                    angle_degrees: 0.0,
                    scale: 1.0,
                    reflect_x: false,
                    reflect_y: false,
                },
            },
            Command::RemoveDeformer {
                name: "HeadRotation".into(),
            },
            Command::SetDeformerParent {
                name: "HeadRotation".into(),
                parent: Some("FaceWarp".into()),
            },
            Command::SetMeshParent {
                name: "Skin".into(),
                parent: Some("FaceWarp".into()),
            },
            Command::SetWarpBasePoints {
                name: "FaceWarp".into(),
                points: vec![[0.0, 0.0], [2.0, 0.0], [0.0, 2.0], [2.0, 2.0]],
            },
            Command::ClearWarpRestPoints {
                name: "FaceWarp".into(),
            },
            Command::SetWarpBezier {
                name: "FaceWarp".into(),
                bezier: false,
            },
            Command::SetWarpGridSize {
                name: "FaceWarp".into(),
                rows: 3,
                columns: 3,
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
            Command::MoveParameterKeyforms {
                from: "ParamAngleX".into(),
                to: "ParamAngleY".into(),
            },
            Command::BindParameter {
                parameter: "ParamAngleX".into(),
                elements: vec![
                    ElementRef::Mesh {
                        name: "Skin".into(),
                    },
                    ElementRef::Deformer {
                        name: "FaceWarp".into(),
                    },
                ],
            },
            Command::AddParameterKey {
                parameter: "ParamAngleX".into(),
                value: 10.0,
                element: ElementRef::Mesh {
                    name: "Skin".into(),
                },
            },
            Command::RemoveParameterKey {
                parameter: "ParamAngleX".into(),
                value: 10.0,
                element: ElementRef::Mesh {
                    name: "Skin".into(),
                },
            },
            Command::SetParameterKeys {
                parameter: "ParamAngleX".into(),
                element: ElementRef::Mesh {
                    name: "Skin".into(),
                },
                keys: vec![-30.0, 0.0, 30.0],
            },
            Command::SetAxisOrder {
                element: ElementRef::Mesh {
                    name: "Skin".into(),
                },
                parameters: vec!["ParamAngleY".into(), "ParamAngleX".into()],
            },
            Command::UnbindParameter {
                parameter: "ParamAngleX".into(),
                elements: vec![ElementRef::Mesh {
                    name: "Skin".into(),
                }],
            },
            Command::RenameParameter {
                name: "ParamAngleX".into(),
                new_name: "AngleX".into(),
            },
            Command::SetMeshKeyform {
                name: "Skin".into(),
                key: vec![1],
                positions: vec![[0.0, 0.0], [2.0, 0.0], [0.0, 2.0]],
                opacity: 1.0,
                draw_order: 500.0,
            },
            Command::SetWarpKeyform {
                name: "FaceWarp".into(),
                key: vec![1],
                points: vec![[0.0, 0.0], [2.0, 0.0], [0.0, 2.0], [2.0, 2.0]],
                opacity: 1.0,
            },
            Command::SetGlueKeyform {
                name: "Seam".into(),
                key: vec![2],
                intensity: 0.5,
            },
            Command::SetRotationKeyform {
                name: "HeadRotation".into(),
                key: vec![1],
                base: RotationBase {
                    origin: [0.0, 0.0],
                    angle_degrees: 15.0,
                    scale: 1.0,
                    reflect_x: false,
                    reflect_y: false,
                },
                opacity: 1.0,
            },
            Command::SetRotationBase {
                name: "HeadRotation".into(),
                base: tsukumoe_core::command::RotationBase {
                    origin: [0.0, 0.0],
                    angle_degrees: 15.0,
                    scale: 1.0,
                    reflect_x: false,
                    reflect_y: false,
                },
            },
            Command::RenamePart {
                name: "Face".into(),
                new_name: "Head".into(),
            },
            Command::RenameMesh {
                name: "Skin".into(),
                new_name: "Scalp".into(),
            },
            Command::RenameWarp {
                name: "FaceWarp".into(),
                new_name: "HeadWarp".into(),
            },
            Command::RenameRotation {
                name: "HeadRotation".into(),
                new_name: "Turn".into(),
            },
            Command::RenameGlue {
                name: "Seam".into(),
                new_name: "Stitch".into(),
            },
            Command::SetMeshPart {
                name: "Skin".into(),
                part: "Head".into(),
            },
            Command::SetDeformerPart {
                name: "FaceWarp".into(),
                part: "Head".into(),
            },
            Command::SetPartParent {
                name: "Face".into(),
                parent: Some("Body".into()),
            },
            Command::SetMeshGeometry {
                name: String::new(),
                positions: vec![],
                uvs: vec![],
                indices: vec![],
            },
            Command::SetMeshTexture {
                name: String::new(),
                texture: 0,
            },
            Command::SetMeshBlendMode {
                name: String::new(),
                blend_mode: tsukumoe_core::rig::BlendMode::Normal,
            },
            Command::SetMeshColors {
                name: String::new(),
                multiply_color: [1.0; 3],
                screen_color: [0.0; 3],
            },
            Command::SetMeshKeyformColors {
                name: String::new(),
                key: vec![],
                multiply_color: [1.0; 3],
                screen_color: [0.0; 3],
            },
            Command::SetMeshOpacity {
                name: String::new(),
                opacity: 0.0,
            },
            Command::SetMeshDrawOrder {
                name: String::new(),
                draw_order: 0.0,
            },
            Command::SetMeshUvs {
                name: String::new(),
                uvs: vec![],
            },
            Command::SetMeshMasks {
                name: String::new(),
                masks: vec![],
                inverted: false,
            },
            Command::SetMeshVisible {
                name: String::new(),
                visible: true,
            },
            Command::AddMotion {
                name: String::new(),
                duration: 1.0,
                fps: 30.0,
                looped: false,
            },
            Command::RemoveMotion {
                name: String::new(),
            },
            Command::RenameMotion {
                name: String::new(),
                new_name: String::new(),
            },
            Command::SetMotionTiming {
                name: String::new(),
                duration: 1.0,
                fps: 30.0,
                looped: false,
                fade_in: 0.0,
                fade_out: 0.0,
            },
            Command::AddMotionCurve {
                motion: String::new(),
                target: MotionTarget::Parameter {
                    name: String::new(),
                },
            },
            Command::RemoveMotionCurve {
                motion: String::new(),
                curve: 0,
            },
            Command::SetMotionCurveFade {
                motion: String::new(),
                curve: 0,
                fade_in: None,
                fade_out: None,
            },
            Command::SetMotionCurve {
                motion: String::new(),
                curve: 0,
                start: [0.0, 0.0],
                segments: vec![],
            },
            Command::AddExpression {
                name: String::new(),
                fade_in: 0.0,
                fade_out: 0.0,
            },
            Command::RemoveExpression {
                name: String::new(),
            },
            Command::RenameExpression {
                name: String::new(),
                new_name: String::new(),
            },
            Command::SetExpressionFade {
                name: String::new(),
                fade_in: 0.0,
                fade_out: 0.0,
            },
            Command::SetExpressionParameter {
                expression: String::new(),
                parameter: String::new(),
                blend: tsukumoe_core::playback::ExpressionBlend::Add,
                value: 0.0,
            },
            Command::RemoveExpressionParameter {
                expression: String::new(),
                parameter: String::new(),
            },
            Command::AddPendulum {
                name: String::new(),
            },
            Command::RemovePendulum {
                name: String::new(),
            },
            Command::RenamePendulum {
                name: String::new(),
                new_name: String::new(),
            },
            Command::SetPendulum {
                name: String::new(),
                inputs: vec![],
                outputs: vec![],
                particles: vec![],
                position_range: tsukumoe_core::physics::Range {
                    min: 0.0,
                    max: 0.0,
                    default: 0.0,
                },
                angle_range: tsukumoe_core::physics::Range {
                    min: 0.0,
                    max: 0.0,
                    default: 0.0,
                },
            },
            Command::AddPhysicsChain {
                name: String::new(),
            },
            Command::RemovePhysicsChain {
                name: String::new(),
            },
            Command::RenamePhysicsChain {
                name: String::new(),
                new_name: String::new(),
            },
            Command::SetPhysicsChain {
                name: String::new(),
                joints: vec![],
                gravity: [0.0, 0.0],
                wind: [0.0, 0.0],
                inputs: vec![],
                outputs: vec![],
            },
            Command::AddBone {
                name: String::new(),
                parent: None,
                base: tsukumoe_core::command::BoneBase {
                    translation: [0.0, 0.0],
                    rotation_degrees: 0.0,
                    scale: [1.0, 1.0],
                },
            },
            Command::RemoveBone {
                name: String::new(),
            },
            Command::RenameBone {
                name: String::new(),
                new_name: String::new(),
            },
            Command::SetBoneParent {
                name: String::new(),
                parent: None,
            },
            Command::SetBoneBase {
                name: String::new(),
                base: tsukumoe_core::command::BoneBase {
                    translation: [0.0, 0.0],
                    rotation_degrees: 0.0,
                    scale: [1.0, 1.0],
                },
            },
            Command::SetBoneKeyform {
                name: String::new(),
                key: vec![],
                base: tsukumoe_core::command::BoneBase {
                    translation: [0.0, 0.0],
                    rotation_degrees: 0.0,
                    scale: [1.0, 1.0],
                },
            },
            Command::SetMeshInfluences {
                name: String::new(),
                influences: vec![],
            },
            Command::SetModelInfo {
                title: String::new(),
                author: String::new(),
                license: String::new(),
                notes: String::new(),
            },
            Command::AddHitArea {
                name: String::new(),
                mesh: String::new(),
            },
            Command::RemoveHitArea {
                name: String::new(),
            },
            Command::RenameHitArea {
                name: String::new(),
                new_name: String::new(),
            },
            Command::SetHitAreaMesh {
                name: String::new(),
                mesh: String::new(),
            },
            Command::SetStandardParameter {
                role: tsukumoe_core::settings::StandardRole::AngleX,
                parameter: None,
            },
            Command::SetMeshDoubleSided {
                name: String::new(),
                double_sided: true,
            },
            Command::SetParameterDisplayName {
                name: String::new(),
                display_name: String::new(),
            },
            Command::SetRotationOpacity {
                name: String::new(),
                opacity: 1.0,
            },
            Command::AddDriver {
                name: String::new(),
                output: String::new(),
                expression: String::new(),
            },
            Command::SetDriverExpression {
                name: String::new(),
                expression: String::new(),
            },
            Command::RemoveDriver {
                name: String::new(),
            },
            Command::AddBlendShape {
                name: String::new(),
                target: ElementRef::Mesh {
                    name: String::new(),
                },
                parameter: String::new(),
                keys: vec![0.0, 1.0],
                weights: vec![0.0, 1.0],
                deltas: vec![],
            },
            Command::SetBlendShape {
                name: String::new(),
                keys: vec![0.0, 1.0],
                weights: vec![0.0, 1.0],
                deltas: vec![],
            },
            Command::RemoveBlendShape {
                name: String::new(),
            },
            Command::SetPose { pose: None },
            Command::Batch { commands: vec![] },
        ];
        let listed: Vec<String> = all().into_iter().map(|c| c.name).collect();
        let mut expected: Vec<&str> = samples.iter().map(tag).collect();
        expected.sort_unstable();
        let mut got: Vec<&str> = listed.iter().map(String::as_str).collect();
        got.sort_unstable();
        assert_eq!(got, expected);
        // the sample tags are what serde names them
        for s in &samples {
            assert_eq!(serde_json::to_value(s).unwrap()["type"], tag(s));
        }
    }

    #[test]
    fn fields_get_kinds_and_required_flags() {
        let list = all();
        let add = list.iter().find(|c| c.name == "add_parameter").unwrap();
        let f = |n: &str| add.fields.iter().find(|f| f.name == n).unwrap();
        assert_eq!(
            (f("name").kind, f("name").required),
            (FieldKind::Text, true)
        );
        assert_eq!(f("min").kind, FieldKind::Number);
        assert_eq!(
            (f("repeat").kind, f("repeat").required),
            (FieldKind::Bool, false)
        );
        let part = list.iter().find(|c| c.name == "add_part").unwrap();
        let parent = part.fields.iter().find(|f| f.name == "parent").unwrap();
        assert_eq!((parent.kind, parent.required), (FieldKind::Text, false));
        let batch = list.iter().find(|c| c.name == "batch").unwrap();
        assert_eq!(batch.fields[0].kind, FieldKind::Json);
    }

    #[test]
    fn forms_build_commands_and_report_bad_input() {
        let list = all();
        let info = list.iter().find(|c| c.name == "add_parameter").unwrap();
        let text = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let names: Vec<&str> = info.fields.iter().map(|f| f.name.as_str()).collect();
        let mut inputs = vec![String::new(); names.len()];
        let set = |inputs: &mut Vec<String>, n: &str, v: &str| {
            inputs[names.iter().position(|x| *x == n).unwrap()] = v.to_owned();
        };
        assert!(build(info, &inputs).unwrap_err().contains("required"));
        set(&mut inputs, "name", "P");
        for (n, v) in [("min", "-1"), ("max", "1"), ("default", "0")] {
            set(&mut inputs, n, v);
        }
        assert_eq!(
            build(info, &inputs).unwrap(),
            Command::AddParameter {
                name: "P".into(),
                min: -1.0,
                max: 1.0,
                default: 0.0,
                repeat: false
            }
        );
        set(&mut inputs, "max", "x");
        assert!(build(info, &inputs).unwrap_err().contains("not a number"));
        let batch = list.iter().find(|c| c.name == "batch").unwrap();
        let ok = build(batch, &text(&[r#"[{"type":"add_part","name":"A"}]"#])).unwrap();
        assert!(matches!(ok, Command::Batch { commands } if commands.len() == 1));
        assert!(build(batch, &text(&["[1]"])).is_err());
    }

    #[test]
    fn search_matches_names_and_descriptions() {
        let list = all();
        assert_eq!(search(&list, "").len(), list.len());
        assert!(
            search(&list, "add part")
                .iter()
                .any(|c| c.name == "add_part")
        );
        assert!(
            search(&list, "OPACITY")
                .iter()
                .any(|c| c.name == "set_part_opacity")
        );
        assert!(search(&list, "zzzz").is_empty());
    }
}
