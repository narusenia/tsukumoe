// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The playback side of the module: no graphics, so it also runs in Node.

use tsukumoe_core::rig::BlendMode;
use tsukumoe_core::tmod::{AlignedBuf, Tmod};
use tsukumoe_runtime::{
    AutoConfig, BlinkConfig, BreathConfig, MAX_LAYERS, Priority, Runtime, StandardRole,
};
use wasm_bindgen::prelude::*;

use crate::err;

/// Numbers per mesh in the mesh table: texture, blend mode (0 normal, 1
/// additive, 2 multiply), double sided, vertex start, vertex count, index
/// start, index count, mask start, mask count, mask inverted, opacity, draw
/// order, multiply r g b, screen r g b, geometry changed, style changed.
const MESH_STRIDE: usize = 20;

/// A loaded `.tmod` with its playback state.
#[wasm_bindgen]
pub struct Model {
    pub(crate) runtime: Runtime<'static>,
    /// Embedded PNG files.
    pub(crate) pngs: Vec<Vec<u8>>,
    /// `MESH_STRIDE` numbers per mesh, refreshed lazily on `mesh_table_ptr()`.
    mesh_table: Vec<f32>,
    mesh_table_dirty: bool,
    /// Mask mesh indices of all meshes, back to back.
    masks: Vec<u32>,
    /// First mask of each mesh in `masks`.
    mask_starts: Vec<f32>,
}

#[wasm_bindgen]
impl Model {
    /// Loads a `.tmod` and evaluates the first frame.
    pub fn load(tmod: &[u8]) -> Result<Model, JsValue> {
        let buf = AlignedBuf::from_bytes(tmod);
        let parsed = Tmod::parse(&buf).map_err(err)?;
        let pngs: Vec<Vec<u8>> = (0..parsed.texture_count())
            .map(|i| parsed.texture(i).map(<[u8]>::to_vec))
            .collect::<Option<_>>()
            .ok_or_else(|| err("texture outside the data"))?;
        let runtime =
            Runtime::new(parsed.model.into_owned(), parsed.playback.into_owned()).map_err(err)?;
        let mut model = Model {
            runtime,
            pngs,
            mesh_table: Vec::new(),
            mesh_table_dirty: true,
            masks: Vec::new(),
            mask_starts: Vec::new(),
        };
        {
            let list = model.runtime.draw_list();
            model.mesh_table.resize(list.len() * MESH_STRIDE, 0.0);
            for i in 0..list.len() {
                let start = model.masks.len() as f32;
                model.mask_starts.push(start);
                let d = list.drawable(i);
                model.masks.extend_from_slice(d.masks);
                let row = &mut model.mesh_table[i * MESH_STRIDE..(i + 1) * MESH_STRIDE];
                row[0] = d.texture as f32;
                row[1] = match d.blend_mode {
                    BlendMode::Normal => 0.0,
                    BlendMode::Additive => 1.0,
                    BlendMode::Multiply => 2.0,
                };
                row[2] = f32::from(u8::from(d.double_sided));
                row[3] = d.vertex_start as f32;
                row[4] = (d.positions.len() / 2) as f32;
                row[5] = d.index_start as f32;
                row[6] = d.indices.len() as f32;
                row[7] = start;
                row[8] = d.masks.len() as f32;
                row[9] = f32::from(u8::from(d.mask_inverted));
            }
        }
        Ok(model)
    }

    pub fn parameter_count(&self) -> u32 {
        self.runtime.model().parameters.len() as u32
    }

    pub fn parameter_names(&self) -> Vec<String> {
        let m = self.runtime.model();
        (0..m.parameters.len())
            .map(|i| m.parameter_name(i).to_owned())
            .collect()
    }

    /// `[min, max, default]` of every parameter, back to back.
    pub fn parameter_ranges(&self) -> Vec<f32> {
        let m = self.runtime.model();
        m.parameters
            .iter()
            .flat_map(|p| [p.min, p.max, p.default])
            .collect()
    }

    /// `1` when parameter wraps around (`repeat`), `0` otherwise.
    pub fn parameter_repeats(&self) -> Vec<u8> {
        self.runtime
            .model()
            .parameters
            .iter()
            .map(|p| u8::from(p.repeat != 0))
            .collect()
    }

    /// Byte offset of `parameter_values` (`f32`, `parameter_count` entries).
    pub fn parameter_values_ptr(&self) -> usize {
        self.runtime.parameter_values().as_ptr() as usize
    }

    /// `[title, author, license, notes]`.
    pub fn model_info(&self) -> Vec<String> {
        let info = self.runtime.model_info();
        vec![
            info.title.to_owned(),
            info.author.to_owned(),
            info.license.to_owned(),
            info.notes.to_owned(),
        ]
    }

    pub fn standard_parameter(&self, role: u32) -> Result<Option<u32>, JsValue> {
        let role = u8::try_from(role)
            .ok()
            .and_then(StandardRole::from_u8)
            .ok_or_else(|| err(format!("unknown standard role {role}")))?;
        Ok(self.runtime.standard_parameter(role).map(|i| i as u32))
    }

    pub fn hit_area_names(&self) -> Vec<String> {
        self.runtime.hit_areas().map(str::to_owned).collect()
    }

    pub fn hit_test(&self, x: f32, y: f32) -> Vec<String> {
        self.runtime
            .hit_test(x, y)
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// The index of parameter `name`, `undefined` when there is none.
    pub fn parameter_index(&self, name: &str) -> Option<u32> {
        self.runtime.parameter_index(name).map(|i| i as u32)
    }

    /// Holds parameter `index` at `value` until `clear_parameter`. False when
    /// the index is out of range.
    pub fn set_parameter(&mut self, index: u32, value: f32) -> bool {
        self.runtime.set_parameter(index as usize, value)
    }

    pub fn clear_parameter(&mut self, index: u32) -> bool {
        self.runtime.clear_parameter(index as usize)
    }

    /// The parameter values of the last update, before drivers and clamping.
    pub fn parameter_values(&self) -> Vec<f32> {
        self.runtime.parameter_values().to_vec()
    }

    pub fn motion_names(&self) -> Vec<String> {
        let p = self.runtime.playback();
        (0..p.motions.len())
            .map(|i| p.motion_name(i).to_owned())
            .collect()
    }

    pub fn expression_names(&self) -> Vec<String> {
        let p = self.runtime.playback();
        (0..p.expressions.len())
            .map(|i| p.expression_name(i).to_owned())
            .collect()
    }

    /// `priority`: 0 idle, 1 normal, 2 force. False when a motion of a higher
    /// priority keeps playing.
    pub fn play_motion(&mut self, name: &str, layer: u32, priority: u32) -> Result<bool, JsValue> {
        let priority = match priority {
            0 => Priority::Idle,
            1 => Priority::Normal,
            2 => Priority::Force,
            p => return Err(err(format!("priority {p} is not 0, 1 or 2"))),
        };
        self.runtime
            .play_motion(name, layer as usize, priority)
            .map_err(err)
    }

    pub fn stop_motion(&mut self, layer: u32) -> Result<(), JsValue> {
        if layer as usize >= MAX_LAYERS {
            return Err(err(format!(
                "layer {layer} is out of range (max {})",
                MAX_LAYERS - 1
            )));
        }
        self.runtime.stop(layer as usize);
        Ok(())
    }

    pub fn stop_all_motions(&mut self) {
        self.runtime.stop_all_motions();
    }

    pub fn is_motion_playing(&self, layer: u32) -> Result<bool, JsValue> {
        if layer as usize >= MAX_LAYERS {
            return Err(err(format!(
                "layer {layer} is out of range (max {})",
                MAX_LAYERS - 1
            )));
        }
        Ok(self.runtime.is_playing(layer as usize))
    }

    pub fn play_expression(&mut self, name: &str) -> Result<(), JsValue> {
        self.runtime.play_expression(name).map_err(err)
    }

    pub fn stop_expression(&mut self, name: &str) -> Result<(), JsValue> {
        self.runtime.stop_expression(name).map_err(err)
    }

    pub fn stop_all_expressions(&mut self) {
        self.runtime.stop_all_expressions();
    }

    pub fn is_expression_active(&self, name: &str) -> bool {
        self.runtime.is_expression_active(name)
    }

    pub fn expression_weight(&self, name: &str) -> f32 {
        self.runtime.expression_weight(name)
    }

    pub fn reset_physics(&mut self) {
        self.runtime.reset_physics();
    }

    /// Turns blinking on with the default timing (see `BlinkConfig::new`),
    /// except for `interval` seconds between blinks. Breathing phase is kept.
    pub fn set_blink(
        &mut self,
        left_eye: &str,
        right_eye: &str,
        interval: f32,
    ) -> Result<(), JsValue> {
        let mut blink = BlinkConfig::new(left_eye, right_eye);
        blink.interval = interval;
        self.runtime.set_blink(Some(&blink)).map_err(err)
    }

    /// Full blink configuration (timings + seed). Breathing phase is kept.
    #[allow(clippy::too_many_arguments)]
    pub fn set_blink_config(
        &mut self,
        left_eye: &str,
        right_eye: &str,
        interval: f32,
        close_time: f32,
        closed_time: f32,
        open_time: f32,
        seed: u64,
    ) -> Result<(), JsValue> {
        let blink = BlinkConfig {
            left_eye: left_eye.to_owned(),
            right_eye: right_eye.to_owned(),
            interval,
            close_time,
            closed_time,
            open_time,
            seed,
        };
        self.runtime.set_blink(Some(&blink)).map_err(err)
    }

    pub fn clear_blink(&mut self) {
        let _ = self.runtime.set_blink(None);
    }

    pub fn set_breath(
        &mut self,
        parameter: &str,
        cycle: f32,
        amplitude: f32,
        offset: f32,
    ) -> Result<(), JsValue> {
        let breath = BreathConfig {
            parameter: parameter.to_owned(),
            cycle,
            amplitude,
            offset,
        };
        self.runtime.set_breath(Some(&breath)).map_err(err)
    }

    pub fn clear_breath(&mut self) {
        let _ = self.runtime.set_breath(None);
    }

    /// Turns all automatic motion off.
    pub fn clear_auto(&mut self) -> Result<(), JsValue> {
        self.runtime.set_auto(&AutoConfig::default()).map_err(err)
    }

    /// Advances by `dt` seconds and evaluates the frame.
    pub fn update(&mut self, dt: f32) {
        self.runtime.update(dt);
        self.mesh_table_dirty = true;
    }

    pub fn texture_count(&self) -> u32 {
        self.pngs.len() as u32
    }

    /// A copy of the PNG file of texture `index`.
    pub fn texture_png(&self, index: u32) -> Option<Vec<u8>> {
        self.pngs.get(index as usize).cloned()
    }

    pub fn mesh_names(&self) -> Vec<String> {
        let m = self.runtime.model();
        (0..m.meshes.len())
            .map(|i| m.mesh_name(i).to_owned())
            .collect()
    }

    pub fn mesh_count(&self) -> u32 {
        self.runtime.draw_list().len() as u32
    }

    /// Number of visible meshes currently in the drawing order (`order()`).
    pub fn order_len(&self) -> u32 {
        self.runtime.draw_list().order().len() as u32
    }

    /// Number of vertices of all meshes.
    pub fn vertex_count(&self) -> u32 {
        (self.runtime.draw_list().positions().len() / 2) as u32
    }

    pub fn index_count(&self) -> u32 {
        self.runtime.draw_list().indices().len() as u32
    }

    /// Whether the drawing order differs from the previous update.
    pub fn order_changed(&self) -> bool {
        self.runtime.draw_list().order_changed()
    }

    /// Byte offset in the module's memory of the mesh indices back to front
    /// (`u32`, `mesh_count` of them). Valid until the next call that may grow
    /// the memory; the package re-reads `memory.buffer` for every view.
    pub fn order_ptr(&self) -> usize {
        self.runtime.draw_list().order().as_ptr() as usize
    }

    /// `f32` x, y per vertex, all meshes in mesh order; `2 * vertex_count`.
    pub fn positions_ptr(&self) -> usize {
        self.runtime.draw_list().positions().as_ptr() as usize
    }

    /// `f32` u, v per vertex; `2 * vertex_count`.
    pub fn uvs_ptr(&self) -> usize {
        self.runtime.draw_list().uvs().as_ptr() as usize
    }

    /// `u32` triangle list, local to each mesh; `index_count`.
    pub fn indices_ptr(&self) -> usize {
        self.runtime.draw_list().indices().as_ptr() as usize
    }

    /// `f32`, `MESH_STRIDE` numbers per mesh (see `mesh_stride`).
    pub fn mesh_table_ptr(&mut self) -> usize {
        if self.mesh_table_dirty {
            self.refresh_mesh_table_dynamic();
            self.mesh_table_dirty = false;
        }
        self.mesh_table.as_ptr() as usize
    }

    pub fn mesh_stride(&self) -> u32 {
        MESH_STRIDE as u32
    }

    /// `u32` mask mesh indices of all meshes; a mesh's are `mask_count` from
    /// `mask_start` of its table row.
    pub fn masks_ptr(&self) -> usize {
        self.masks.as_ptr() as usize
    }

    pub fn mask_total(&self) -> u32 {
        self.masks.len() as u32
    }

    /// The bounding box `[x0, y0, x1, y1]` of the current draw list.
    pub fn bounds(&self) -> Vec<f32> {
        self.bounds_array().to_vec()
    }

    pub(crate) fn bounds_array(&self) -> [f32; 4] {
        let list = self.runtime.draw_list();
        let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        let mut any = false;
        for &mesh in list.order() {
            let d = list.drawable(mesh as usize);
            for p in d.positions.as_chunks::<2>().0 {
                b = [
                    b[0].min(p[0]),
                    b[1].min(p[1]),
                    b[2].max(p[0]),
                    b[3].max(p[1]),
                ];
                any = true;
            }
        }
        if any { b } else { [0.0, 0.0, 1.0, 1.0] }
    }
}

impl Model {
    fn refresh_mesh_table_dynamic(&mut self) {
        let list = self.runtime.draw_list();
        for i in 0..self.mask_starts.len() {
            let d = list.drawable(i);
            let row = &mut self.mesh_table[i * MESH_STRIDE..(i + 1) * MESH_STRIDE];
            row[10] = d.opacity;
            row[11] = d.draw_order;
            row[12] = d.multiply_color[0];
            row[13] = d.multiply_color[1];
            row[14] = d.multiply_color[2];
            row[15] = d.screen_color[0];
            row[16] = d.screen_color[1];
            row[17] = d.screen_color[2];
            row[18] = f32::from(u8::from(d.geometry_changed));
            row[19] = f32::from(u8::from(d.style_changed));
        }
    }
}
