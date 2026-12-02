// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! `tsukumoe mcp <project>`: a minimal MCP server over stdio (newline
//! delimited JSON-RPC 2.0: `initialize`, `ping`, `tools/list`, `tools/call`).
//! Standard output carries only JSON-RPC; logs go to standard error.

use std::io::{self, BufRead, Read, Write};

use serde_json::{Value, json};
use tsukumoe_core::command::Command;
use tsukumoe_core::model::Model;
use tsukumoe_format::Project;

use crate::commands::{command_tools_cached, is_command_tool, session_tools};
use crate::store;

pub const PROTOCOL_VERSION: &str = "2025-06-18";
/// A longer message is rejected.
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// One project open in memory.
pub struct Session {
    path: String,
    project: Project,
    model: Model,
}

impl Session {
    pub fn open(path: &str) -> Result<Self, String> {
        let (project, model) = store::open(path)?;
        Ok(Self {
            path: path.to_owned(),
            project,
            model,
        })
    }

    pub fn model(&self) -> &Model {
        &self.model
    }

    /// The response to one message line; `None` for a notification.
    pub fn handle(&mut self, line: &[u8]) -> Option<Value> {
        let Ok(text) = std::str::from_utf8(line) else {
            return Some(error(Value::Null, PARSE_ERROR, "message is not UTF-8"));
        };
        let message: Value = match serde_json::from_str(text) {
            Ok(m) => m,
            Err(e) => return Some(error(Value::Null, PARSE_ERROR, &e.to_string())),
        };
        let Some(object) = message.as_object() else {
            return Some(error(
                Value::Null,
                INVALID_REQUEST,
                "expected a JSON object",
            ));
        };
        if let Some(ver) = object.get("jsonrpc")
            && ver.as_str() != Some("2.0")
        {
            return Some(error(
                object.get("id").cloned().unwrap_or(Value::Null),
                INVALID_REQUEST,
                "jsonrpc must be \"2.0\"",
            ));
        }
        let Some(method) = object.get("method").and_then(Value::as_str) else {
            // A response to something we never asked: ignore it.
            return object
                .contains_key("method")
                .then(|| error(Value::Null, INVALID_REQUEST, "method must be a string"));
        };
        let id = object.get("id")?;
        if !(id.is_string() || id.is_number()) {
            return Some(error(
                Value::Null,
                INVALID_REQUEST,
                "id must be a string or number",
            ));
        }
        let params = object.get("params").unwrap_or(&Value::Null);
        let result = match method {
            "initialize" => Ok(json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "tsukumoe", "version": env!("CARGO_PKG_VERSION") },
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({
                "tools": command_tools_cached()
                    .iter()
                    .cloned()
                    .chain(session_tools())
                    .collect::<Vec<_>>(),
            })),
            "tools/call" => self.call(params),
            other => Err((METHOD_NOT_FOUND, format!("unknown method {other:?}"))),
        };
        Some(match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err((code, message)) => error(id.clone(), code, &message),
        })
    }

    fn call(&mut self, params: &Value) -> Result<Value, (i64, String)> {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return Err((INVALID_PARAMS, "params.name is required".into()));
        };
        let arguments = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(a @ Value::Object(_)) => a.clone(),
            Some(_) => return Err((INVALID_PARAMS, "arguments must be an object".into())),
        };
        let outcome = if is_command_tool(name) {
            self.command(name, arguments)
        } else {
            match name {
                "undo" => flag(self.model.undo(), "nothing to undo"),
                "redo" => flag(self.model.redo(), "nothing to redo"),
                "validate" => {
                    let errors: Vec<String> = self
                        .model
                        .validate()
                        .iter()
                        .map(|e| format!("{e:?}"))
                        .collect();
                    Ok(json!({ "ok": errors.is_empty(), "errors": errors }).to_string())
                }
                "get_model" => Ok(self.summary().to_string()),
                "inspect_element" => self.inspect_element(&arguments).map(|v| v.to_string()),
                "save" => store::save(&self.path, &mut self.project, &self.model)
                    .map(|()| "saved".to_owned()),
                _ => return Err((INVALID_PARAMS, format!("unknown tool {name:?}"))),
            }
        };
        let (text, is_error) = match outcome {
            Ok(text) => (text, false),
            Err(text) => (text, true),
        };
        Ok(json!({ "content": [{ "type": "text", "text": text }], "isError": is_error }))
    }

    fn command(&mut self, name: &str, mut arguments: Value) -> Result<String, String> {
        arguments["type"] = name.into();
        let command: Command = serde_json::from_value(arguments).map_err(|e| e.to_string())?;
        self.model.apply(command).map_err(|e| e.to_string())?;
        Ok("applied".into())
    }

    fn summary(&self) -> Value {
        let m = &self.model;
        let names = |t: Vec<&str>| json!({ "count": t.len(), "names": t });
        let textures: Vec<&str> = self
            .project
            .files
            .keys()
            .filter(|k| k.starts_with("textures/") && k.ends_with(".png"))
            .map(String::as_str)
            .collect();
        let physics_names: Vec<&str> = m
            .physics()
            .pendulums
            .iter()
            .map(|p| p.name.as_str())
            .chain(m.physics().chains.iter().map(|c| c.name.as_str()))
            .collect();
        let hit_areas: Vec<&str> = m
            .settings()
            .hit_areas
            .iter()
            .map(|h| h.name.as_str())
            .collect();
        json!({
            "parameters": names(m.parameters().iter().map(|(_, n, _)| n).collect()),
            "parts": names(m.parts().iter().map(|(_, n, _)| n).collect()),
            "meshes": names(m.meshes().iter().map(|(_, n, _)| n).collect()),
            "warps": names(m.warps().iter().map(|(_, n, _)| n).collect()),
            "rotations": names(m.rotations().iter().map(|(_, n, _)| n).collect()),
            "bones": names(m.bones().iter().map(|(_, n, _)| n).collect()),
            "glues": names(m.glues().iter().map(|(_, n, _)| n).collect()),
            "blend_shapes": names(m.blend_shapes().iter().map(|(_, n, _)| n).collect()),
            "drivers": names(m.drivers().iter().map(|(_, n, _)| n).collect()),
            "physics": names(physics_names),
            "motions": names(m.motions().iter().map(|(_, n, _)| n).collect()),
            "expressions": names(m.expressions().iter().map(|(_, n, _)| n).collect()),
            "has_pose": m.pose().is_some(),
            "hit_areas": names(hit_areas),
            "standard_parameters": m.settings().standard.len(),
            "textures": names(textures),
            "can_undo": m.history().can_undo(),
            "can_redo": m.history().can_redo(),
        })
    }

    fn inspect_element(&self, args: &Value) -> Result<Value, String> {
        let kind = args
            .get("kind")
            .and_then(Value::as_str)
            .ok_or("kind is required")?;
        let name = args
            .get("name")
            .and_then(Value::as_str)
            .ok_or("name is required")?;
        let m = &self.model;
        match kind {
            "parameter" => {
                let id = m
                    .parameters()
                    .find(name)
                    .ok_or_else(|| format!("no parameter {name:?}"))?;
                let p = m.parameters().get(id).expect("found");
                Ok(json!({
                    "name": name,
                    "min": p.min,
                    "max": p.max,
                    "default": p.default,
                    "repeat": p.repeat,
                    "group": p.group,
                }))
            }
            "part" => {
                let id = m
                    .parts()
                    .find(name)
                    .ok_or_else(|| format!("no part {name:?}"))?;
                let p = m.parts().get(id).expect("found");
                Ok(json!({
                    "name": name,
                    "parent": p.parent.and_then(|pid| m.parts().name(pid)),
                    "opacity": p.opacity,
                    "visible": p.visible,
                }))
            }
            "mesh" => {
                let id = m
                    .meshes()
                    .find(name)
                    .ok_or_else(|| format!("no mesh {name:?}"))?;
                let mesh = m.meshes().get(id).expect("found");
                let masks: Vec<&str> = mesh
                    .masks
                    .iter()
                    .filter_map(|&mid| m.meshes().name(mid))
                    .collect();
                Ok(json!({
                    "name": name,
                    "part": m.parts().name(mesh.part),
                    "vertices": mesh.positions.len(),
                    "triangles": mesh.indices.len() / 3,
                    "texture": mesh.texture,
                    "opacity": mesh.opacity,
                    "draw_order": mesh.draw_order,
                    "visible": mesh.visible,
                    "double_sided": mesh.double_sided,
                    "blend_mode": format!("{:?}", mesh.blend_mode),
                    "masks": masks,
                    "mask_inverted": mesh.mask_inverted,
                    "has_keyforms": mesh.keyforms.is_some(),
                }))
            }
            "warp" => {
                let id = m
                    .warps()
                    .find(name)
                    .ok_or_else(|| format!("no warp {name:?}"))?;
                let w = m.warps().get(id).expect("found");
                Ok(json!({
                    "name": name,
                    "part": m.parts().name(w.part),
                    "rows": w.rows,
                    "columns": w.columns,
                    "bezier": w.bezier,
                    "points": w.base_points.len(),
                    "has_keyforms": w.keyforms.is_some(),
                }))
            }
            "rotation" => {
                let id = m
                    .rotations()
                    .find(name)
                    .ok_or_else(|| format!("no rotation {name:?}"))?;
                let r = m.rotations().get(id).expect("found");
                Ok(json!({
                    "name": name,
                    "part": m.parts().name(r.part),
                    "origin": r.base.origin,
                    "angle_degrees": r.base.angle_degrees,
                    "scale": r.base.scale,
                    "opacity": r.base.opacity,
                    "reflect_x": r.base.reflect_x,
                    "reflect_y": r.base.reflect_y,
                    "has_keyforms": r.keyforms.is_some(),
                }))
            }
            "bone" => {
                let id = m
                    .bones()
                    .find(name)
                    .ok_or_else(|| format!("no bone {name:?}"))?;
                let b = m.bones().get(id).expect("found");
                Ok(json!({
                    "name": name,
                    "parent": b.parent.and_then(|pid| m.bones().name(pid)),
                    "translation": b.base.translation,
                    "rotation_degrees": b.base.rotation_degrees,
                    "scale": b.base.scale,
                    "has_keyforms": b.keyforms.is_some(),
                }))
            }
            "glue" => {
                let id = m
                    .glues()
                    .find(name)
                    .ok_or_else(|| format!("no glue {name:?}"))?;
                let g = m.glues().get(id).expect("found");
                Ok(json!({
                    "name": name,
                    "mesh_a": m.meshes().name(g.mesh_a),
                    "mesh_b": m.meshes().name(g.mesh_b),
                    "intensity": g.intensity,
                    "nodes": g.nodes.len(),
                    "has_keyforms": g.keyforms.is_some(),
                }))
            }
            "motion" => {
                let id = m
                    .motions()
                    .find(name)
                    .ok_or_else(|| format!("no motion {name:?}"))?;
                let mo = m.motions().get(id).expect("found");
                Ok(json!({
                    "name": name,
                    "duration": mo.duration,
                    "fps": mo.fps,
                    "looped": mo.looped,
                    "fade_in": mo.fade_in,
                    "fade_out": mo.fade_out,
                    "curves": mo.curves.len(),
                }))
            }
            "expression" => {
                let id = m
                    .expressions()
                    .find(name)
                    .ok_or_else(|| format!("no expression {name:?}"))?;
                let ex = m.expressions().get(id).expect("found");
                Ok(json!({
                    "name": name,
                    "fade_in": ex.fade_in,
                    "fade_out": ex.fade_out,
                    "parameters": ex.parameters.len(),
                }))
            }
            "driver" => {
                let id = m
                    .drivers()
                    .find(name)
                    .ok_or_else(|| format!("no driver {name:?}"))?;
                let d = m.drivers().get(id).expect("found");
                Ok(json!({
                    "name": name,
                    "output": m.parameters().name(d.output),
                    "expression": d.expression,
                }))
            }
            other => Err(format!("unknown element kind {other:?}")),
        }
    }
}

fn flag(done: bool, otherwise: &str) -> Result<String, String> {
    if done {
        Ok("done".into())
    } else {
        Err(otherwise.into())
    }
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Serves `input` until it ends. An oversized or malformed line gets an
/// error response and the server keeps going.
pub fn serve(
    mut input: impl BufRead,
    mut output: impl Write,
    session: &mut Session,
) -> io::Result<()> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = (&mut input)
            .take(MAX_MESSAGE_BYTES as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if read == 0 {
            return Ok(());
        }
        let ended_with_newline = line.ends_with(b"\n");
        let payload_len = if ended_with_newline {
            line.len() - 1
        } else {
            line.len()
        };
        let response = if payload_len > MAX_MESSAGE_BYTES
            || (!ended_with_newline && line.len() > MAX_MESSAGE_BYTES)
        {
            // Only drain the remainder of the current line when we have not
            // already consumed its terminating newline; otherwise draining
            // would swallow the next JSON-RPC request!
            if !ended_with_newline {
                loop {
                    let chunk = input.fill_buf()?;
                    let Some(end) = chunk.iter().position(|&b| b == b'\n') else {
                        let n = chunk.len();
                        if n == 0 {
                            break;
                        }
                        input.consume(n);
                        continue;
                    };
                    input.consume(end + 1);
                    break;
                }
            }
            Some(error(Value::Null, INVALID_REQUEST, "message is too large"))
        } else if line.iter().all(u8::is_ascii_whitespace) {
            None
        } else {
            session.handle(&line)
        };
        if let Some(response) = response {
            writeln!(output, "{response}")?;
            output.flush()?;
        }
    }
}
