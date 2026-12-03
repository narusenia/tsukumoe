// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The viewport: the model drawn by `tsukumoe-gpu` into a texture on egui's
//! own wgpu device, shown as an image. It redraws only while something moves
//! (input, a parameter, physics settling), as the host does (ADR-0027).
//! Pan and zoom live here; tools plug in through the input layer later.

use std::time::{Duration, Instant};

use eframe::egui_wgpu::RenderState;
use egui::{
    Event, MouseWheelSource, MouseWheelUnit, PointerButton, Rect, Sense, TextureId, Ui, pos2,
};
use tsukumoe_gpu::{DrawOptions, Renderer, Texture};
use tsukumoe_ui::{Arg, Keymap, Theme, hint, tr, tr_args};

use crate::actions::Tool;
use crate::bone_tool::{self, BoneTool, Mode};
use crate::deform_path::{PathMode, PathTarget, PathTool};
use crate::deformer_tool::{self, DeformerTool};
use crate::drag::DragAssignment;
use crate::mesh_tool::{self, Hit, MENU_ACTIONS, Mapper, MeshTool, Op, ToolError};
use crate::panels::{
    bone_overlay, deformer_overlay, mesh_overlay, overlay, path_overlay, proportional_overlay,
    selection_overlay, toolbar, tree, view_overlay,
};
use crate::project::Document;
use crate::scene::{Preview, Scene, fit_view};
use crate::view::{SelectFilter, Selection, ViewState};
use tsukumoe_core::deformer_space::Space;
use tsukumoe_core::elements::ParameterId;
use tsukumoe_core::model::Model;
use tsukumoe_core::rig::DeformerRef;

/// How long to keep drawing after a change, so physics can settle.
const SETTLE: Duration = Duration::from_secs(3);

/// What scrolling does in the viewport. A trackpad (and the momentum after it)
/// pans; a mouse wheel zooms; pinch always zooms. Where the platform does not
/// say which device it is, points mean a trackpad and lines a wheel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scroll {
    Pan,
    Zoom,
}

/// Which subsystem owns the currently active viewport pointer drag so
/// releasing or pressing Space / modifiers mid-drag never mixes pan,
/// parameter-drag, and tool gestures.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DragOwner {
    #[default]
    None,
    Pan,
    ParamDrag,
    Tool,
}

/// The mode after this frame's events. A scroll keeps gliding for a few frames
/// after its last event, so without a new event the mode stays as it was.
fn scroll_mode(events: &[Event], before: Scroll) -> Scroll {
    events
        .iter()
        .rev()
        .find_map(|e| match e {
            Event::MouseWheel { unit, source, .. } => Some(match (source, unit) {
                (MouseWheelSource::Trackpad | MouseWheelSource::Momentum, _) => Scroll::Pan,
                (MouseWheelSource::Wheel, _) => Scroll::Zoom,
                (MouseWheelSource::Unknown, MouseWheelUnit::Point) => Scroll::Pan,
                (MouseWheelSource::Unknown, _) => Scroll::Zoom,
            }),
            _ => None,
        })
        .unwrap_or(before)
}

struct Target {
    view: wgpu::TextureView,
    id: TextureId,
    size: (u32, u32),
}

pub struct Viewport {
    doc_id: u64,
    model_revision: u64,
    view_revision: u64,
    /// The meshes the scene was built to show alone (see `ViewState::solo`).
    solo: Option<Vec<String>>,
    /// Stable camera baseline bounds for this document; refreshed only on open
    /// or explicit camera reset so vertex edits do not jump the camera.
    base_bounds: Option<[f32; 4]>,
    scene: Option<Scene>,
    renderer: Renderer,
    target: Option<Target>,
    /// The mesh being edited drawn alone on a transparent target, shown above
    /// the veil so that it is not dimmed; `focus_mesh` names what it holds.
    focus: Option<Target>,
    focus_mesh: Option<String>,
    /// Whether the last try drew `focus_mesh` into the focus target.
    focus_drawn: bool,
    last_frame: Instant,
    active_until: Instant,
    scroll: Scroll,
    drag_owner: DragOwner,
    /// Last Select-mode plain click `(screen_pos, picked)` so repeated clicks at
    /// the same spot cycle overlapping candidates while moving to a new spot
    /// always picks the hovered topmost candidate.
    last_select_click: Option<([f32; 2], Selection)>,
    pub error: Option<String>,
    /// What the select tool's right-click menu asked of the tree; the editor sends it.
    pub menu_outs: Vec<tree::Out>,
    /// Deform-path drags that produced a model command, applied by the editor together with undo tracking.
    pub path_releases: Vec<crate::deform_path::PathRelease>,
    /// Snapshot of `view.deform_paths` before a pure path edit (add/insert/delete/Alt-drag) this frame.
    pub path_local_before: Option<crate::deform_path::DeformPaths>,
}

impl Viewport {
    pub fn new(rs: &RenderState, doc: &Document) -> Result<Self, String> {
        let textures = doc
            .project()
            .files
            .iter()
            .filter(|(path, _)| path.starts_with("textures/") && path.ends_with(".png"))
            .map(|(path, bytes)| Texture::from_png(bytes).map_err(|e| format!("{path}: {e}")))
            .collect::<Result<Vec<_>, _>>()?;
        let mut renderer = Renderer::new(&rs.device);
        renderer
            .set_textures(&rs.device, &rs.queue, &textures)
            .map_err(|e| e.to_string())?;
        Ok(Self {
            doc_id: doc.id,
            model_revision: u64::MAX,
            view_revision: u64::MAX,
            solo: None,
            base_bounds: None,
            scene: None,
            renderer,
            target: None,
            focus: None,
            focus_mesh: None,
            focus_drawn: false,
            last_frame: Instant::now(),
            active_until: Instant::now(),
            scroll: Scroll::Zoom,
            drag_owner: DragOwner::None,
            last_select_click: None,
            error: None,
            menu_outs: Vec::new(),
            path_releases: Vec::new(),
            path_local_before: None,
        })
    }

    pub fn doc_id(&self) -> u64 {
        self.doc_id
    }

    /// Frees registered `egui_wgpu` textures before dropping or rebuilding the viewport.
    pub fn cleanup(&mut self, rs: &RenderState) {
        let mut renderer = rs.renderer.write();
        for old in [self.target.take(), self.focus.take()]
            .into_iter()
            .flatten()
        {
            renderer.free_texture(&old.id);
        }
    }

    /// The stable baseline bounds used to fit the camera.
    fn camera_bounds(&self) -> [f32; 4] {
        self.base_bounds
            .or_else(|| self.scene.as_ref().map(Scene::bounds))
            .unwrap_or([-1.0, -1.0, 1.0, 1.0])
    }

    fn wake(&mut self) {
        self.active_until = Instant::now() + SETTLE;
    }

    fn ensure_target(&mut self, rs: &RenderState, size: (u32, u32)) {
        if self.target.as_ref().map(|t| t.size) == Some(size) {
            return;
        }
        let mut renderer = rs.renderer.write();
        for old in [self.target.take(), self.focus.take()]
            .into_iter()
            .flatten()
        {
            renderer.free_texture(&old.id);
        }
        let mut make = || {
            let texture = rs.device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: tsukumoe_gpu::OUTPUT_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = texture.create_view(&Default::default());
            let id = renderer.register_native_texture(&rs.device, &view, wgpu::FilterMode::Linear);
            Target { view, id, size }
        };
        self.target = Some(make());
        self.focus = Some(make());
        // The new focus target is empty.
        self.focus_mesh = None;
        self.focus_drawn = false;
        drop(renderer);
        self.wake();
    }

    /// Draws the viewport into the free space of `ui`; returns its response and
    /// what the mesh edit tool asks for (commands to send, or why it cannot).
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut Ui,
        rs: &RenderState,
        doc: &Document,
        view: &mut ViewState,
        drag: &DragAssignment,
        mesh: &mut MeshTool,
        deformer: &mut DeformerTool,
        bone: &mut BoneTool,
        path: &mut PathTool,
        keymap: &Keymap,
    ) -> (
        egui::Response,
        Vec<Result<Op, ToolError>>,
        Vec<&'static str>,
    ) {
        let avail = ui.available_size();
        let ppp = ui.ctx().pixels_per_point();
        let size = (
            ((avail.x * ppp) as u32).max(1),
            ((avail.y * ppp) as u32).max(1),
        );
        let resized = self.target.as_ref().map(|t| t.size) != Some(size);
        self.ensure_target(rs, size);
        let (rect, response) = ui.allocate_exact_size(avail, Sense::click_and_drag());

        // Rebuild the evaluated model when the edited model changed.
        let model_rev = doc.dispatcher.revision();
        let solo = view.solo_meshes(doc.dispatcher.model());
        if self.scene.is_none() || self.model_revision != model_rev || self.solo != solo {
            match Scene::new_solo(doc.dispatcher.model(), solo.as_deref()) {
                Ok(scene) => {
                    if self.base_bounds.is_none()
                        && !scene.frame.draw_list(&scene.model).positions().is_empty()
                    {
                        self.base_bounds = Some(scene.bounds());
                    }
                    self.scene = Some(scene);
                    self.error = None;
                }
                Err(e) => self.error = Some(e),
            }
            self.model_revision = model_rev;
            self.solo = solo;
            self.view_revision = u64::MAX;
        }
        if view.camera.fit_requested {
            view.camera.fit_requested = false;
            if let Some(scene) = &self.scene {
                self.base_bounds = Some(scene.bounds());
            }
            self.wake();
        }
        if self.view_revision != view.revision() {
            if let Some(scene) = &mut self.scene {
                scene.apply(view);
            }
            self.view_revision = view.revision();
            self.wake();
        }
        let cam_bounds = self.camera_bounds();
        // Turned to the fixed radius: take its size from the view as it is now.
        if view.proportional.fixed
            && view.proportional.model_radius.is_none()
            && self.scene.is_some()
        {
            let mapper = Mapper {
                origin: [rect.min.x, rect.min.y],
                size: [rect.width(), rect.height()],
                view: view.camera.view(fit_view(cam_bounds, size.0, size.1)),
            };
            view.proportional.settle(&mapper);
        }
        // Resolve drag ownership on drag start so mid-drag Space/modifier toggles
        // never mix pan, parameter-drag, and tool gestures.
        if response.drag_started_by(PointerButton::Middle) {
            self.drag_owner = DragOwner::Pan;
        } else if response.drag_started_by(PointerButton::Primary) {
            let (modifiers, space) =
                ui.input(|i| (i.modifiers, i.key_down(egui::Key::Space)));
            self.drag_owner = if space {
                DragOwner::Pan
            } else if drag.modifier_down(modifiers) {
                DragOwner::ParamDrag
            } else {
                DragOwner::Tool
            };
        } else if !response.dragged() && !response.drag_stopped() {
            self.drag_owner = DragOwner::None;
        }
        // The wheel sets the influence radius while proportional edit drags;
        // `[` / `]` also adjust proportional radius when active in Mesh/Deformer.
        if view.proportional.on
            && matches!(view.tool, Tool::Mesh | Tool::Deformer)
            && !ui.ctx().text_edit_focused()
        {
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::OpenBracket)) {
                view.proportional.scrolled(-40.0);
                self.wake();
            }
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::CloseBracket)) {
                view.proportional.scrolled(40.0);
                self.wake();
            }
        }
        let radius_wheel = view.proportional.on
            && match view.tool {
                Tool::Mesh => mesh.is_moving(),
                Tool::Deformer | Tool::Select => deformer.is_moving_points(),
                Tool::Path | Tool::Bone => false,
            };
        self.navigate(ui, &response, rect, view, radius_wheel);
        // Sync proportional settings AFTER `navigate` so wheel radius changes apply immediately.
        mesh.proportional = view.proportional;
        deformer.proportional = view.proportional;
        let param_hud = self.drag_parameters(ui, &response, doc, view, drag);
        // A shape being dragged is drawn as it will be committed, before it is.
        let live = self.live_preview(rect, doc, view, mesh, deformer, bone, path, size);
        if let Some(scene) = &mut self.scene
            && scene.set_previews(&live)
        {
            self.wake();
        }

        let now = Instant::now();
        // The mesh the mesh tool edits, if the focus picture must show it.
        let wanted = (view.tool == Tool::Mesh)
            .then(|| mesh.mesh().map(str::to_owned))
            .flatten();
        if (resized || now < self.active_until || self.focus_mesh != wanted)
            && let Some(scene) = &mut self.scene
        {
            let dt = now.duration_since(self.last_frame).as_secs_f32().min(0.1);
            scene.advance(dt);
            let target = self.target.as_ref().expect("target was just ensured");
            let fitted = fit_view(cam_bounds, size.0, size.1);
            let list = scene.frame.draw_list(&scene.model);
            if let Err(e) = self.renderer.render_to_view(
                &rs.device,
                &rs.queue,
                &list,
                view.camera.unflipped_view(fitted),
                &target.view,
                size,
            ) {
                self.error = Some(e.to_string());
            }
            // The edited mesh alone, even if hidden (the model is not changed).
            let focus = wanted
                .as_deref()
                .and_then(|n| scene.model.mesh_index(n))
                .zip(self.focus.as_ref());
            match focus {
                Some((index, focus)) => {
                    let list = scene.frame.draw_list(&scene.model);
                    let options = DrawOptions {
                        only: Some(index as u32),
                        ..Default::default()
                    };
                    self.focus_mesh = wanted.clone();
                    self.focus_drawn = false;
                    match self.renderer.render_to_view_with(
                        &rs.device,
                        &rs.queue,
                        &list,
                        view.camera.unflipped_view(fitted),
                        &focus.view,
                        size,
                        options,
                    ) {
                        Ok(()) => self.focus_drawn = true,
                        Err(e) => self.error = Some(e.to_string()),
                    }
                }
                None => {
                    self.focus_mesh = wanted.clone();
                    self.focus_drawn = false;
                }
            }
            ui.ctx().request_repaint();
        }
        self.last_frame = now;
        paint_background(&ui.painter_at(rect), rect, view.tuning.background);
        if self.scene.is_some()
            && let Some(texture) = &view.reference
            && let Some(reference) = &view.aids.reference
        {
            let mapper = Mapper {
                origin: [rect.min.x, rect.min.y],
                size: [rect.width(), rect.height()],
                view: view.camera.view(fit_view(cam_bounds, size.0, size.1)),
            };
            view_overlay::paint_reference(
                &ui.painter_at(rect),
                &mapper,
                cam_bounds,
                &texture.0,
                reference,
            );
        }
        if let Some(target) = &self.target {
            mesh_overlay::paint_image_flipped(
                ui.painter(),
                target.id,
                rect,
                view.camera.flip_x,
                egui::Color32::WHITE,
            );
        }
        if self.scene.is_some() {
            let mapper = Mapper {
                origin: [rect.min.x, rect.min.y],
                size: [rect.width(), rect.height()],
                view: view.camera.view(fit_view(cam_bounds, size.0, size.1)),
            };
            let painter = ui.painter_at(rect);
            let theme = Theme::get(ui.ctx());
            let aids = view.aids.clone();
            if aids.grid {
                view_overlay::paint_grid(&painter, &theme, rect, &mapper, &aids);
            }
            view_overlay::paint_guides(&painter, &theme, rect, &mapper, &aids);
            if aids.rulers {
                let pointer = ui.input(|i| i.pointer.hover_pos());
                view_overlay::paint_rulers(&painter, &theme, rect, &mapper, pointer);
            }
            if aids.rulers || !aids.guides_x.is_empty() || !aids.guides_y.is_empty() {
                view_overlay::interact_guides(
                    ui,
                    rect,
                    &mapper,
                    &mut view.aids,
                    &mut view.guide_from,
                    aids.rulers,
                );
            }
        }
        let overlay_rect = if view.aids.rulers {
            let r = view_overlay::RULER;
            Rect::from_min_max(
                pos2(
                    (rect.left() + r).min(rect.right()),
                    (rect.top() + r).min(rect.bottom()),
                ),
                rect.max,
            )
        } else {
            rect
        };
        if self.solo.is_some() {
            paint_solo_badge(ui, overlay_rect, view);
        } else if let Some(hud) = &param_hud {
            overlay::status(ui.ctx(), overlay_rect, hud);
        } else if view.grid_live && view.tool == Tool::Mesh {
            let text = tr(ui.ctx(), "mesh-grid-live-hint");
            if overlay::status_closable(ui.ctx(), overlay_rect, &text, &tr(ui.ctx(), "dialog-close")) {
                view.grid_live_cancel = true;
            }
        }
        // Clear any leftover Select state when not in Select tool.
        if view.tool != Tool::Select {
            ui.data_mut(|d| d.remove_temp::<Vec<[f32; 2]>>(response.id.with("select-lasso")));
            self.last_select_click = None;
        }
        let (ops, mut actions) = match view.tool {
            Tool::Mesh => self.mesh_tool_frame(
                ui,
                &response,
                rect,
                overlay_rect,
                doc,
                view,
                drag,
                mesh,
                size,
                keymap,
            ),
            Tool::Deformer => self.deformer_tool_frame(
                ui,
                &response,
                rect,
                overlay_rect,
                doc,
                view,
                drag,
                deformer,
                size,
                keymap,
            ),
            Tool::Path => self.path_tool_frame(
                ui,
                &response,
                rect,
                overlay_rect,
                doc,
                view,
                drag,
                path,
                size,
            ),
            Tool::Bone => self.bone_tool_frame(
                ui,
                &response,
                rect,
                overlay_rect,
                doc,
                view,
                drag,
                bone,
                size,
            ),
            Tool::Select => {
                let (ops, mut actions) = self.select_tool_frame(
                    ui,
                    &response,
                    rect,
                    overlay_rect,
                    doc,
                    view,
                    drag,
                    deformer,
                    size,
                );
                if !deformer.is_dragging() {
                    self.select_lasso(ui, &response, rect, doc, view, drag, size);
                }
                self.select_menu(&response, rect, doc, view, size, &mut actions);
                tree::show_row_picker(ui.ctx(), doc.dispatcher.model(), &mut self.menu_outs);
                (ops, actions)
            }
        };
        if let Some(action) = toolbar::show(
            ui.ctx(),
            overlay_rect,
            view.tool,
            view.proportional.on,
            keymap,
        ) {
            actions.push(action);
        }
        if let Some(op) =
            overlay::zoom_bar(ui.ctx(), overlay_rect, view.camera.zoom, view.camera.flip_x)
        {
            match op {
                overlay::ZoomOp::In => view.camera.zoom_at(1.25, [0.5, 0.5]),
                overlay::ZoomOp::Out => view.camera.zoom_at(0.8, [0.5, 0.5]),
                overlay::ZoomOp::Reset => view.camera.reset(),
                overlay::ZoomOp::Flip => view.camera.flip_x = !view.camera.flip_x,
            }
            view.touch();
        }
        if let Some(scene) = &self.scene {
            let mapper = Mapper {
                origin: [rect.min.x, rect.min.y],
                size: [rect.width(), rect.height()],
                view: view
                    .camera
                    .view(fit_view(self.camera_bounds(), size.0, size.1)),
            };
            if view.aids.stats {
                let m = &scene.model;
                let mut lines = vec![
                    format!(
                        "{} {} / {} {} / {} {}",
                        tr(ui.ctx(), "view-stats-meshes"),
                        m.meshes.len(),
                        tr(ui.ctx(), "view-stats-vertices"),
                        m.vertex_count(),
                        tr(ui.ctx(), "view-stats-triangles"),
                        m.mesh_indices.len() / 3,
                    ),
                    format!(
                        "{} {:.0}%",
                        tr(ui.ctx(), "view-stats-zoom"),
                        view.camera.zoom * 100.0
                    ),
                ];
                if let Some(p) = ui
                    .input(|i| i.pointer.hover_pos())
                    .filter(|p| rect.contains(*p))
                {
                    let at = mapper.to_model([p.x, p.y]);
                    lines.push(format!("{:.2}, {:.2}", at[0], at[1]));
                }
                overlay::info(ui.ctx(), overlay_rect, &lines);
            }
        }
        let has_reference = view.reference.is_some();
        let mut open = view.aids_open;
        let mut aids = view.aids.clone();
        overlay::top_right(ui.ctx(), overlay_rect, |ui| {
            actions.extend(view_overlay::options(
                ui,
                &mut aids,
                &mut open,
                has_reference,
            ));
        });
        view.aids = aids;
        view.aids_open = open;
        // What the pointer rests on, in the viewport or in a tree row.
        if selection_overlay::shown_with(view.tool)
            && let Some(scene) = &self.scene
            && let Some(hover) = view.hover(ui.ctx())
        {
            let names = selection_overlay::hover_meshes(doc.dispatcher.model(), hover);
            let mapper = Mapper {
                origin: [rect.min.x, rect.min.y],
                size: [rect.width(), rect.height()],
                view: view
                    .camera
                    .view(fit_view(self.camera_bounds(), size.0, size.1)),
            };
            let painter = ui.painter_at(rect);
            let theme = Theme::get(ui.ctx());
            selection_overlay::paint_hover(&painter, &theme, &mapper, scene, &names);
            if matches!(hover, Selection::Part(_)) {
                selection_overlay::paint_hover_box(&painter, &theme, &mapper, scene, &names);
            }
            if let Selection::Warp(name) | Selection::Rotation(name) = hover {
                let radius = (mapper.view[2] - mapper.view[0]).abs() * 0.05;
                let param_at = crate::keyed::values(doc.dispatcher.model(), view);
                if let Some(shape) =
                    deformer_tool::Shape::of_at(doc.dispatcher.model(), name, radius, &param_at)
                {
                    deformer_overlay::paint_hover_shape(&painter, &theme, &mapper, &shape);
                }
            }
            if let Some(Selection::Mesh(name)) = view.hover_card(ui.ctx()) {
                selection_overlay::show_card(ui.ctx(), doc.dispatcher.model(), &view.atlas, name);
            }
        }
        // The box around the selection, where no vertex-level overlay is open.
        if selection_overlay::shown_with(view.tool)
            && let Some(scene) = &self.scene
            && let Some(bounds) =
                selection_overlay::selection_bounds(scene, doc.dispatcher.model(), view)
        {
            let mapper = Mapper {
                origin: [rect.min.x, rect.min.y],
                size: [rect.width(), rect.height()],
                view: view
                    .camera
                    .view(fit_view(self.camera_bounds(), size.0, size.1)),
            };
            let painter = ui.painter_at(rect);
            let theme = Theme::get(ui.ctx());
            selection_overlay::paint_outlines(&painter, &theme, &mapper, scene, view);
            selection_overlay::paint(&painter, &theme, &mapper, bounds);
            selection_overlay::paint_badge(
                &painter,
                &theme,
                &mapper,
                bounds,
                view.selected_count(),
            );
        }
        // The node lines of a selected glue, with any tool.
        if let Some(scene) = &self.scene {
            let segments = selection_overlay::glue_segments(scene, doc.dispatcher.model(), view);
            if !segments.is_empty() {
                let mapper = Mapper {
                    origin: [rect.min.x, rect.min.y],
                    size: [rect.width(), rect.height()],
                    view: view
                        .camera
                        .view(fit_view(self.camera_bounds(), size.0, size.1)),
                };
                let theme = Theme::get(ui.ctx());
                selection_overlay::paint_glues(&ui.painter_at(rect), &theme, &mapper, &segments);
            }
        }
        if let Some(e) = &self.error {
            overlay::error(ui.ctx(), overlay_rect, e);
        }
        if response.drag_stopped() {
            self.drag_owner = DragOwner::None;
        }
        (response, ops, actions)
    }

    /// The drag in progress as a [`Preview`], from the active tool's state.
    #[allow(clippy::too_many_arguments)]
    fn live_preview(
        &self,
        rect: Rect,
        doc: &Document,
        view: &ViewState,
        mesh: &MeshTool,
        deformer: &DeformerTool,
        bone: &BoneTool,
        path: &PathTool,
        size: (u32, u32),
    ) -> Vec<Preview> {
        if self.scene.is_none() {
            return Vec::new();
        }
        let model = doc.dispatcher.model();
        let mapper = Mapper {
            origin: [rect.min.x, rect.min.y],
            size: [rect.width(), rect.height()],
            view: view
                .camera
                .view(fit_view(self.camera_bounds(), size.0, size.1)),
        };
        let at = crate::keyed::values(model, view);
        let lift = |previews: Vec<Preview>| -> Vec<Preview> {
            previews
                .into_iter()
                .map(|p| crate::keyed::lift_preview(model, &at, p))
                .collect()
        };
        match view.tool {
            Tool::Mesh => (|| {
                let name = mesh.mesh()?;
                let m = model.meshes().get(model.meshes().find(name)?)?;
                let space = Space::of_at(model, m.parent, &at).ok()?;
                let stored = crate::keyed::mesh_stored(model, name, &at)?;
                let positions = mesh.dragging_stored(&stored, &mapper, &space)?;
                Some(lift(vec![Preview::Mesh {
                    name: name.to_owned(),
                    positions,
                }]))
            })()
            .unwrap_or_default(),
            Tool::Deformer | Tool::Select => (|| {
                let name = deformer.deformer()?;
                let radius = (mapper.view[2] - mapper.view[0]).abs() * 0.05;
                let shape = deformer_tool::Shape::of_at(model, name, radius, &at)?;
                // Dragging a rotation's origin moves the axis and corrects what hangs
                // from it: preview all of it, exactly as it would be committed.
                if let Some(axis) = deformer.axis_drag(name, &shape, &mapper, model) {
                    return Some(match axis {
                        Ok((command, _)) => lift(crate::deformer_ops::previews_of(&command)),
                        Err(_) => Vec::new(),
                    });
                }
                Some(lift(vec![
                    deformer.dragging(&shape, &mapper)?.as_preview(name),
                ]))
            })()
            .unwrap_or_default(),
            Tool::Path => (|| {
                let target = resolve_path_target(model, view)?;
                let space = target.space(model, &at);
                Some(lift(vec![path.live_preview(&space, &mapper)?]))
            })()
            .unwrap_or_default(),
            Tool::Bone => (|| {
                let space = bone_tool::space_of(model, bone.mesh.as_deref(), &at);
                let (name, base) = bone.preview_base(model, &space, &mapper, &at)?;
                Some(lift(vec![Preview::Bone { name, base }]))
            })()
            .unwrap_or_default(),
        }
    }

    /// The select tool's right-click menu: picks the element under the pointer
    /// first (respecting the active select filter), then opens the tree row menu
    /// regardless of whether the element is currently visible in a collapsed or
    /// filtered tree panel.
    fn select_menu(
        &mut self,
        response: &egui::Response,
        rect: Rect,
        doc: &Document,
        view: &mut ViewState,
        size: (u32, u32),
        actions: &mut Vec<&'static str>,
    ) {
        let model = doc.dispatcher.model();
        if response.secondary_clicked()
            && let Some(scene) = &self.scene
            && let Some(at) = response.interact_pointer_pos()
        {
            let mapper = Mapper {
                origin: [rect.min.x, rect.min.y],
                size: [rect.width(), rect.height()],
                view: view
                    .camera
                    .view(fit_view(self.camera_bounds(), size.0, size.1)),
            };
            let radius = (mapper.view[2] - mapper.view[0]).abs() * 0.05;
            let param_at = crate::keyed::values(model, view);
            if let Some(item) = select_candidates(
                model,
                scene,
                view,
                &mapper,
                [at.x, at.y],
                radius,
                &param_at,
            )
            .into_iter()
            .next()
                && !view.is_selected(&item)
            {
                view.select_only(item);
            }
        }
        let Some(item) = view.selection().cloned() else {
            // Nothing to act on: no menu (an empty menu would still pop up).
            response.context_menu(|ui| ui.close());
            return;
        };
        let panel = match item {
            Selection::Warp(_) | Selection::Rotation(_) | Selection::Glue(_) => {
                crate::tree_model::Panel::Deformers
            }
            _ => crate::tree_model::Panel::Parts,
        };
        let ctx = response.ctx.clone();
        response.context_menu(|ui| {
            let Some(row) = synthetic_row(model, &item) else {
                ui.close();
                return;
            };
            tree::row_menu(ui, model, view, panel, &row, &mut self.menu_outs);
            ui.separator();
            for (icon, key, action) in [
                (
                    tsukumoe_ui::Icon::Grid,
                    "deformer-make-warp",
                    "deformer.create-warp",
                ),
                (
                    tsukumoe_ui::Icon::Rotate,
                    "deformer-make-rotation",
                    "deformer.create-rotation",
                ),
            ] {
                if tsukumoe_ui::menu_item_icon(ui, icon, &tr(&ctx, key), None, true).clicked() {
                    actions.push(action);
                    ui.close();
                }
            }
        });
    }

    /// The select tool: picks meshes, deformers (warps & rotations), and bones
    /// according to `view.select_filter`, allows direct handle/point dragging on
    /// the selected deformer, cycles overlapping items on repeated clicks, and
    /// switches to the matching edit tool on double-click.
    #[allow(clippy::too_many_arguments)]
    fn select_tool_frame(
        &mut self,
        ui: &Ui,
        response: &egui::Response,
        rect: Rect,
        overlay_rect: Rect,
        doc: &Document,
        view: &mut ViewState,
        drag: &DragAssignment,
        deformer: &mut DeformerTool,
        size: (u32, u32),
    ) -> (Vec<Result<Op, ToolError>>, Vec<&'static str>) {
        let mut ops = Vec::new();
        let actions = Vec::new();
        let Some(scene) = &self.scene else {
            return (ops, actions);
        };
        let ctx = ui.ctx().clone();
        // Top context bar: icon filter buttons for All / Mesh / Deformer / Bone.
        overlay::context_bar(&ctx, overlay_rect, |ui| {
            for (filter, icon, key) in [
                (
                    SelectFilter::All,
                    tsukumoe_ui::Icon::MousePointer,
                    "select-filter-all",
                ),
                (
                    SelectFilter::Mesh,
                    tsukumoe_ui::Icon::Mesh,
                    "select-filter-mesh",
                ),
                (
                    SelectFilter::Deformer,
                    tsukumoe_ui::Icon::Grid,
                    "select-filter-deformer",
                ),
                (
                    SelectFilter::Bone,
                    tsukumoe_ui::Icon::Bone,
                    "select-filter-bone",
                ),
            ] {
                let variant = if view.select_filter == filter {
                    tsukumoe_ui::Variant::Primary
                } else {
                    tsukumoe_ui::Variant::Ghost
                };
                if tsukumoe_ui::icon_button(ui, icon, &tr(&ctx, key), variant).clicked() {
                    view.select_filter = filter;
                }
            }
        });

        let model = doc.dispatcher.model();
        let theme = Theme::get(&ctx);
        let painter = ui.painter_at(rect);
        let mapper = Mapper {
            origin: [rect.min.x, rect.min.y],
            size: [rect.width(), rect.height()],
            view: view
                .camera
                .view(fit_view(self.camera_bounds(), size.0, size.1)),
        };
        let radius = (mapper.view[2] - mapper.view[0]).abs() * 0.05;
        let param_at = crate::keyed::values(model, view);
        let (modifiers, escape, space) = ui.input(|i| {
            (
                i.modifiers,
                i.key_pressed(egui::Key::Escape),
                i.key_down(egui::Key::Space),
            )
        });
        let tool_input = !drag.modifier_down(modifiers)
            && !space
            && !matches!(self.drag_owner, DragOwner::Pan | DragOwner::ParamDrag);
        let arrow = |p: Option<egui::Pos2>| p.map(|p| [p.x, p.y]);
        let pressed = arrow(ui.input(|i| i.pointer.press_origin()));
        let now = arrow(response.interact_pointer_pos());
        let primary = PointerButton::Primary;

        // When filtering for Deformers, draw faint guides for all visible deformers.
        if view.select_filter == SelectFilter::Deformer {
            let active_name = match view.selection() {
                Some(Selection::Warp(n) | Selection::Rotation(n)) => Some(n.as_str()),
                _ => None,
            };
            let inactive = collect_inactive_deformers(model, view, active_name, radius, &param_at);
            deformer_overlay::paint_inactive(&painter, &theme, &mapper, &inactive);
        }

        // When filtering for Bones or when a Bone is selected, show the skeleton overlay.
        let bone_active = match view.selection() {
            Some(Selection::Bone(n)) => Some(n.as_str()),
            _ => None,
        };
        if view.select_filter == SelectFilter::Bone || bone_active.is_some() {
            let space = bone_tool::space_of(model, view.last_mesh().as_deref(), &param_at);
            let joints = bone_tool::joints(model, &space, &param_at);
            bone_overlay::paint_bones(&painter, &theme, &mapper, &joints, bone_active, None);
        }

        // If the primary selection is a Warp or Rotation deformer, allow direct
        // point / handle dragging right in Select mode and paint its overlay.
        let selected_deformer = match view.selection() {
            Some(Selection::Warp(n) | Selection::Rotation(n)) => Some(n.clone()),
            _ => None,
        };
        let active_shape = selected_deformer
            .as_deref()
            .and_then(|n| deformer_tool::Shape::of_at(model, n, radius, &param_at));
        if let (Some(name), Some(shape)) = (&selected_deformer, &active_shape) {
            deformer.set_deformer(Some(name));
            deformer.whole = modifiers.command;
            deformer.sanitize(shape.world_points().len());
            if escape {
                deformer.cancel();
            }
            if tool_input
                && response.drag_started_by(primary)
                && let Some(at) = pressed
                && deformer_tool::hit_test_with_radius(
                    shape,
                    &mapper,
                    at,
                    view.tuning.vertex_radius,
                ) != deformer_tool::Hit::Nothing
            {
                deformer.press(shape, &mapper, at, modifiers.shift);
            }
            if deformer.is_dragging() || deformer.is_moving_points() {
                if response.dragged_by(primary)
                    && let Some(at) = now
                {
                    let at = match pressed.filter(|_| deformer.is_moving_points()) {
                        Some(from) => view.aids.snap_drag(&mapper, from, at),
                        None => at,
                    };
                    deformer.drag(at);
                }
                if response.drag_stopped_by(primary)
                    && let Some(made) = deformer.release_in(name, shape, &mapper, model)
                {
                    ops.push(made.map_err(|e| ToolError::Deformer(e.key())));
                }
            } else if response.dragged_by(primary)
                && let Some(at) = now
            {
                // Promote Pending gesture started on a handle/point into Move.
                deformer.drag(at);
            } else if response.drag_stopped_by(primary) {
                deformer.cancel();
            }
            let related = deformer_tool::related_at(model, name, radius, &param_at);
            let axis_blocked = matches!(
                deformer.axis_drag(name, shape, &mapper, model),
                Some(Err(_))
            );
            let preview = if axis_blocked {
                None
            } else {
                deformer.preview(shape, &mapper)
            };
            deformer_overlay::paint(
                &painter,
                &theme,
                &mapper,
                preview.as_ref().unwrap_or(shape),
                &related,
                deformer,
            );
        } else {
            deformer.cancel();
        }

        let same_spot_at = |pt: [f32; 2], sel: Option<&Selection>| {
            self.last_select_click.as_ref().is_some_and(|(c, last)| {
                (c[0] - pt[0]).hypot(c[1] - pt[1]) <= 6.0 && sel == Some(last)
            })
        };

        // Hover cursor & highlight: uses the exact same pick rule as clicking so
        // what hover highlights is always what a plain click selects.
        if let Some(at) = response.hover_pos() {
            let pt = [at.x, at.y];
            let on_active_handle = active_shape.as_ref().is_some_and(|s| {
                deformer_tool::hit_test_with_radius(s, &mapper, pt, view.tuning.vertex_radius)
                    != deformer_tool::Hit::Nothing
            });
            if on_active_handle && tool_input && !response.dragged() {
                ctx.set_cursor_icon(egui::CursorIcon::Move);
            } else {
                let hits = select_candidates(model, scene, view, &mapper, pt, radius, &param_at);
                if let Some(hit) =
                    resolve_select_pick(&hits, view.selection(), same_spot_at(pt, view.selection()))
                {
                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                    view.set_hover(&ctx, hit);
                }
            }
        }

        // Double-click switches straight to the clicked element's edit tool.
        if tool_input
            && response.double_clicked_by(primary)
            && let Some(p) = now
            && let Some(hit) = select_candidates(model, scene, view, &mapper, p, radius, &param_at)
                .into_iter()
                .next()
        {
            let next_tool = match &hit {
                Selection::Mesh(_) => Some(Tool::Mesh),
                Selection::Warp(_) | Selection::Rotation(_) => Some(Tool::Deformer),
                Selection::Bone(_) => Some(Tool::Bone),
                _ => None,
            };
            view.select_only(hit);
            self.last_select_click = None;
            if let Some(tool) = next_tool {
                view.tool = tool;
            }
            view.touch();
            return (ops, actions);
        }

        let place = match view.selection() {
            Some(Selection::Warp(n) | Selection::Rotation(n)) => {
                crate::keyed::deformer_place(model, n, &|id| param_at(id))
            }
            Some(Selection::Mesh(n)) => crate::keyed::mesh_place(model, n, &|id| param_at(id)),
            _ => None,
        };
        overlay::help(
            &ctx,
            overlay_rect,
            &tr(&ctx, "select-hint"),
            place.as_ref(),
        );

        if !response.clicked_by(primary) || !tool_input {
            return (ops, actions);
        }
        let Some(p) = now else {
            return (ops, actions);
        };
        // Clicking directly on a control point or handle of the active deformer selects that point.
        if let Some(shape) = &active_shape
            && deformer_tool::hit_test_with_radius(shape, &mapper, p, view.tuning.vertex_radius)
                != deformer_tool::Hit::Nothing
        {
            deformer.click(shape, &mapper, p, modifiers.shift);
            self.last_select_click = None;
            return (ops, actions);
        }
        let hits = select_candidates(model, scene, view, &mapper, p, radius, &param_at);
        if hits.is_empty() {
            self.last_select_click = None;
            if !modifiers.shift {
                view.clear_selection();
            }
            return (ops, actions);
        }
        if modifiers.shift {
            self.last_select_click = None;
            view.toggle(hits[0].clone());
            return (ops, actions);
        }
        let same_spot = same_spot_at(p, view.selection());
        let picked = resolve_select_pick(&hits, view.selection(), same_spot)
            .expect("hits is non-empty");
        view.select_only(picked.clone());
        self.last_select_click = Some((p, picked));
        (ops, actions)
    }

    /// The select tool's lasso: a drag on the viewport draws a curve, and the
    /// elements whose centre it encloses become the selection (Shift adds).
    #[allow(clippy::too_many_arguments)]
    fn select_lasso(
        &self,
        ui: &Ui,
        response: &egui::Response,
        rect: Rect,
        doc: &Document,
        view: &mut ViewState,
        drag: &DragAssignment,
        size: (u32, u32),
    ) {
        let Some(scene) = &self.scene else {
            return;
        };
        let (modifiers, space, escape) = ui.input(|i| {
            (
                i.modifiers,
                i.key_down(egui::Key::Space),
                i.key_pressed(egui::Key::Escape),
            )
        });
        let id = response.id.with("select-lasso");
        if escape {
            ui.data_mut(|d| d.remove_temp::<Vec<[f32; 2]>>(id));
            return;
        }
        let primary = PointerButton::Primary;
        if self.drag_owner == DragOwner::Tool
            && response.dragged_by(primary)
            && !drag.modifier_down(modifiers)
            && !space
            && let Some(p) = response.interact_pointer_pos()
        {
            let path = ui.data_mut(|d| {
                let path = d.get_temp_mut_or_default::<Vec<[f32; 2]>>(id);
                if path
                    .last()
                    .is_none_or(|l| (p.x - l[0]).hypot(p.y - l[1]) >= 2.0)
                {
                    path.push([p.x, p.y]);
                }
                path.clone()
            });
            let theme = Theme::get(ui.ctx());
            let painter = ui.painter_at(rect);
            let points: Vec<egui::Pos2> = path.iter().map(|q| pos2(q[0], q[1])).collect();
            overlay::paint_lasso(
                &painter,
                &points,
                theme.colors.accent.gamma_multiply(0.15),
                egui::Stroke::new(1.0, theme.colors.accent),
            );
        }
        if response.drag_stopped_by(primary) {
            let path = ui.data_mut(|d| d.remove_temp::<Vec<[f32; 2]>>(id));
            let Some(path) = path.filter(|p| p.len() > 2) else {
                return;
            };
            let mapper = Mapper {
                origin: [rect.min.x, rect.min.y],
                size: [rect.width(), rect.height()],
                view: view
                    .camera
                    .view(fit_view(self.camera_bounds(), size.0, size.1)),
            };
            let mut items: Vec<Selection> = if modifiers.shift {
                view.selected()
            } else {
                Vec::new()
            };
            let model = doc.dispatcher.model();
            let param_at = crate::keyed::values(model, view);
            match view.select_filter {
                SelectFilter::All | SelectFilter::Mesh => {
                    let inside = mesh_tool::pick_in_lasso(
                        &scene.frame.draw_list(&scene.model),
                        &mapper,
                        &path,
                    );
                    for name in inside {
                        let s = Selection::Mesh(name);
                        if !view.is_locked(&s) && !items.contains(&s) {
                            items.push(s);
                        }
                    }
                }
                SelectFilter::Deformer => {
                    let radius = (mapper.view[2] - mapper.view[0]).abs() * 0.05;
                    for (_, name, _) in model.warps().iter() {
                        let sel = Selection::Warp(name.to_owned());
                        if !is_deformer_selectable(model, view, &sel) {
                            continue;
                        }
                        if let Some(shape) =
                            deformer_tool::Shape::of_at(model, name, radius, &param_at)
                        {
                            let pts = shape.world_points();
                            if !pts.is_empty() {
                                let sum = pts
                                    .iter()
                                    .fold([0.0f32, 0.0], |acc, p| [acc[0] + p[0], acc[1] + p[1]]);
                                let center = mapper
                                    .to_screen([sum[0] / pts.len() as f32, sum[1] / pts.len() as f32]);
                                if point_in_lasso(&path, center) && !items.contains(&sel) {
                                    items.push(sel);
                                }
                            }
                        }
                    }
                    for (_, name, _) in model.rotations().iter() {
                        let sel = Selection::Rotation(name.to_owned());
                        if !is_deformer_selectable(model, view, &sel) {
                            continue;
                        }
                        if let Some(shape) =
                            deformer_tool::Shape::of_at(model, name, radius, &param_at)
                            && let Some((_, o)) = shape.handles().first()
                            && point_in_lasso(&path, mapper.to_screen(*o))
                            && !items.contains(&sel)
                        {
                            items.push(sel);
                        }
                    }
                }
                SelectFilter::Bone => {
                    let space = bone_tool::space_of(model, view.last_mesh().as_deref(), &param_at);
                    for j in bone_tool::joints(model, &space, &param_at) {
                        let sel = Selection::Bone(j.name);
                        if !view.is_locked(&sel)
                            && point_in_lasso(&path, mapper.to_screen(j.at))
                            && !items.contains(&sel)
                        {
                            items.push(sel);
                        }
                    }
                }
            }
            view.select_all(items);
        }
    }

    /// The deformer tool for one frame: pointer input, then the overlay.
    #[allow(clippy::too_many_arguments)]
    fn deformer_tool_frame(
        &self,
        ui: &Ui,
        response: &egui::Response,
        rect: Rect,
        overlay_rect: Rect,
        doc: &Document,
        view: &mut ViewState,
        drag: &DragAssignment,
        tool: &mut DeformerTool,
        size: (u32, u32),
        keymap: &Keymap,
    ) -> (Vec<Result<Op, ToolError>>, Vec<&'static str>) {
        let mut ops = Vec::new();
        let mut actions = Vec::new();
        if self.scene.is_none() {
            return (ops, actions);
        }
        let theme = Theme::get(ui.ctx());
        let painter = ui.painter_at(rect);
        let mapper = Mapper {
            origin: [rect.min.x, rect.min.y],
            size: [rect.width(), rect.height()],
            view: view
                .camera
                .view(fit_view(self.camera_bounds(), size.0, size.1)),
        };
        let model = doc.dispatcher.model();
        // Rotation handles are a twentieth of the view wide.
        let radius = (mapper.view[2] - mapper.view[0]).abs() * 0.05;
        let name = tool.deformer().map(str::to_owned);
        // The parameter values the picture shows: shapes are taken at them.
        let param_at = crate::keyed::values(model, view);
        let shape = name
            .as_deref()
            .and_then(|n| deformer_tool::Shape::of_at(model, n, radius, &param_at));
        let (modifiers, escape, space_down) = ui.input(|i| {
            (
                i.modifiers,
                i.key_pressed(egui::Key::Escape),
                i.key_down(egui::Key::Space),
            )
        });
        let arrow = |p: Option<egui::Pos2>| p.map(|p| [p.x, p.y]);
        let pressed = arrow(ui.input(|i| i.pointer.press_origin()));
        let now = arrow(response.interact_pointer_pos());
        let primary = PointerButton::Primary;
        let tool_input = !drag.modifier_down(modifiers)
            && !space_down
            && !matches!(self.drag_owner, DragOwner::Pan | DragOwner::ParamDrag);
        // Cmd / Ctrl on the origin handle moves the whole rotation, not just its axis.
        tool.whole = modifiers.command;
        if let (Some(name), Some(shape)) = (&name, &shape) {
            tool.sanitize(shape.world_points().len());
            if tool_input
                && response.hovered()
                && !response.dragged()
                && let Some(hover) = arrow(ui.input(|i| i.pointer.hover_pos()))
                && deformer_tool::hit_test_with_radius(
                    shape,
                    &mapper,
                    hover,
                    tool.tuning.vertex_radius,
                ) != deformer_tool::Hit::Nothing
            {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Move);
            }
            if escape {
                tool.cancel();
            }
            if tool_input
                && response.drag_started_by(primary)
                && let Some(at) = pressed
            {
                tool.press(shape, &mapper, at, modifiers.shift);
            }
            if response.dragged_by(primary)
                && let Some(at) = now
            {
                // A move goes by grid steps with snapping on; a box does not.
                let at = match pressed.filter(|_| tool.is_moving_points()) {
                    Some(from) => view.aids.snap_drag(&mapper, from, at),
                    None => at,
                };
                tool.drag(at);
            }
            if response.drag_stopped_by(primary)
                && let Some(made) = tool.release_in(name, shape, &mapper, model)
            {
                ops.push(made.map_err(|e| ToolError::Deformer(e.key())));
            }
        }
        if tool_input
            && response.clicked_by(primary)
            && let Some(at) = now
        {
            let on_shape = shape.as_ref().is_some_and(|s| {
                deformer_tool::hit_test_with_radius(s, &mapper, at, tool.tuning.vertex_radius)
                    != deformer_tool::Hit::Nothing
            });
            match (&shape, on_shape) {
                (Some(shape), true) => tool.click(shape, &mapper, at, modifiers.shift),
                _ => {
                    let hits: Vec<Selection> = deformer_tool::pick_deformers_all_at(
                        model,
                        &mapper,
                        at,
                        radius,
                        tool.tuning.vertex_radius,
                        &param_at,
                        &|sel| is_deformer_selectable(model, view, sel),
                    )
                    .into_iter()
                    .map(|(s, _)| s)
                    .collect();
                    if !hits.is_empty() && !modifiers.shift {
                        let picked = match view.selection() {
                            Some(cur) if hits.len() > 1 => match hits.iter().position(|h| h == cur)
                            {
                                Some(i) => hits[(i + 1) % hits.len()].clone(),
                                None => hits[0].clone(),
                            },
                            _ => hits[0].clone(),
                        };
                        view.select_only(picked);
                    } else if let Some(shape) = &shape {
                        tool.click(shape, &mapper, at, modifiers.shift);
                    }
                }
            }
        }
        let ctx = ui.ctx().clone();
        let has_sel = !view.selected().is_empty();
        let has_def = name.is_some();
        response.context_menu(|ui| {
            let shortcut = |a: &str| keymap.shortcut_text(&ctx, a);
            let enabled = |action: &str| match action {
                "deformer.reset" => has_def,
                _ => has_sel,
            };
            if let Some(action) =
                mesh_overlay::menu_ui(ui, &deformer_tool::MENU_ACTIONS, &enabled, &shortcut)
            {
                actions.push(action);
                ui.close();
            }
        });
        match (&name, &shape) {
            (Some(name), Some(shape)) => {
                let related = deformer_tool::related_at(model, name, radius, &param_at);
                let axis_blocked = matches!(
                    tool.axis_drag(name, shape, &mapper, model),
                    Some(Err(_))
                );
                let preview = if axis_blocked {
                    None
                } else {
                    tool.preview(shape, &mapper)
                };
                deformer_overlay::paint(
                    &painter,
                    &theme,
                    &mapper,
                    preview.as_ref().unwrap_or(shape),
                    &related,
                    tool,
                );
                overlay::help(
                    ui.ctx(),
                    overlay_rect,
                    &with_mod(ui.ctx(), "deformer-hint"),
                    crate::keyed::deformer_place(model, name, &|id| param_at(id)).as_ref(),
                );
                if tool.proportional.on && matches!(shape, deformer_tool::Shape::Warp { .. }) {
                    let screen: Vec<egui::Pos2> = preview
                        .as_ref()
                        .unwrap_or(shape)
                        .world_points()
                        .iter()
                        .map(|&p| {
                            let s = mapper.to_screen(p);
                            pos2(s[0], s[1])
                        })
                        .collect();
                    let moved: Vec<egui::Pos2> = tool
                        .points()
                        .iter()
                        .filter_map(|&i| screen.get(i as usize).copied())
                        .collect();
                    let weights = tool.drag_weights(shape, &mapper);
                    proportional_overlay::paint(
                        &painter,
                        &theme,
                        tool.proportional.screen_radius(&mapper),
                        &moved,
                        weights.as_deref().map(|w| (&screen[..], w)),
                    );
                }
            }
            _ => {
                let inactive = collect_inactive_deformers(model, view, None, radius, &param_at);
                deformer_overlay::paint_inactive(&painter, &theme, &mapper, &inactive);
                overlay::help(ui.ctx(), overlay_rect, &tr(ui.ctx(), "deformer-pick"), None);
            }
        }
        overlay::context_bar(ui.ctx(), overlay_rect, |ui| {
            actions.extend(deformer_overlay::options_inline(ui, tool));
        });
        if view.proportional.on {
            overlay::flyout(ui.ctx(), overlay_rect, |ui| {
                proportional_overlay::options(ui, &mut view.proportional);
            });
        }
        tool.proportional = view.proportional;
        (ops, actions)
    }

    /// The bone tool for one frame: pointer input, then the overlay.
    #[allow(clippy::too_many_arguments)]
    fn bone_tool_frame(
        &self,
        ui: &Ui,
        response: &egui::Response,
        rect: Rect,
        overlay_rect: Rect,
        doc: &Document,
        view: &mut ViewState,
        drag: &DragAssignment,
        tool: &mut BoneTool,
        size: (u32, u32),
    ) -> (Vec<Result<Op, ToolError>>, Vec<&'static str>) {
        let mut ops = Vec::new();
        let Some(scene) = &self.scene else {
            return (ops, Vec::new());
        };
        let theme = Theme::get(ui.ctx());
        let painter = ui.painter_at(rect);
        let mapper = Mapper {
            origin: [rect.min.x, rect.min.y],
            size: [rect.width(), rect.height()],
            view: view
                .camera
                .view(fit_view(self.camera_bounds(), size.0, size.1)),
        };
        let model = doc.dispatcher.model();
        tool.sync_selection(model, view.selection(), view.last_mesh(), view.last_bone());
        let at = crate::keyed::values(model, view);
        let space = bone_tool::space_of(model, tool.mesh.as_deref(), &at);
        let radius_world = (mapper.view[2] - mapper.view[0]).abs() * 0.05;
        let joints = bone_tool::joints(model, &space, &at);
        let (modifiers, escape, space_down) = ui.input(|i| {
            (
                i.modifiers,
                i.key_pressed(egui::Key::Escape),
                i.key_down(egui::Key::Space),
            )
        });
        let arrow = |p: Option<egui::Pos2>| p.map(|p| [p.x, p.y]);
        let pressed = arrow(ui.input(|i| i.pointer.press_origin()));
        let now = arrow(response.interact_pointer_pos());
        let primary = PointerButton::Primary;
        let tool_input = !drag.modifier_down(modifiers)
            && !space_down
            && !matches!(self.drag_owner, DragOwner::Pan | DragOwner::ParamDrag);
        if escape {
            if tool.is_dragging_bone() || tool.stroke().is_some() {
                tool.cancel();
            } else if tool.mode == Mode::Add {
                tool.bone = None;
                view.clear_selection();
                view.touch();
            }
        }
        let hit_radius = tool.tuning.vertex_radius.max(bone_tool::PICK_RADIUS);
        let clicked = tool_input && response.clicked_by(primary);
        let picked = now.and_then(|p| bone_tool::pick_joint_with_radius(&joints, &mapper, p, hit_radius));
        let mut stroke_vertices = None;
        match tool.mode {
            Mode::Bones => {
                // Delete / Backspace deletes the selected bone when not editing text.
                if !ui.ctx().text_edit_focused()
                    && let Some(active_bone) = tool.bone.clone()
                    && ui.input_mut(|i| {
                        i.consume_key(egui::Modifiers::NONE, egui::Key::Delete)
                            || i.consume_key(egui::Modifiers::NONE, egui::Key::Backspace)
                    })
                {
                    ops.push(Ok((
                        tsukumoe_core::command::Command::RemoveBone {
                            name: active_bone.clone(),
                        },
                        format!("bone_remove: {active_bone}"),
                    )));
                    tool.bone = None;
                    view.clear_selection();
                }
                if tool_input
                    && response.hovered()
                    && !response.dragged()
                    && let Some(hover) = arrow(ui.input(|i| i.pointer.hover_pos()))
                {
                    let on_rot = tool
                        .bone
                        .as_deref()
                        .and_then(|b| {
                            bone_tool::rotation_handle(model, &space, b, radius_world, &at, None)
                        })
                        .is_some_and(|(_, h)| {
                            let s = mapper.to_screen(h);
                            (s[0] - hover[0]).hypot(s[1] - hover[1]) <= hit_radius
                        });
                    if on_rot {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
                    } else if bone_tool::pick_joint_with_radius(&joints, &mapper, hover, hit_radius)
                        .is_some()
                    {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Move);
                    }
                }
                if tool_input
                    && response.drag_started_by(primary)
                    && let Some(pt) = pressed
                    && !tool.press_rotation_handle(model, &space, &mapper, radius_world, pt, &at)
                    && tool.press_joint(&joints, &mapper, pt)
                    && let Some(name) = tool.dragged_bone_name().map(str::to_owned)
                {
                    view.select_only(Selection::Bone(name));
                }
                if response.dragged_by(primary)
                    && let Some(pt) = now
                {
                    let pt = match pressed.filter(|_| tool.dragged_joint().is_some()) {
                        Some(from) => view.aids.snap_drag(&mapper, from, pt),
                        None => pt,
                    };
                    tool.drag_to(pt);
                }
                if response.drag_stopped_by(primary)
                    && let Some(made) = tool.release_joint(model, &space, &mapper, &at)
                {
                    ops.push(made);
                }
                if clicked && let Some(p) = now {
                    match picked {
                        Some(name) => {
                            tool.bone = Some(name.clone());
                            view.select_only(Selection::Bone(name));
                        }
                        None if modifiers.shift => match BoneTool::add_command(
                            model,
                            &space,
                            &mapper,
                            mapper.to_screen(view.aids.snap_point(&mapper, mapper.to_model(p))),
                            tool.bone.as_deref(),
                            &at,
                        ) {
                            Ok((name, op)) => {
                                tool.bone = Some(name.clone());
                                view.select_only(Selection::Bone(name));
                                ops.push(Ok(op));
                            }
                            Err(e) => ops.push(Err(e)),
                        },
                        None => {
                            tool.bone = None;
                            view.clear_selection();
                            view.touch();
                        }
                    }
                }
            }
            Mode::Add => {
                if tool_input && response.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
                }
                if clicked && let Some(p) = now {
                    match picked {
                        Some(name) => {
                            tool.bone = Some(name.clone());
                            view.select_only(Selection::Bone(name));
                        }
                        None => match BoneTool::add_command(
                            model,
                            &space,
                            &mapper,
                            mapper.to_screen(view.aids.snap_point(&mapper, mapper.to_model(p))),
                            tool.bone.as_deref(),
                            &at,
                        ) {
                            Ok((name, op)) => {
                                tool.bone = Some(name.clone());
                                view.select_only(Selection::Bone(name));
                                ops.push(Ok(op));
                            }
                            Err(e) => ops.push(Err(e)),
                        },
                    }
                }
            }
            Mode::Weights => {
                if !ui.ctx().text_edit_focused() {
                    let (shrink, grow) = ui.input(|i| {
                        (
                            i.key_pressed(egui::Key::OpenBracket),
                            i.key_pressed(egui::Key::CloseBracket),
                        )
                    });
                    if shrink {
                        tool.brush.radius = (tool.brush.radius - 8.0).clamp(8.0, 200.0);
                    }
                    if grow {
                        tool.brush.radius = (tool.brush.radius + 8.0).clamp(8.0, 200.0);
                    }
                }
                if tool_input && response.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
                }
                // Only switch bone when clicking a *different* joint; clicking near the
                // active bone paints weights instead of blocking the stroke.
                let switch_bone = clicked
                    && picked
                        .as_deref()
                        .is_some_and(|n| tool.bone.as_deref() != Some(n));
                if switch_bone && let Some(name) = picked.clone() {
                    tool.bone = Some(name.clone());
                    view.select_only(Selection::Bone(name));
                } else if let Some((mesh, bone)) = tool.mesh.clone().zip(tool.bone.clone()) {
                    let on_screen: Vec<[f32; 2]> = scene
                        .drawn_positions(&mesh)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|p| mapper.to_screen(p))
                        .collect();
                    if tool_input && let Some(p) = now {
                        if response.drag_started_by(primary) || response.clicked_by(primary) {
                            tool.stamp(model, &mesh, &bone, &on_screen, p);
                        } else if response.dragged_by(primary) {
                            tool.stamp_drag(model, &mesh, &bone, &on_screen, p);
                        }
                    }
                    if (response.drag_stopped_by(primary) || response.clicked_by(primary))
                        && let Some(op) = tool.release_stroke()
                    {
                        ops.push(Ok(op));
                    }
                    stroke_vertices = Some(on_screen);
                }
            }
        }
        // Right-click menu on a bone in the viewport (Edit / Add modes).
        if matches!(tool.mode, Mode::Bones | Mode::Add) {
            if response.secondary_clicked()
                && let Some(p) = now
                && let Some(hit) = bone_tool::pick_joint_with_radius(&joints, &mapper, p, hit_radius)
            {
                tool.bone = Some(hit.clone());
                view.select_only(Selection::Bone(hit));
            }
            let active_bone = tool.bone.clone();
            let ctx = ui.ctx().clone();
            response.context_menu(|ui| {
                let Some(bone_name) = &active_bone else {
                    ui.close();
                    return;
                };
                let has_parent = model
                    .bones()
                    .find(bone_name)
                    .and_then(|id| model.bones().get(id))
                    .is_some_and(|b| b.parent.is_some());
                if tsukumoe_ui::menu_item_icon(
                    ui,
                    tsukumoe_ui::Icon::Unlink,
                    &tr(&ctx, "bone-unparent"),
                    None,
                    has_parent,
                )
                .clicked()
                {
                    let cmd = bone_tool::reparent_preserving_world(model, bone_name, None, &at)
                        .unwrap_or(tsukumoe_core::command::Command::SetBoneParent {
                            name: bone_name.clone(),
                            parent: None,
                        });
                    ops.push(Ok((cmd, format!("bone_parent: {bone_name}"))));
                    ui.close();
                }
                if tsukumoe_ui::menu_item_icon(
                    ui,
                    tsukumoe_ui::Icon::Trash,
                    &tr(&ctx, "bones-delete"),
                    None,
                    true,
                )
                .clicked()
                {
                    ops.push(Ok((
                        tsukumoe_core::command::Command::RemoveBone {
                            name: bone_name.clone(),
                        },
                        format!("bone_remove: {bone_name}"),
                    )));
                    tool.bone = None;
                    view.clear_selection();
                    ui.close();
                }
            });
        }

        let target = tool.mesh.clone().zip(tool.bone.clone());
        if tool.mode == Mode::Weights
            && let Some((mesh, bone)) = &target
        {
            {
                let painted = tool
                    .stroke()
                    .filter(|(m, _)| m == mesh)
                    .map(|(_, w)| w.clone());
                let weights = painted.or_else(|| bone_tool::weights_of(model, mesh));
                if let (Some(weights), Some(vertices)) = (weights, scene.drawn_positions(mesh)) {
                    let edges = model
                        .meshes()
                        .find(mesh)
                        .and_then(|id| model.meshes().get(id))
                        .map(|m| {
                            m.indices
                                .as_chunks::<3>()
                                .0
                                .iter()
                                .flat_map(|t| [[t[0], t[1]], [t[1], t[2]], [t[2], t[0]]])
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    bone_overlay::paint_weights(
                        &painter,
                        &theme,
                        &mapper,
                        &vertices,
                        &edges,
                        &bone_tool::heat(&weights, bone),
                    );
                }
                if let (Some(hover), true) =
                    (ui.input(|i| i.pointer.hover_pos()), response.hovered())
                    && stroke_vertices.is_some()
                {
                    bone_overlay::paint_brush(&painter, &theme, hover, tool.brush.radius);
                }
            }
        }
        // Re-evaluate joints with any live drag override so descendants follow in real time.
        let live_bone = tool.preview_base(model, &space, &mapper, &at);
        let override_ref = live_bone.as_ref().map(|(n, b)| (n.as_str(), *b));
        let drawn_joints = if override_ref.is_some() {
            bone_tool::joints_with_override(model, &space, &at, override_ref)
        } else {
            joints
        };
        bone_overlay::paint_bones(
            &painter,
            &theme,
            &mapper,
            &drawn_joints,
            tool.bone.as_deref(),
            None,
        );
        if tool.mode == Mode::Bones
            && let Some(active_name) = tool.bone.as_deref()
            && let Some((o_world, h_world)) = bone_tool::rotation_handle(
                model,
                &space,
                active_name,
                radius_world,
                &at,
                override_ref,
            )
        {
            bone_overlay::paint_rotation_handle(&painter, &theme, &mapper, o_world, h_world);
        }

        // Top context bar with mode switcher, Mesh/Bone pickers, and weight tools.
        let mut ctx_action = None;
        overlay::context_bar(ui.ctx(), overlay_rect, |ui| {
            ctx_action = bone_overlay::options_inline(ui, model, tool, view);
        });
        if let Some(action) = ctx_action {
            match action {
                bone_overlay::ContextAction::NewRoot => {
                    tool.bone = None;
                    view.clear_selection();
                    view.touch();
                }
                bone_overlay::ContextAction::AutoWeight => {
                    if let Some(mesh) = tool.mesh.as_deref() {
                        ops.push(bone_tool::auto_weight(model, mesh, &at));
                    }
                }
                bone_overlay::ContextAction::NormalizeWeights => {
                    if let Some(mesh) = tool.mesh.as_deref() {
                        ops.push(bone_tool::normalize_weights(model, mesh));
                    }
                }
                bone_overlay::ContextAction::ClearWeights => {
                    if let Some(mesh) = tool.mesh.as_deref() {
                        ops.push(bone_tool::clear_weights(model, mesh));
                    }
                }
            }
        }
        if tool.mode == Mode::Weights {
            overlay::flyout(ui.ctx(), overlay_rect, |ui| {
                bone_overlay::brush_options(ui, tool);
            });
        }
        let hint_key = match tool.mode {
            Mode::Bones => "bone-hint-edit",
            Mode::Add => "bone-hint-add",
            Mode::Weights if target.is_none() => "bone-hint-weights-need-mesh",
            Mode::Weights => "bone-hint-weights",
        };
        let place = tool
            .bone
            .as_deref()
            .and_then(|b| crate::keyed::bone_place(model, b, &|id| at(id)));
        overlay::help(
            ui.ctx(),
            overlay_rect,
            &tr(ui.ctx(), hint_key),
            place.as_ref(),
        );
        (ops, Vec::new())
    }

    /// The deform path tool for one frame: pointer input, live preview, overlay, and top context bar.
    #[allow(clippy::too_many_arguments)]
    fn path_tool_frame(
        &mut self,
        ui: &Ui,
        response: &egui::Response,
        rect: Rect,
        overlay_rect: Rect,
        doc: &Document,
        view: &mut ViewState,
        drag: &DragAssignment,
        tool: &mut PathTool,
        size: (u32, u32),
    ) -> (Vec<Result<Op, ToolError>>, Vec<&'static str>) {
        let ops = Vec::new();
        let Some(scene) = &self.scene else {
            return (ops, Vec::new());
        };
        let ctx = ui.ctx().clone();
        let theme = Theme::get(&ctx);
        let painter = ui.painter_at(rect);
        let mapper = Mapper {
            origin: [rect.min.x, rect.min.y],
            size: [rect.width(), rect.height()],
            view: view
                .camera
                .view(fit_view(self.camera_bounds(), size.0, size.1)),
        };
        let model = doc.dispatcher.model();
        let target = resolve_path_target(model, view);
        let paths_before = view.deform_paths.clone();

        // Keep `active_path` aligned with the active target.
        if let Some(t) = &target {
            let active_matches = tool
                .active_path
                .and_then(|id| view.deform_paths.get(id))
                .is_some_and(|p| &p.target == t);
            if !active_matches {
                tool.selected_points.clear();
                tool.active_path = view.deform_paths.for_target(t).last().map(|p| p.id);
                if tool.active_path.is_none() {
                    tool.mode = PathMode::Add;
                }
            }
        } else {
            tool.active_path = None;
            tool.selected_points.clear();
        }

        let mut bar_changed = false;
        overlay::context_bar(&ctx, overlay_rect, |ui| {
            bar_changed = path_overlay::options_inline(
                ui,
                &mut view.deform_paths,
                tool,
                target.as_ref(),
            );
        });
        if bar_changed {
            if view.deform_paths != paths_before {
                self.path_local_before = Some(paths_before.clone());
            }
            view.touch();
        }

        let Some(target) = target else {
            overlay::help(&ctx, overlay_rect, &tr(&ctx, "path-pick"), None);
            return (ops, Vec::new());
        };

        let at = crate::keyed::values(model, view);
        let space = target.space(model, &at);
        let radius_world = (mapper.view[2] - mapper.view[0]).abs() * 0.05;

        // Paint faint target reference geometry (mesh boundary or warp cage).
        match &target {
            PathTarget::Mesh { name } => {
                selection_overlay::paint_hover(
                    &painter,
                    &theme,
                    &mapper,
                    scene,
                    std::slice::from_ref(name),
                );
            }
            PathTarget::Warp { name } => {
                if let Some(shape) = deformer_tool::Shape::of_at(model, name, radius_world, &at) {
                    deformer_overlay::paint_hover_shape(&painter, &theme, &mapper, &shape);
                }
            }
        }

        let (modifiers, escape, enter, space_down) = ui.input(|i| {
            (
                i.modifiers,
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::Enter),
                i.key_down(egui::Key::Space),
            )
        });
        let tool_input = !drag.modifier_down(modifiers)
            && !space_down
            && !matches!(self.drag_owner, DragOwner::Pan | DragOwner::ParamDrag);
        let arrow = |p: Option<egui::Pos2>| p.map(|p| [p.x, p.y]);
        let pressed = arrow(ui.input(|i| i.pointer.press_origin()));
        let now = arrow(response.interact_pointer_pos());
        let primary = PointerButton::Primary;

        match tool.mode {
            PathMode::Add => {
                if tool_input && response.hovered() && !response.dragged() {
                    ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
                }
                if escape {
                    if tool.active_path.is_some() {
                        tool.active_path = None;
                        tool.selected_points.clear();
                    }
                    tool.mode = PathMode::Edit;
                } else if enter && !ctx.text_edit_focused() {
                    tool.mode = PathMode::Edit;
                }
                if tool_input
                    && response.clicked_by(primary)
                    && let Some(p) = now
                {
                    let snapped_w = view.aids.snap_point(&mapper, mapper.to_model(p));
                    if let Ok(local) = space.point_from_world(snapped_w) {
                        let id = match tool.active_path.filter(|&id| {
                            view.deform_paths
                                .get(id)
                                .is_some_and(|path| path.target == target)
                        }) {
                            Some(id) => id,
                            None => {
                                let new_id = view
                                    .deform_paths
                                    .add_path(target.clone(), tool.default_width);
                                tool.active_path = Some(new_id);
                                new_id
                            }
                        };
                        if let Some(path) = view.deform_paths.get_mut(id) {
                            let idx = path.points.len();
                            path.points.push(local);
                            tool.selected_points.clear();
                            tool.selected_points.insert(idx);
                            view.touch();
                        }
                    }
                }
            }
            PathMode::Edit => {
                if escape {
                    if tool.is_dragging() {
                        tool.cancel();
                    } else {
                        tool.selected_points.clear();
                    }
                }
                if !ctx.text_edit_focused()
                    && !tool.selected_points.is_empty()
                    && let Some(id) = tool.active_path
                    && ui.input_mut(|i| {
                        i.consume_key(egui::Modifiers::NONE, egui::Key::Delete)
                            || i.consume_key(egui::Modifiers::NONE, egui::Key::Backspace)
                    })
                {
                    let mut remove_path = false;
                    if let Some(path) = view.deform_paths.get_mut(id) {
                        for &idx in tool.selected_points.iter().rev() {
                            if idx < path.points.len() {
                                path.points.remove(idx);
                            }
                        }
                        if path.points.len() < 2 {
                            remove_path = true;
                        }
                    }
                    tool.selected_points.clear();
                    if remove_path {
                        view.deform_paths.remove(id);
                        tool.active_path = None;
                    }
                    view.touch();
                }

                if tool_input
                    && response.hovered()
                    && !response.dragged()
                    && let Some(hover) = arrow(ui.input(|i| i.pointer.hover_pos()))
                {
                    if tool
                        .pick_point(&view.deform_paths, &target, &space, &mapper, hover)
                        .is_some()
                    {
                        ctx.set_cursor_icon(egui::CursorIcon::Move);
                    } else if tool
                        .pick_curve(&view.deform_paths, &target, &space, &mapper, hover)
                        .is_some()
                    {
                        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                }

                if tool_input
                    && response.drag_started_by(primary)
                    && let Some(pt) = pressed
                {
                    tool.press(
                        model,
                        &view.deform_paths,
                        &target,
                        &space,
                        &mapper,
                        pt,
                        modifiers.shift,
                        modifiers.alt,
                        &at,
                    );
                }
                if tool.is_dragging()
                    && response.dragged_by(primary)
                    && let Some(pt) = now
                {
                    let pt = match pressed {
                        Some(from) => view.aids.snap_drag(&mapper, from, pt),
                        None => pt,
                    };
                    tool.drag_to(pt);
                }
                if response.drag_stopped_by(primary)
                    && let Some(release) = tool.release(&space, &mapper)
                {
                    if release.op.is_some() {
                        // Editor commits the model op first, and updates `view.deform_paths`
                        // + undo delta only when the command succeeds.
                        self.path_releases.push(release);
                    } else if let Some(path) = view.deform_paths.get_mut(release.path_id) {
                        path.points = release.after_points;
                        view.touch();
                    }
                }
                if tool_input
                    && response.clicked_by(primary)
                    && let Some(pt) = now
                {
                    if let Some((pid, idx)) =
                        tool.pick_point(&view.deform_paths, &target, &space, &mapper, pt)
                    {
                        if tool.active_path != Some(pid) {
                            tool.active_path = Some(pid);
                            tool.selected_points.clear();
                        }
                        if modifiers.shift {
                            if !tool.selected_points.remove(&idx) {
                                tool.selected_points.insert(idx);
                            }
                        } else {
                            tool.selected_points.clear();
                            tool.selected_points.insert(idx);
                        }
                    } else if let Some((pid, insert_idx, local)) =
                        tool.pick_curve(&view.deform_paths, &target, &space, &mapper, pt)
                    {
                        tool.active_path = Some(pid);
                        if modifiers.command {
                            if let Some(path) = view.deform_paths.get_mut(pid) {
                                let at_idx = insert_idx.min(path.points.len());
                                path.points.insert(at_idx, local);
                                tool.selected_points.clear();
                                tool.selected_points.insert(at_idx);
                                view.touch();
                            }
                        } else {
                            tool.selected_points.clear();
                        }
                    } else if !modifiers.shift {
                        tool.selected_points.clear();
                    }
                }
            }
        }

        if view.deform_paths != paths_before && self.path_local_before.is_none() {
            self.path_local_before = Some(paths_before);
        }

        path_overlay::paint(
            &painter,
            &theme,
            &space,
            &mapper,
            &view.deform_paths,
            &target,
            tool,
        );

        let place = match &target {
            PathTarget::Mesh { name } => crate::keyed::mesh_place(model, name, &|id| at(id)),
            PathTarget::Warp { name } => crate::keyed::deformer_place(model, name, &|id| at(id)),
        };
        let hint_text = match tool.mode {
            PathMode::Add => tr(&ctx, "path-hint-add"),
            PathMode::Edit => with_mod(&ctx, "path-hint-edit"),
        };
        overlay::help(&ctx, overlay_rect, &hint_text, place.as_ref());
        (ops, Vec::new())
    }

    /// The mesh edit tool for one frame: pointer input, then the overlay.
    #[allow(clippy::too_many_arguments)]
    fn mesh_tool_frame(
        &self,
        ui: &Ui,
        response: &egui::Response,
        rect: Rect,
        overlay_rect: Rect,
        doc: &Document,
        view: &mut ViewState,
        drag: &DragAssignment,
        tool: &mut MeshTool,
        size: (u32, u32),
        keymap: &Keymap,
    ) -> (Vec<Result<Op, ToolError>>, Vec<&'static str>) {
        let mut ops = Vec::new();
        let mut actions = Vec::new();
        let Some(scene) = &self.scene else {
            return (ops, actions);
        };
        let theme = Theme::get(ui.ctx());
        let painter = ui.painter_at(rect);
        let mapper = Mapper {
            origin: [rect.min.x, rect.min.y],
            size: [rect.width(), rect.height()],
            view: view
                .camera
                .view(fit_view(self.camera_bounds(), size.0, size.1)),
        };
        let model = doc.dispatcher.model();
        let mesh = tool
            .mesh()
            .and_then(|n| Some((n.to_owned(), model.meshes().get(model.meshes().find(n)?)?)));
        // The vertices as drawn (deformers, keyforms and parameters applied) are
        // what the pointer meets; the stored ones are only for the commands.
        let shown: Vec<[f32; 2]> = mesh
            .as_ref()
            .map(|(n, m)| {
                scene
                    .drawn_positions(n)
                    .filter(|p| p.len() == m.positions.len())
                    .unwrap_or_else(|| m.positions.clone())
            })
            .unwrap_or_default();
        let at = crate::keyed::values(model, view);
        let space = mesh
            .as_ref()
            .and_then(|(_, m)| Space::of_at(model, m.parent, &at).ok())
            .unwrap_or(Space::Drawing);
        // What a drag changes: the keyform at the key the sliders are on, else the base shape.
        let stored: Vec<[f32; 2]> = mesh
            .as_ref()
            .and_then(|(n, _)| crate::keyed::mesh_stored(model, n, &at))
            .unwrap_or_default();
        let place = tool
            .mesh()
            .and_then(|n| crate::keyed::mesh_place(model, n, &at));
        // The edited mesh is drawn again above the veil so it stays bright.
        let focus = self
            .focus
            .as_ref()
            .filter(|_| self.focus_drawn && self.focus_mesh.as_deref() == tool.mesh())
            .map(|f| f.id);
        mesh_overlay::veil(&painter, &theme, rect, focus, view.camera.flip_x);
        let (modifiers, escape, space_down) = ui.input(|i| {
            (
                i.modifiers,
                i.key_pressed(egui::Key::Escape),
                i.key_down(egui::Key::Space),
            )
        });
        let arrow = |p: Option<egui::Pos2>| p.map(|p| [p.x, p.y]);
        // The press position: a drag is reported only after it has moved.
        let pressed = arrow(ui.input(|i| i.pointer.press_origin()));
        let now = arrow(response.interact_pointer_pos());
        let primary = PointerButton::Primary;
        let tool_input = !drag.modifier_down(modifiers)
            && !space_down
            && !matches!(self.drag_owner, DragOwner::Pan | DragOwner::ParamDrag);
        if let Some((name, mesh)) = &mesh {
            tool.sanitize(mesh.positions.len());
            tool.center = crate::mirror::center(model, &view.mirror_center);
            if tool_input && response.hovered() && !response.dragged() {
                if tool.pen {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
                } else if let Some(hover) = arrow(ui.input(|i| i.pointer.hover_pos())) {
                    match mesh_tool::hit_test_with_tuning(
                        &shown,
                        &mesh.indices,
                        &mapper,
                        hover,
                        tool.tuning,
                    ) {
                        Hit::Vertex(_) => ui.ctx().set_cursor_icon(egui::CursorIcon::Move),
                        Hit::Edge(_, _) => {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        Hit::Nothing => {}
                    }
                }
            }
            if escape {
                if view.grid_live {
                    view.grid_live_cancel = true;
                }
                tool.cancel();
            }
            if tool.pen {
                // The pen draws from the press vertex to the release point.
                if tool_input
                    && response.drag_started_by(primary)
                    && let Some(at) = pressed
                {
                    tool.pen_press(&shown, &mesh.indices, &mapper, at);
                }
                if tool_input
                    && response.drag_stopped_by(primary)
                    && let Some(at) = arrow(ui.input(|i| i.pointer.latest_pos()))
                    && let Some(g) = mesh_tool::geometry_of(model, name)
                {
                    let snapped = mapper.to_screen(view.aids.snap_point(&mapper, mapper.to_model(at)));
                    match tool.pen_click(name, &g, &shown, &mapper, snapped, &space) {
                        Ok(Some(op)) => ops.push(Ok(op)),
                        Ok(None) => {}
                        Err(e) => ops.push(Err(e)),
                    }
                }
                if response.secondary_clicked() {
                    tool.pen_end();
                }
            } else {
                if tool_input
                    && response.drag_started_by(primary)
                    && let Some(at) = pressed
                {
                    tool.lasso = modifiers.command;
                    tool.press(&shown, &mesh.indices, &mapper, at, modifiers.shift);
                }
                if self.drag_owner == DragOwner::Tool
                    && response.dragged_by(primary)
                    && let Some(at) = now
                {
                    // A move goes by grid steps with snapping on; a box does not.
                    let at = match pressed.filter(|_| tool.is_moving()) {
                        Some(from) => view.aids.snap_drag(&mapper, from, at),
                        None => at,
                    };
                    tool.drag(at);
                }
                if self.drag_owner == DragOwner::Tool
                    && response.drag_stopped_by(primary)
                    && let Some(op) =
                        tool.release_in_mesh(name, mesh, &stored, &shown, &mapper, &space)
                {
                    ops.push(Ok(op));
                }
            }
        }
        if tool_input
            && response.clicked_by(primary)
            && let Some(at) = now
        {
            if view.grid_live {
                view.grid_live_cancel = true;
            }
            let positions = &shown[..];
            let indices = mesh.as_ref().map_or(&[][..], |(_, m)| &m.indices[..]);
            let empty =
                mesh_tool::hit_test_with_tuning(positions, indices, &mapper, at, tool.tuning)
                    == Hit::Nothing;
            let model_at = mapper.to_model(at);
            let inside_active = mesh
                .as_ref()
                .is_some_and(|_| point_in_mesh(positions, indices, model_at));
            let picked = (empty
                && !inside_active
                && !modifiers.shift
                && !modifiers.command
                && !tool.pen)
                .then(|| {
                    mesh_tool::pick_drawn_all(
                        &scene.frame.draw_list(&scene.model),
                        model_at,
                    )
                    .into_iter()
                    .find(|n| !view.is_locked(&Selection::Mesh(n.clone())))
                })
                .flatten();
            match (&mesh, picked) {
                (Some((name, _)), Some(p)) if &p != name => {
                    view.select_only(Selection::Mesh(p));
                }
                (None, Some(p)) => {
                    view.select_only(Selection::Mesh(p));
                }
                (Some((name, _)), _) if tool.pen => {
                    if let Some(g) = mesh_tool::geometry_of(model, name) {
                        let snapped =
                            mapper.to_screen(view.aids.snap_point(&mapper, model_at));
                        match tool.pen_click(name, &g, &shown, &mapper, snapped, &space) {
                            Ok(Some(op)) => ops.push(Ok(op)),
                            Ok(None) => {}
                            Err(e) => ops.push(Err(e)),
                        }
                    }
                }
                (Some((name, _)), _) if modifiers.command => {
                    if let Some(g) = mesh_tool::geometry_of(model, name) {
                        let snapped =
                            mapper.to_screen(view.aids.snap_point(&mapper, model_at));
                        ops.push(tool.add_at_in(name, &g, &shown, &mapper, snapped, &space));
                    }
                }
                (Some(_), _) => tool.click(positions, indices, &mapper, at, modifiers.shift),
                (None, None) => {}
            }
        }
        if mesh.is_some() {
            overlay::flyout(ui.ctx(), overlay_rect, |ui| {
                actions.extend(mesh_overlay::grid_options(ui, tool));
                proportional_overlay::options(ui, &mut view.proportional);
            });
            tool.proportional = view.proportional;
        }
        // The right-click menu: a vertex or edge under the pointer is selected
        // first, so the menu acts on it. Right click is not used for panning.
        if let Some((_, m)) = &mesh {
            if response.secondary_clicked()
                && !tool.pen
                && let Some(at) = arrow(response.interact_pointer_pos())
            {
                tool.context_select(&shown, &m.indices, &mapper, at);
            }
            let ctx = ui.ctx().clone();
            response.context_menu(|ui| {
                // The pen ends a chain with a right click instead.
                if tool.pen {
                    ui.close();
                    return;
                }
                let shortcut = |a: &str| keymap.shortcut_text(&ctx, a);
                if let Some(action) =
                    mesh_overlay::menu_ui(ui, &MENU_ACTIONS, &|a| tool.menu_enabled(a), &shortcut)
                {
                    actions.push(action);
                    ui.close();
                }
            });
        }
        match &mesh {
            Some((_, m)) => {
                // The scene already shows the drag live, so `shown` is moved; the
                // overlay needs no preview offset of its own.
                mesh_overlay::paint(&painter, &theme, &mapper, &shown, &m.indices, tool, None);
                if tool.proportional.on {
                    let screen: Vec<egui::Pos2> = shown
                        .iter()
                        .map(|&p| {
                            let s = mapper.to_screen(p);
                            pos2(s[0], s[1])
                        })
                        .collect();
                    let moved: Vec<egui::Pos2> = tool
                        .vertices()
                        .iter()
                        .filter_map(|&v| screen.get(v as usize).copied())
                        .collect();
                    let weights = tool.drag_weights(&mapper);
                    proportional_overlay::paint(
                        &painter,
                        &theme,
                        tool.proportional.screen_radius(&mapper),
                        &moved,
                        weights.as_deref().map(|w| (&screen[..], w)),
                    );
                }
                if tool.pen {
                    mesh_overlay::pen_preview(
                        &painter,
                        &theme,
                        &mapper,
                        &shown,
                        tool,
                        response.hover_pos(),
                    );
                }
                let hint = if tool.pen {
                    "mesh-edit-pen-hint"
                } else {
                    "mesh-edit-hint"
                };
                overlay::help(
                    ui.ctx(),
                    overlay_rect,
                    &with_mod(ui.ctx(), hint),
                    place.as_ref(),
                );
            }
            None => overlay::help(ui.ctx(), overlay_rect, &tr(ui.ctx(), "mesh-edit-pick"), None),
        }
        (ops, actions)
    }

    /// Modifier + drag moves the assigned parameters (view state only).
    /// Returns a formatted HUD summary while actively dragging parameters.
    fn drag_parameters(
        &mut self,
        ui: &Ui,
        response: &egui::Response,
        doc: &Document,
        view: &mut ViewState,
        drag: &DragAssignment,
    ) -> Option<String> {
        if self.drag_owner != DragOwner::ParamDrag || !response.dragged_by(PointerButton::Primary) {
            return None;
        }
        let d = ui.input(|i| i.pointer.delta());
        let model = doc.dispatcher.model();
        let params = model.parameters();
        let updates = drag.drive([d.x, d.y], |name| {
            let p = params.get(params.find(name)?)?;
            Some((p.clone(), view.param(name, p)))
        });
        for (name, value) in &updates {
            if let Some(p) = params.find(name).and_then(|id| params.get(id)) {
                view.set_param(name, p, *value);
            }
        }
        self.wake();
        let parts: Vec<String> = [drag.x.as_ref(), drag.y.as_ref()]
            .into_iter()
            .flatten()
            .filter_map(|axis| {
                let p = params.get(params.find(&axis.parameter)?)?;
                Some(format!("{}: {:.2}", axis.parameter, view.param(&axis.parameter, p)))
            })
            .collect();
        (!parts.is_empty()).then(|| parts.join("  |  "))
    }

    /// Pan (trackpad scroll, middle drag, or Space + drag) and zoom (mouse wheel,
    /// pinch) the camera.
    fn navigate(
        &mut self,
        ui: &Ui,
        response: &egui::Response,
        rect: Rect,
        view: &mut ViewState,
        radius_wheel: bool,
    ) {
        let size = [rect.width(), rect.height()];
        let space = ui.input(|i| i.key_down(egui::Key::Space));
        let panning = self.drag_owner == DragOwner::Pan
            && (response.dragged_by(PointerButton::Middle)
                || response.dragged_by(PointerButton::Primary));
        if panning {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            let d = ui.input(|i| i.pointer.delta());
            view.camera.pan([d.x, d.y], size);
            view.touch();
            self.wake();
        } else if space && response.hovered() && self.drag_owner == DragOwner::None {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
        if radius_wheel {
            let wheel = ui.input(|i| i.smooth_scroll_delta.y);
            if wheel != 0.0 {
                view.proportional.scrolled(wheel);
                self.wake();
            }
        } else if response.hovered() {
            self.scroll = ui.input(|i| scroll_mode(&i.events, self.scroll));
            let (scroll, pinch, hover) =
                ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.pointer.hover_pos()));
            if self.scroll == Scroll::Pan && scroll != egui::Vec2::ZERO {
                view.camera.pan([scroll.x, scroll.y], size);
                view.touch();
                self.wake();
            }
            let wheel = if self.scroll == Scroll::Zoom {
                scroll.y
            } else {
                0.0
            };
            if view.grid_live && wheel != 0.0 {
                view.grid_wheel += wheel;
                while view.grid_wheel.abs() >= 40.0 {
                    view.grid_steps.push(view.grid_wheel.signum() as i32);
                    view.grid_wheel -= 40.0 * view.grid_wheel.signum();
                }
                self.wake();
                return;
            }
            let factor = (wheel * 0.002).exp() * pinch;
            if (factor - 1.0).abs() > 1e-4
                && let Some(p) = hover
            {
                let anchor = [
                    (p.x - rect.left()) / size[0].max(1.0),
                    (p.y - rect.top()) / size[1].max(1.0),
                ];
                view.camera.zoom_at(factor, anchor);
                view.touch();
                self.wake();
            }
        }
    }
}

/// The panel body: the viewport when there is a GPU and a project, else why not.
pub fn placeholder(ui: &mut Ui, has_doc: bool) {
    let key = if has_doc {
        "viewport-no-gpu"
    } else {
        "app-no-project"
    };
    hint(ui, tr(ui.ctx(), key));
}

/// A note in the corner that only part of the model is drawn.
fn paint_solo_badge(ui: &Ui, rect: Rect, view: &mut ViewState) {
    let name = match &view.solo {
        Some(
            Selection::Part(n) | Selection::Mesh(n) | Selection::Warp(n) | Selection::Rotation(n),
        ) => n.as_str(),
        _ => return,
    };
    let text = format!("{}: {name}", tr(ui.ctx(), "viewport-solo"));
    if overlay::status_closable(ui.ctx(), rect, &text, &tr(ui.ctx(), "viewport-solo-end")) {
        view.solo = None;
        view.touch();
    }
}

/// What is behind the picture: nothing (the theme's surface), a flat colour, or a
/// GPU-tiled checker texture (2×2 texels repeated at 16pt per cell).
fn paint_background(painter: &egui::Painter, rect: Rect, background: crate::options::Background) {
    use crate::options::Background;
    match background {
        Background::Theme => {}
        Background::White => {
            painter.rect_filled(rect, 0.0, egui::Color32::WHITE);
        }
        Background::Black => {
            painter.rect_filled(rect, 0.0, egui::Color32::BLACK);
        }
        Background::Checker => {
            const CELL: f32 = 16.0;
            let ctx = painter.ctx();
            let id = egui::Id::unique("tsukumoe-checker-tex");
            let tex = ctx
                .data(|d| d.get_temp::<egui::TextureHandle>(id))
                .unwrap_or_else(|| {
                    let light = egui::Color32::from_gray(204);
                    let dark = egui::Color32::from_gray(153);
                    let image = egui::ColorImage {
                        size: [2, 2],
                        source_size: egui::vec2(2.0, 2.0),
                        pixels: vec![dark, light, light, dark],
                    };
                    let options = egui::TextureOptions {
                        magnification: egui::TextureFilter::Nearest,
                        minification: egui::TextureFilter::Nearest,
                        wrap_mode: egui::TextureWrapMode::Repeat,
                        mipmap_mode: None,
                    };
                    let handle = ctx.load_texture("tsukumoe-checker", image, options);
                    ctx.data_mut(|d| d.insert_temp(id, handle.clone()));
                    handle
                });
            let uv = Rect::from_min_max(
                pos2(0.0, 0.0),
                pos2(rect.width() / (CELL * 2.0), rect.height() / (CELL * 2.0)),
            );
            painter.image(tex.id(), rect, uv, egui::Color32::WHITE);
        }
    }
}

/// Returns whether `at` (drawing space) lies inside any triangle of `(positions, indices)`.
fn point_in_mesh(positions: &[[f32; 2]], indices: &[u32], at: [f32; 2]) -> bool {
    let side = |a: [f32; 2], b: [f32; 2]| (b[0] - a[0]) * (at[1] - a[1]) - (b[1] - a[1]) * (at[0] - a[0]);
    indices.as_chunks::<3>().0.iter().any(|t| {
        let (Some(&a), Some(&b), Some(&c)) = (
            positions.get(t[0] as usize),
            positions.get(t[1] as usize),
            positions.get(t[2] as usize),
        ) else {
            return false;
        };
        let s = [side(a, b), side(b, c), side(c, a)];
        s.iter().all(|&x| x >= 0.0) || s.iter().all(|&x| x <= 0.0)
    })
}

/// Resolves the active Deform Path target (a Mesh or Warp deformer) from the selection.
fn resolve_path_target(model: &Model, view: &ViewState) -> Option<PathTarget> {
    match view.selection() {
        Some(Selection::Mesh(n)) if model.meshes().find(n).is_some() => {
            return Some(PathTarget::Mesh { name: n.clone() });
        }
        Some(Selection::Warp(n)) if model.warps().find(n).is_some() => {
            return Some(PathTarget::Warp { name: n.clone() });
        }
        _ => {}
    }
    if let Some(n) = view.last_mesh()
        && model.meshes().find(&n).is_some()
    {
        return Some(PathTarget::Mesh { name: n });
    }
    if let Some(n) = view.last_warp()
        && model.warps().find(&n).is_some()
    {
        return Some(PathTarget::Warp { name: n });
    }
    None
}

/// Whether a deformer is currently visible, unlocked, and permitted by any active solo.
fn is_deformer_selectable(model: &Model, view: &ViewState, sel: &Selection) -> bool {
    if view.is_locked(sel) {
        return false;
    }
    let (part_id, dref) = match sel {
        Selection::Warp(n) => {
            let Some(id) = model.warps().find(n) else {
                return false;
            };
            let Some(w) = model.warps().get(id) else {
                return false;
            };
            (w.part, DeformerRef::Warp(id))
        }
        Selection::Rotation(n) => {
            let Some(id) = model.rotations().find(n) else {
                return false;
            };
            let Some(r) = model.rotations().get(id) else {
                return false;
            };
            (r.part, DeformerRef::Rotation(id))
        }
        _ => return false,
    };
    // Part (and all ancestor parts) must be visible.
    let mut cur = Some(part_id);
    for _ in 0..32 {
        let Some(pid) = cur else { break };
        let Some(p) = model.parts().get(pid) else {
            break;
        };
        if !p.visible {
            return false;
        }
        cur = p.parent;
    }
    // Check solo constraint when active.
    if let Some(solo) = &view.solo {
        match solo {
            Selection::Part(p) => {
                let Some(root) = model.parts().find(p) else {
                    return false;
                };
                let mut cur = Some(part_id);
                let mut inside = false;
                for _ in 0..32 {
                    let Some(pid) = cur else { break };
                    if pid == root {
                        inside = true;
                        break;
                    }
                    cur = model.parts().get(pid).and_then(|x| x.parent);
                }
                if !inside {
                    return false;
                }
            }
            Selection::Warp(n) | Selection::Rotation(n) => {
                let root = model
                    .warps()
                    .find(n)
                    .map(DeformerRef::Warp)
                    .or_else(|| model.rotations().find(n).map(DeformerRef::Rotation));
                let Some(root) = root else {
                    return false;
                };
                let mut cur = Some(dref);
                let mut under = false;
                for _ in 0..32 {
                    let Some(r) = cur else { break };
                    if r == root {
                        under = true;
                        break;
                    }
                    cur = match r {
                        DeformerRef::Warp(id) => model.warps().get(id).and_then(|w| w.parent),
                        DeformerRef::Rotation(id) => {
                            model.rotations().get(id).and_then(|rot| rot.parent)
                        }
                    };
                }
                if !under {
                    return false;
                }
            }
            Selection::Mesh(_) => return false,
            _ => {}
        }
    }
    true
}

/// Collects shapes of all visible, unlocked deformers except `active_name`.
fn collect_inactive_deformers(
    model: &Model,
    view: &ViewState,
    active_name: Option<&str>,
    radius: f32,
    param_at: &dyn Fn(ParameterId) -> f32,
) -> Vec<deformer_tool::Shape> {
    let mut out = Vec::new();
    for (_, name, _) in model.warps().iter() {
        if active_name == Some(name) {
            continue;
        }
        if is_deformer_selectable(model, view, &Selection::Warp(name.to_owned()))
            && let Some(shape) = deformer_tool::Shape::of_at(model, name, radius, param_at)
        {
            out.push(shape);
        }
    }
    for (_, name, _) in model.rotations().iter() {
        if active_name == Some(name) {
            continue;
        }
        if is_deformer_selectable(model, view, &Selection::Rotation(name.to_owned()))
            && let Some(shape) = deformer_tool::Shape::of_at(model, name, radius, param_at)
        {
            out.push(shape);
        }
    }
    out
}

/// Chooses which candidate in `hits` Select mode hovers and picks.
///
/// Always returns `hits[0]` when moving to a new position so hover and click
/// never disagree; cycles through overlapping candidates only on repeated plain
/// clicks at the same spot.
fn resolve_select_pick(
    hits: &[Selection],
    current: Option<&Selection>,
    same_spot: bool,
) -> Option<Selection> {
    if hits.is_empty() {
        return None;
    }
    if same_spot
        && hits.len() > 1
        && let Some(cur) = current
        && let Some(i) = hits.iter().position(|h| h == cur)
    {
        return Some(hits[(i + 1) % hits.len()].clone());
    }
    Some(hits[0].clone())
}

/// Ordered candidate selections under `at` (screen points) respecting `view.select_filter`.
fn select_candidates(
    model: &Model,
    scene: &Scene,
    view: &ViewState,
    mapper: &Mapper,
    at: [f32; 2],
    radius: f32,
    param_at: &dyn Fn(ParameterId) -> f32,
) -> Vec<Selection> {
    let mut out = Vec::new();
    let mut push_unique = |sel: Selection| {
        if !out.contains(&sel) {
            out.push(sel);
        }
    };
    let want_bones = matches!(view.select_filter, SelectFilter::All | SelectFilter::Bone);
    let want_deformers = matches!(
        view.select_filter,
        SelectFilter::All | SelectFilter::Deformer
    );
    let want_meshes = matches!(view.select_filter, SelectFilter::All | SelectFilter::Mesh);

    if want_bones {
        let space = bone_tool::space_of(model, view.last_mesh().as_deref(), param_at);
        let joints = bone_tool::joints(model, &space, param_at);
        let mut bone_hits: Vec<(Selection, f32)> = joints
            .iter()
            .filter_map(|j| {
                let sel = Selection::Bone(j.name.clone());
                if view.is_locked(&sel) {
                    return None;
                }
                let s = mapper.to_screen(j.at);
                let d = (s[0] - at[0]).hypot(s[1] - at[1]);
                (d <= view.tuning.vertex_radius).then_some((sel, d))
            })
            .collect();
        bone_hits.sort_by(|a, b| a.1.total_cmp(&b.1));
        for (sel, _) in bone_hits {
            push_unique(sel);
        }
    }

    let mut direct_deformers = Vec::new();
    let mut interior_deformers = Vec::new();
    if want_deformers {
        for (sel, direct) in deformer_tool::pick_deformers_all_at(
            model,
            mapper,
            at,
            radius,
            view.tuning.vertex_radius,
            param_at,
            &|sel| is_deformer_selectable(model, view, sel),
        ) {
            if direct {
                direct_deformers.push(sel);
            } else {
                interior_deformers.push(sel);
            }
        }
    }

    // Direct hits on rotation handles/arms or warp borders take priority over meshes.
    for sel in direct_deformers {
        push_unique(sel);
    }

    if want_meshes {
        for name in mesh_tool::pick_drawn_all(
            &scene.frame.draw_list(&scene.model),
            mapper.to_model(at),
        ) {
            let sel = Selection::Mesh(name);
            if !view.is_locked(&sel) {
                push_unique(sel);
            }
        }
    }

    for sel in interior_deformers {
        push_unique(sel);
    }

    out
}

/// Builds a synthetic [`crate::tree_model::Row`] directly from `model` for
/// right-click menus in the viewport so menus work even for deformers or
/// meshes inside collapsed / filtered tree folders.
fn synthetic_row(model: &Model, item: &Selection) -> Option<crate::tree_model::Row> {
    use crate::tree_model::{Kind, Row};
    match item {
        Selection::Part(name) => {
            let id = model.parts().find(name)?;
            let p = model.parts().get(id)?;
            Some(Row {
                depth: 0,
                kind: Kind::Part,
                name: name.clone(),
                visible: Some(p.visible),
                dimmed: !p.visible,
                parent: None,
                chain: Vec::new(),
                part: None,
                expandable: false,
                open: true,
                bound: false,
            })
        }
        Selection::Mesh(name) => {
            let id = model.meshes().find(name)?;
            let m = model.meshes().get(id)?;
            let parent = m.parent.and_then(|r| deformer_tool::name_of(model, r));
            let part = model.parts().name(m.part).map(str::to_owned);
            Some(Row {
                depth: 0,
                kind: Kind::Mesh,
                name: name.clone(),
                visible: Some(m.visible),
                dimmed: !m.visible,
                parent,
                chain: Vec::new(),
                part,
                expandable: false,
                open: false,
                bound: m.keyforms.is_some(),
            })
        }
        Selection::Warp(name) => {
            let id = model.warps().find(name)?;
            let w = model.warps().get(id)?;
            let parent = w.parent.and_then(|r| deformer_tool::name_of(model, r));
            let part = model.parts().name(w.part).map(str::to_owned);
            Some(Row {
                depth: 0,
                kind: Kind::Warp,
                name: name.clone(),
                visible: None,
                dimmed: false,
                parent,
                chain: Vec::new(),
                part,
                expandable: false,
                open: false,
                bound: w.keyforms.is_some(),
            })
        }
        Selection::Rotation(name) => {
            let id = model.rotations().find(name)?;
            let r = model.rotations().get(id)?;
            let parent = r.parent.and_then(|d| deformer_tool::name_of(model, d));
            let part = model.parts().name(r.part).map(str::to_owned);
            Some(Row {
                depth: 0,
                kind: Kind::Rotation,
                name: name.clone(),
                visible: None,
                dimmed: false,
                parent,
                chain: Vec::new(),
                part,
                expandable: false,
                open: false,
                bound: r.keyforms.is_some(),
            })
        }
        Selection::Glue(name) => {
            let id = model.glues().find(name)?;
            let g = model.glues().get(id)?;
            Some(Row {
                depth: 0,
                kind: Kind::Glue,
                name: name.clone(),
                visible: None,
                dimmed: false,
                parent: None,
                chain: Vec::new(),
                part: None,
                expandable: false,
                open: false,
                bound: g.keyforms.is_some(),
            })
        }
        Selection::Bone(_) => None,
    }
}

fn point_in_lasso(ring: &[[f32; 2]], p: [f32; 2]) -> bool {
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

/// A hint whose `{ $mod }` is the platform's command key as the user sees it
/// (⌘ or Ctrl).
fn with_mod(ctx: &egui::Context, key: &str) -> String {
    let name = ctx.format_modifiers(egui::Modifiers::COMMAND);
    tr_args(ctx, key, &[("mod", Arg::from(name.as_str()))])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scroll(unit: MouseWheelUnit, source: MouseWheelSource) -> Event {
        Event::MouseWheel {
            unit,
            delta: egui::vec2(0.0, 1.0),
            phase: egui::TouchPhase::Move,
            source,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn a_trackpad_pans_and_a_wheel_zooms() {
        use MouseWheelSource::*;
        use MouseWheelUnit::*;
        // macOS reports the device; a trackpad can scroll in points or lines
        for unit in [Point, Line] {
            assert_eq!(
                scroll_mode(&[scroll(unit, Trackpad)], Scroll::Zoom),
                Scroll::Pan
            );
            assert_eq!(
                scroll_mode(&[scroll(unit, Momentum)], Scroll::Zoom),
                Scroll::Pan
            );
            assert_eq!(
                scroll_mode(&[scroll(unit, Wheel)], Scroll::Pan),
                Scroll::Zoom
            );
        }
        // elsewhere the unit decides
        assert_eq!(
            scroll_mode(&[scroll(Point, Unknown)], Scroll::Zoom),
            Scroll::Pan
        );
        assert_eq!(
            scroll_mode(&[scroll(Line, Unknown)], Scroll::Pan),
            Scroll::Zoom
        );
        assert_eq!(
            scroll_mode(&[scroll(Page, Unknown)], Scroll::Pan),
            Scroll::Zoom
        );
    }

    #[test]
    fn the_mode_stays_while_a_scroll_glides_without_new_events() {
        use MouseWheelSource::*;
        use MouseWheelUnit::*;
        assert_eq!(scroll_mode(&[], Scroll::Pan), Scroll::Pan);
        assert_eq!(scroll_mode(&[], Scroll::Zoom), Scroll::Zoom);
        // the latest wheel event of the frame decides
        let mixed = [scroll(Line, Wheel), scroll(Point, Trackpad)];
        assert_eq!(scroll_mode(&mixed, Scroll::Zoom), Scroll::Pan);
    }

    #[test]
    fn select_candidates_picks_deformers_and_respects_filter_and_locks() {
        use tsukumoe_core::command::Command;
        let mut m = Model::new();
        m.apply(Command::AddPart {
            name: "P".into(),
            parent: None,
        })
        .unwrap();
        m.apply(Command::AddWarpDeformer {
            name: "W".into(),
            part: "P".into(),
            parent: None,
            rows: 1,
            columns: 1,
            base_points: vec![[0.0, 0.0], [10.0, 0.0], [0.0, 10.0], [10.0, 10.0]],
        })
        .unwrap();
        let tri = vec![[2.0, 2.0], [8.0, 2.0], [2.0, 8.0]];
        m.apply(Command::AddMesh {
            name: "M".into(),
            part: "P".into(),
            positions: tri.clone(),
            uvs: tri,
            indices: vec![0, 1, 2],
        })
        .unwrap();
        let mut scene = Scene::new(&m).unwrap();
        scene.advance(0.0);
        let mapper = Mapper {
            origin: [0.0, 0.0],
            size: [100.0, 100.0],
            view: [0.0, 0.0, 10.0, 10.0],
        };
        let mut view = ViewState::default();
        let param_at = crate::keyed::values(&m, &view);
        // Inside both mesh M and warp W -> All returns [Mesh(M), Warp(W)] so clicks cycle both.
        let center = mapper.to_screen([3.0, 3.0]);
        let hits = select_candidates(&m, &scene, &view, &mapper, center, 1.0, &param_at);
        assert_eq!(
            hits,
            vec![Selection::Mesh("M".into()), Selection::Warp("W".into())]
        );
        // On warp border -> direct border hit picks Warp(W) first.
        let border = mapper.to_screen([0.0, 5.0]);
        let hits = select_candidates(&m, &scene, &view, &mapper, border, 1.0, &param_at);
        assert_eq!(hits, vec![Selection::Warp("W".into())]);
        // Filter = Deformer -> skips mesh even at center.
        view.select_filter = SelectFilter::Deformer;
        let hits = select_candidates(&m, &scene, &view, &mapper, center, 1.0, &param_at);
        assert_eq!(hits, vec![Selection::Warp("W".into())]);
        // Locking W hides it from picking.
        view.toggle_lock(Selection::Warp("W".into()));
        let hits = select_candidates(&m, &scene, &view, &mapper, center, 1.0, &param_at);
        assert!(hits.is_empty());
        // synthetic_row builds rows for Warp even without Parts panel visibility.
        assert!(synthetic_row(&m, &Selection::Warp("W".into())).is_some());
        assert!(synthetic_row(&m, &Selection::Mesh("M".into())).is_some());
    }

    #[test]
    fn resolve_select_pick_matches_hover_and_cycles_only_at_same_spot() {
        let hits = vec![
            Selection::Mesh("Hair".into()),
            Selection::Mesh("Face".into()),
            Selection::Warp("HeadWarp".into()),
        ];
        // Moving to a new spot while another overlapping item is selected must
        // pick the topmost candidate (`hits[0]`), matching what hover highlights.
        assert_eq!(
            resolve_select_pick(&hits, Some(&Selection::Mesh("Face".into())), false),
            Some(Selection::Mesh("Hair".into()))
        );
        assert_eq!(
            resolve_select_pick(&hits, Some(&Selection::Warp("HeadWarp".into())), false),
            Some(Selection::Mesh("Hair".into()))
        );
        // Repeated clicks at the exact same spot cycle through the stack.
        assert_eq!(
            resolve_select_pick(&hits, Some(&Selection::Mesh("Hair".into())), true),
            Some(Selection::Mesh("Face".into()))
        );
        assert_eq!(
            resolve_select_pick(&hits, Some(&Selection::Mesh("Face".into())), true),
            Some(Selection::Warp("HeadWarp".into()))
        );
        assert_eq!(
            resolve_select_pick(&hits, Some(&Selection::Warp("HeadWarp".into())), true),
            Some(Selection::Mesh("Hair".into()))
        );
    }
}
