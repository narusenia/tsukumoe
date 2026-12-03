// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The editor's state and its window layout: menus, workspace tabs, the dock
//! with the standard panels, dialogs and the status line. It knows nothing of
//! eframe's window, so a test can drive it with a harness.

use std::path::{Path, PathBuf};

use crate::actions::{self, ACTIONS, Tool};
use crate::atlas::Atlas;
use crate::bone_tool::BoneTool;
use crate::confirm::{Confirm, KINDS, Kind};
use crate::deformer_ops::{self, Target};
use crate::deformer_tool::DeformerTool;
use crate::drag::{AxisTarget, DragAssignment, Modifier};
use crate::menu;
use crate::mesh_tool::{self, MeshTool, Op, ToolError};
use crate::options::Options;
use crate::panels::palette::Palette;
use crate::panels::{
    bones, expressions, history, inspector, keys, model_settings, parameters, physics, splash,
    timeline, titlebar, tree, viewport,
};
use crate::picker::{FilePicker, PickKind, PickRequest};
use crate::pie::{Entry, PieConfig};
use crate::tree_model::{self, TreeView};
use crate::tree_ops;
use eframe::egui_wgpu::RenderState;
use egui::{Context, Ui};
use tsukumoe_ui::dock::{self, PanelHost, TabStyle};
use tsukumoe_ui::{
    Arg, Icon, Keymap, Toasts, Tone, Variant, button, checkbox, hint, label, text_input, tr,
    tr_args,
};

use crate::panels::viewport::Viewport;
use crate::project::{Document, Recent};
use crate::psd_import::{PsdImport, RowKind, Stage};
use crate::settings;
use crate::view::{Selection, ViewState};
use crate::workspace::{Layouts, Preset, Workspace};

const LAYOUTS_FILE: &str = "layouts.json";
const STATE_FILE: &str = "state.json";
const TREE_FILE: &str = "tree.json";
const KEYMAP_FILE: &str = "keymap.json";
const DRAG_FILE: &str = "drag.json";
const PIE_FILE: &str = "pie.json";
const CONFIRM_FILE: &str = "confirm.json";
const OPTIONS_FILE: &str = "options.json";

mod settings_dialog;
use settings_dialog::SettingsState;
pub use settings_dialog::SettingsTab;

mod commands;
mod dialogs;
mod document_ops;
mod panels_host;
#[cfg(test)]
mod tests;

pub use dialogs::{Dialog, Pending, Then, UnsavedAction};
use document_ops::ExportJob;
use panels_host::Panels;

/// Who owns the active live edit being coalesced into one undo step.
#[derive(Clone, Debug, PartialEq, Eq)]
enum LiveOwner {
    Inspector(String),
    MeshGrid(String),
}

/// Stored before/after control points of one deform-path edit tied to a model command.
type PathDelta = (
    u64,
    Vec<tsukumoe_core::elements::Point>,
    Vec<tsukumoe_core::elements::Point>,
);

pub struct Editor {
    pub doc: Option<Document>,
    pub workspace: Workspace,
    pub layouts: Layouts,
    pub recent: Recent,
    /// Where the editor's settings are saved; `None` without a home folder.
    pub settings_dir: Option<PathBuf>,
    pub dialog: Option<Dialog>,
    pub toasts: Toasts,
    pub view: ViewState,
    pub palette: Palette,
    pub keymap: Keymap,
    pub drag: DragAssignment,
    pub confirm: Confirm,
    pub options: Options,
    /// The live edit under way (its owner and the dispatcher revision after its last step).
    live_edit: Option<(LiveOwner, u64)>,
    /// The owner of a live edit the model refused: the rest of that drag is skipped.
    live_blocked: Option<LiveOwner>,
    /// The last mesh or deformer action run, for `edit.repeat`.
    last_repeatable: Option<String>,
    /// The mesh a grid was just laid on and its shape before: +/- and the wheel re-lay it as one undo step.
    grid_live: Option<(String, tsukumoe_core::mesh_edit::Geometry)>,
    /// When the project was last auto-saved (or opened), and the dispatcher revision then.
    autosave: (std::time::Instant, Option<u64>),
    /// Language, theme and density, shared with the host's `preferences.json`.
    pub prefs: tsukumoe_ui::Preferences,
    /// The per-user settings folder (`preferences.json` lives here); `None` in tests.
    pub config_dir: Option<PathBuf>,
    /// The tree panels' state of each workspace (the open one is in `view`),
    /// and what was last written to `tree.json`.
    trees: [(TreeView, TreeView); 2],
    trees_saved: String,
    trees_rev: Option<(u64, u64)>,
    options_dirty: bool,
    drag_dirty: bool,
    export_job: Option<ExportJob>,
    /// How the dock writes its tab headings; saved with the editor's state.
    pub tab_style: TabStyle,
    /// The mesh edit tool's selection and drag; view state, not model.
    pub mesh_tool: MeshTool,
    /// The deformer tool's selection and drag; view state, not model.
    pub deformer_tool: DeformerTool,
    pub bone_tool: BoneTool,
    pub path_tool: crate::deform_path::PathTool,
    /// The view aids as the project has them, to write only on a change.
    aids_saved: crate::view_aids::ViewAids,
    /// The deform paths as the project has them, to write only on a change.
    paths_saved: crate::deform_path::DeformPaths,
    /// Per-command deform-path point deltas aligned with `doc.dispatcher.log()`
    /// so undo, redo, and history jumps restore curve control points in lockstep
    /// with mesh/warp deformations.
    path_deltas: Vec<Option<PathDelta>>,
    /// Last observed `doc.dispatcher.cursor()` for replaying `path_deltas`.
    last_history_cursor: usize,
    /// Undo stack for pure deform-path edits (point placement/insertion/deletion/Alt-drag)
    /// that did not emit a model command, tagged with the dispatcher cursor at edit time.
    path_local_undo: Vec<(usize, crate::deform_path::DeformPaths)>,
    /// Redo stack for pure deform-path edits.
    path_local_redo: Vec<(usize, crate::deform_path::DeformPaths)>,
    pub pie_config: PieConfig,
    /// Whether the system draws the menus (macOS), leaving only the tabs here.
    pub native_menu: bool,
    /// The open pie menu, while its key is held.
    pie: Option<tsukumoe_ui::PieMenu>,
    /// Whether the pointer was over the viewport last frame (a keymap context).
    viewport_hovered: bool,
    /// The window title last sent to the OS.
    window_title: String,
    viewport: Option<Viewport>,
    /// Set when the viewport must be rebuilt on the next frame (with `rs` available to free textures).
    viewport_stale: bool,
    layouts_dirty: bool,
    /// How files and folders are chosen; replaced by a scripted one in tests.
    pub picker: Box<dyn FilePicker>,
    /// The folder the last file dialog was used in; where the next one starts.
    pub last_dir: Option<PathBuf>,
    /// Actions that need a file dialog, run by [`Editor::process_pending`]
    /// where the window handle is at hand.
    pending: Vec<String>,
    /// The document that was open when a new project from a PSD was started,
    /// kept until the import is confirmed so that cancelling brings it back.
    stash: Option<Document>,
    /// Set once the user confirms closing despite unsaved changes (or saved).
    allow_close: bool,
    /// The dialog ID that already received initial focus, so `request_focus()` fires once.
    last_dialog_id: Option<&'static str>,
}

impl Editor {
    /// Loads the saved layouts and state from `settings_dir`; anything missing
    /// or damaged gives the defaults.
    pub fn new(settings_dir: Option<PathBuf>) -> Self {
        let read = |name| {
            settings_dir
                .as_deref()
                .and_then(|d| settings::read(d, name))
        };
        let layouts = read(LAYOUTS_FILE).map_or_else(Layouts::default, |t| Layouts::from_json(&t));
        let state: serde_json::Value = read(STATE_FILE)
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let keymap = read(KEYMAP_FILE)
            .and_then(|t| Keymap::from_json(&t).ok())
            .unwrap_or_else(actions::cubism_compatible);
        let drag =
            read(DRAG_FILE).map_or_else(DragAssignment::default, |t| DragAssignment::from_json(&t));
        let confirm = read(CONFIRM_FILE).map_or_else(Confirm::default, |t| Confirm::from_json(&t));
        let options = read(OPTIONS_FILE).map_or_else(Options::default, |t| Options::from_json(&t));
        let pie_config =
            read(PIE_FILE).map_or_else(PieConfig::default, |t| PieConfig::from_json(&t));
        let tree_file: serde_json::Value = read(TREE_FILE)
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let mut editor = Self {
            doc: None,
            workspace: serde_json::from_value(state["workspace"].clone())
                .ok()
                .filter(|w| Workspace::SHOWN.contains(w))
                .unwrap_or_default(),
            layouts,
            recent: Recent::from_json(&state["recent"]),
            settings_dir,
            dialog: None,
            toasts: Toasts::default(),
            view: ViewState::default(),
            palette: Palette::default(),
            keymap,
            drag,
            confirm,
            options,
            live_edit: None,
            live_blocked: None,
            last_repeatable: None,
            grid_live: None,
            autosave: (std::time::Instant::now(), None),
            prefs: Default::default(),
            config_dir: None,
            trees: Default::default(),
            trees_saved: String::new(),
            trees_rev: None,
            options_dirty: false,
            drag_dirty: false,
            export_job: None,
            tab_style: state["tab_style"]
                .as_str()
                .and_then(TabStyle::from_key)
                .unwrap_or_default(),
            mesh_tool: MeshTool::default(),
            deformer_tool: DeformerTool::default(),
            bone_tool: BoneTool::default(),
            path_tool: crate::deform_path::PathTool::default(),
            aids_saved: Default::default(),
            paths_saved: Default::default(),
            path_deltas: Vec::new(),
            last_history_cursor: 0,
            path_local_undo: Vec::new(),
            path_local_redo: Vec::new(),
            pie_config,
            native_menu: false,
            pie: None,
            viewport_hovered: false,
            window_title: String::new(),
            viewport: None,
            viewport_stale: false,
            layouts_dirty: false,
            picker: crate::picker::default_picker(),
            last_dir: state["last_dir"].as_str().map(PathBuf::from),
            pending: Vec::new(),
            stash: None,
            allow_close: false,
            last_dialog_id: None,
        };
        for (i, w) in Workspace::ALL.iter().enumerate() {
            let saved = &tree_file[w.key()];
            editor.trees[i] = (
                TreeView::from_json(&saved["parts"]),
                TreeView::from_json(&saved["deformers"]),
            );
        }
        editor.load_tree_views();
        editor.trees_saved = editor.tree_json();
        editor
    }

    fn workspace_index(&self) -> usize {
        Workspace::ALL
            .iter()
            .position(|w| *w == self.workspace)
            .unwrap_or(0)
    }

    /// Takes the open workspace's tree state into the view.
    fn load_tree_views(&mut self) {
        let (parts, deformers) = self.trees[self.workspace_index()].clone();
        self.view.parts = parts;
        self.view.deformers = deformers;
    }

    /// Puts the view's tree state back into the open workspace's slot.
    fn store_tree_views(&mut self) {
        let i = self.workspace_index();
        self.trees[i] = (self.view.parts.clone(), self.view.deformers.clone());
    }

    /// The tree state of every workspace as the file holds it.
    fn tree_json(&self) -> String {
        let mut file = serde_json::Map::new();
        for (i, w) in Workspace::ALL.iter().enumerate() {
            let (parts, deformers) = &self.trees[i];
            file.insert(
                w.key().to_owned(),
                serde_json::json!({"parts": parts.to_json(), "deformers": deformers.to_json()}),
            );
        }
        serde_json::to_string_pretty(&serde_json::Value::Object(file)).unwrap_or_default()
    }

    /// Writes the tree state when it changed (not while a mouse button is down).
    fn save_trees(&mut self, ctx: &Context) {
        if ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        let doc_rev = self.doc.as_ref().map(|d| (d.id, d.dispatcher.revision()));
        let i = self.workspace_index();
        let view_changed =
            self.trees[i].0 != self.view.parts || self.trees[i].1 != self.view.deformers;
        if !view_changed && doc_rev == self.trees_rev {
            return;
        }
        self.trees_rev = doc_rev;
        if let Some(doc) = &self.doc {
            let model = doc.dispatcher.model();
            self.view.parts.prune(model, tree_model::Panel::Parts);
            self.view
                .deformers
                .prune(model, tree_model::Panel::Deformers);
        }
        self.store_tree_views();
        let json = self.tree_json();
        if json == self.trees_saved {
            return;
        }
        if let Some(dir) = &self.settings_dir
            && let Err(e) = settings::write(dir, TREE_FILE, &json)
        {
            self.toasts.push(ctx, Tone::Error, e);
        }
        self.trees_saved = json;
    }

    fn persist_state(&self) -> Result<(), String> {
        let Some(dir) = &self.settings_dir else {
            return Ok(());
        };
        let state = serde_json::json!({
            "workspace": self.workspace,
            "recent": self.recent.to_json(),
            "last_dir": self.last_dir,
            "tab_style": self.tab_style.key(),
        });
        settings::write(
            dir,
            STATE_FILE,
            &serde_json::to_string_pretty(&state).unwrap_or_default(),
        )
    }

    fn persist_layouts(&mut self) -> Result<(), String> {
        self.layouts_dirty = false;
        match &self.settings_dir {
            Some(dir) => settings::write(dir, LAYOUTS_FILE, &self.layouts.to_json()),
            None => Ok(()),
        }
    }

    pub fn submit(&mut self, ctx: &Context, command: tsukumoe_core::command::Command) -> bool {
        self.submit_labeled(ctx, command, None)
    }

    /// [`Self::submit`] with a history name for the command.
    pub fn submit_labeled(
        &mut self,
        ctx: &Context,
        command: tsukumoe_core::command::Command,
        label: Option<String>,
    ) -> bool {
        self.submit_inner(ctx, command, label, false)
    }

    /// One moment of an inspector edit that goes on while a field is dragged
    /// or typed into. `key` names the field. Each change is applied at once; it
    /// replaces the previous step of the same edit, so the edit is one undo
    /// step. `command` is `None` when the edit ended without a further change.
    pub fn submit_live(
        &mut self,
        ctx: &Context,
        command: Option<tsukumoe_core::command::Command>,
        key: String,
        ended: bool,
    ) {
        self.submit_live_owned(ctx, command, None, LiveOwner::Inspector(key), ended);
    }

    fn submit_live_owned(
        &mut self,
        ctx: &Context,
        command: Option<tsukumoe_core::command::Command>,
        label: Option<String>,
        owner: LiveOwner,
        ended: bool,
    ) {
        let blocked = self.live_blocked.as_ref() == Some(&owner);
        let revision = self.doc.as_ref().map(|d| d.dispatcher.revision());
        let amend = self
            .live_edit
            .as_ref()
            .is_some_and(|(k, r)| *k == owner && Some(*r) == revision);
        if ended {
            if self.live_edit.as_ref().is_some_and(|(k, _)| *k == owner) {
                self.live_edit = None;
            }
            if blocked {
                self.live_blocked = None;
            }
        }
        let Some(command) = command else { return };
        if blocked {
            return;
        }
        if self.submit_inner(ctx, command, label, amend) {
            self.live_edit = (!ended)
                .then(|| self.doc.as_ref().map(|d| (owner, d.dispatcher.revision())))
                .flatten();
        } else if !ended {
            // The model refused it (off a key, say): say so once, not on every frame.
            self.live_edit = None;
            self.live_blocked = Some(owner);
        }
    }

    fn submit_inner(
        &mut self,
        ctx: &Context,
        command: tsukumoe_core::command::Command,
        label: Option<String>,
        amend: bool,
    ) -> bool {
        let Some(doc) = self.doc.as_mut() else {
            return false;
        };
        // An edit of a shape with keyforms goes to the key the sliders are on.
        let command = {
            let model = doc.dispatcher.model();
            let at = crate::keyed::values(model, &self.view);
            match crate::keyed::retarget(model, &at, command) {
                Ok(command) => command,
                Err(refusal) => {
                    let text = match &refusal {
                        crate::keyed::Refusal::OffKey(label) => {
                            format!("{} ({label})", tr(ctx, refusal.key()))
                        }
                        crate::keyed::Refusal::ShapeChange(name) => {
                            format!("{}: {name}", tr(ctx, refusal.key()))
                        }
                    };
                    self.toasts.push(ctx, Tone::Error, text);
                    return false;
                }
            }
        };
        let applied = if amend {
            doc.dispatcher.amend_labeled(command, label)
        } else {
            doc.dispatcher.submit_labeled(command, label)
        };
        match applied {
            Ok(()) => {
                if !amend {
                    let cursor = doc.dispatcher.cursor();
                    self.path_deltas.truncate(cursor.saturating_sub(1));
                    self.path_deltas.push(None);
                    self.last_history_cursor = cursor;
                    self.path_local_undo.retain(|(c, _)| *c <= cursor);
                    self.path_local_redo.clear();
                }
                true
            }
            Err(e) => {
                self.toasts.push(ctx, Tone::Error, e);
                false
            }
        }
    }

    fn save_keymap(&mut self, ctx: &Context) {
        if let Some(dir) = &self.settings_dir
            && let Err(e) = settings::write(dir, KEYMAP_FILE, &self.keymap.to_json(ctx))
        {
            self.toasts.push(ctx, Tone::Error, e);
        }
    }

    /// Draws the open pie menu; the key's release picks the item under the
    /// pointer (or cancels at the center).
    fn pie_frame(&mut self, ctx: &Context) {
        let Some(pie) = self.pie.as_mut() else {
            return;
        };
        let released = match self.keymap.shortcut("view.pie-menu") {
            Some(s) => ctx.input(|i| i.key_released(s.logical_key)),
            None => true,
        };
        match pie.show(ctx, released) {
            tsukumoe_ui::PieEvent::Open => {}
            tsukumoe_ui::PieEvent::Chosen(action) => {
                self.pie = None;
                self.run_action(ctx, &action);
            }
            tsukumoe_ui::PieEvent::Cancelled => self.pie = None,
        }
    }

    /// Opens the command palette anchored near the top-center of the window.
    pub fn open_palette(&mut self, ctx: &Context) {
        let screen = ctx.content_rect();
        let at = egui::pos2(screen.center().x - 220.0, screen.top() + 56.0);
        self.palette.open_at(at);
    }

    /// Applies a deform-path drag that carries a model command, mutating
    /// `view.deform_paths` and recording its undo delta only when the command succeeds.
    pub fn apply_path_deform(
        &mut self,
        ctx: &Context,
        release: crate::deform_path::PathRelease,
    ) -> bool {
        let Some((command, label)) = release.op else {
            return false;
        };
        if !self.submit_labeled(ctx, command, Some(label)) {
            return false;
        }
        if let Some(path) = self.view.deform_paths.get_mut(release.path_id) {
            path.points = release.after_points.clone();
            self.view.touch();
        }
        if let Some(idx) = self.last_history_cursor.checked_sub(1)
            && let Some(slot) = self.path_deltas.get_mut(idx)
        {
            *slot = Some((release.path_id, release.before_points, release.after_points));
        }
        self.path_local_redo.clear();
        true
    }

    /// Records a pure deform-path edit (add/insert/delete/Alt-drag) for local Ctrl+Z/Ctrl+Y.
    pub fn record_path_local_edit(&mut self, before: crate::deform_path::DeformPaths) {
        let cursor = self
            .doc
            .as_ref()
            .map_or(0, |d| d.dispatcher.cursor());
        self.path_local_undo.push((cursor, before));
        self.path_local_redo.clear();
    }

    pub fn can_undo(&self) -> bool {
        let Some(doc) = self.doc.as_ref() else {
            return false;
        };
        let cursor = doc.dispatcher.cursor();
        doc.dispatcher.can_undo()
            || (self.view.tool == Tool::Path
                && self.path_local_undo.last().is_some_and(|(c, _)| *c == cursor))
    }

    pub fn can_redo(&self) -> bool {
        let Some(doc) = self.doc.as_ref() else {
            return false;
        };
        let cursor = doc.dispatcher.cursor();
        doc.dispatcher.can_redo()
            || (self.view.tool == Tool::Path
                && self.path_local_redo.last().is_some_and(|(c, _)| *c == cursor))
    }

    pub fn undo(&mut self) -> bool {
        if self.view.tool == Tool::Path
            && let Some(cursor) = self.doc.as_ref().map(|d| d.dispatcher.cursor())
            && self.path_local_undo.last().is_some_and(|(c, _)| *c == cursor)
            && let Some((_, prev)) = self.path_local_undo.pop()
        {
            self.path_local_redo
                .push((cursor, std::mem::replace(&mut self.view.deform_paths, prev)));
            self.path_tool.sanitize(&self.view.deform_paths);
            self.view.touch();
            return true;
        }
        let changed = self.doc.as_mut().is_some_and(|d| d.dispatcher.undo());
        if changed {
            self.sanitize_after_model_change();
        }
        changed
    }

    pub fn redo(&mut self) -> bool {
        if self.view.tool == Tool::Path
            && let Some(cursor) = self.doc.as_ref().map(|d| d.dispatcher.cursor())
            && self.path_local_redo.last().is_some_and(|(c, _)| *c == cursor)
            && let Some((_, next)) = self.path_local_redo.pop()
        {
            self.path_local_undo
                .push((cursor, std::mem::replace(&mut self.view.deform_paths, next)));
            self.path_tool.sanitize(&self.view.deform_paths);
            self.view.touch();
            return true;
        }
        let changed = self.doc.as_mut().is_some_and(|d| d.dispatcher.redo());
        if changed {
            self.sanitize_after_model_change();
        }
        changed
    }

    /// Drops stale selection, solo, parameter focus, glue source, live edit,
    /// and tool vertex/handle references after undo, redo, or history jump.
    pub fn sanitize_after_model_change(&mut self) {
        self.live_edit = None;
        self.live_blocked = None;
        self.grid_live = None;
        self.view.grid_live = false;
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let cursor = doc.dispatcher.cursor();
        let prev = self.last_history_cursor;
        if cursor < prev {
            for idx in (cursor..prev).rev() {
                if let Some(Some((path_id, before_pts, _))) = self.path_deltas.get(idx)
                    && let Some(path) = self.view.deform_paths.get_mut(*path_id)
                {
                    path.points = before_pts.clone();
                    self.view.touch();
                }
            }
        } else if cursor > prev {
            for idx in prev..cursor {
                if let Some(Some((path_id, _, after_pts))) = self.path_deltas.get(idx)
                    && let Some(path) = self.view.deform_paths.get_mut(*path_id)
                {
                    path.points = after_pts.clone();
                    self.view.touch();
                }
            }
        }
        self.last_history_cursor = cursor;
        let model = doc.dispatcher.model();
        let exists = |s: &Selection| match s {
            Selection::Part(n) => model.parts().find(n).is_some(),
            Selection::Mesh(n) => model.meshes().find(n).is_some(),
            Selection::Warp(n) => model.warps().find(n).is_some(),
            Selection::Rotation(n) => model.rotations().find(n).is_some(),
            Selection::Glue(n) => model.glues().find(n).is_some(),
            Selection::Bone(n) => model.bones().find(n).is_some(),
        };
        let selected = self.view.selected();
        let kept: Vec<Selection> = selected.iter().filter(|s| exists(s)).cloned().collect();
        if kept.len() != selected.len() {
            self.view.select_all(kept);
        }
        if self.view.solo.as_ref().is_some_and(|s| !exists(s)) {
            self.view.solo = None;
            self.view.touch();
        }
        if self.view.anchor.as_ref().is_some_and(|s| !exists(s)) {
            self.view.anchor = None;
        }
        if self
            .view
            .param_focus
            .as_deref()
            .is_some_and(|n| model.parameters().find(n).is_none())
        {
            self.view.param_focus = None;
        }
        if self
            .view
            .param_dialog
            .as_deref()
            .is_some_and(|n| model.parameters().find(n).is_none())
        {
            self.view.param_dialog = None;
        }
        if self
            .view
            .param_source
            .as_deref()
            .is_some_and(|n| model.parameters().find(n).is_none())
        {
            self.view.param_source = None;
        }
        if let Some((mesh_name, verts)) = &mut self.view.glue_source {
            if let Some(m) = model
                .meshes()
                .find(mesh_name)
                .and_then(|id| model.meshes().get(id))
            {
                let count = m.positions.len() as u32;
                verts.retain(|&v| v < count);
                if verts.is_empty() {
                    self.view.glue_source = None;
                }
            } else {
                self.view.glue_source = None;
            }
        }
        self.mesh_tool.sanitize_model(model);
        self.deformer_tool.sanitize_model(model);
        self.bone_tool.sanitize_model(model);
        self.view.deform_paths.retain_existing(model);
        self.path_tool.sanitize(&self.view.deform_paths);
    }

    pub fn switch_workspace(&mut self, workspace: Workspace) {
        if self.workspace != workspace {
            self.store_tree_views();
            self.workspace = workspace;
            self.load_tree_views();
            let _ = self.persist_state();
        }
    }

    pub fn apply_preset(&mut self, preset: Preset) {
        self.layouts.apply_preset(self.workspace, preset);
        self.layouts_dirty = true;
    }

    fn report(&mut self, ctx: &Context, result: Result<(), String>, ok: Option<String>) {
        match result {
            Ok(()) => {
                if let Some(text) = ok {
                    self.toasts.push(ctx, Tone::Success, text);
                }
            }
            Err(e) => self.toasts.push(ctx, Tone::Error, e),
        }
    }

    /// One frame of the whole editor window.
    /// `rs` is the wgpu state for the viewport; without it the viewport says so.
    pub fn ui(&mut self, ui: &mut Ui, rs: Option<&RenderState>) {
        let ctx = ui.ctx().clone();
        self.prefs.sync_system(&ctx);
        if !ctx.input(|i| i.pointer.any_down()) {
            if self.options_dirty {
                self.save_options(&ctx);
            }
            if self.drag_dirty {
                self.save_drag(&ctx);
            }
        }
        self.poll_export_job(&ctx);
        if (self.viewport_stale || self.doc.is_none())
            && let Some(mut vp) = self.viewport.take()
            && let Some(rs) = rs
        {
            vp.cleanup(rs);
        }
        self.viewport_stale = false;
        if ctx.input(|i| i.viewport().close_requested())
            && !self.allow_close
            && self.doc.as_ref().is_some_and(Document::dirty)
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if !matches!(self.dialog, Some(Dialog::UnsavedChanges(_))) {
                self.dialog = Some(Dialog::UnsavedChanges(UnsavedAction::Close));
            }
        }
        let tuning = crate::options::Tuning::from(&self.options);
        self.view.tuning = tuning;
        self.mesh_tool.tuning = tuning;
        self.deformer_tool.tuning = tuning;
        self.bone_tool.tuning = tuning;
        self.path_tool.tuning = tuning;
        self.autosave_tick(&ctx);
        if let Some(doc) = &mut self.doc {
            doc.dispatcher
                .set_history_limit(self.options.history_limit as usize);
            timeline::tick(&ctx, doc.dispatcher.model(), &mut self.view);
        }
        let viewport_hovered = self.viewport_hovered;
        let active: &[&str] = if viewport_hovered {
            match self.view.tool {
                Tool::Select => &["viewport", "viewport:select"],
                Tool::Mesh => &["viewport", "viewport:mesh"],
                Tool::Deformer => &["viewport", "viewport:deformer"],
                Tool::Path => &["viewport", "viewport:path"],
                Tool::Bone => &["viewport", "viewport:bone"],
            }
        } else {
            &[]
        };
        self.viewport_hovered = false;
        if self.view.grid_live_cancel || self.view.tool != Tool::Mesh {
            self.view.grid_live_cancel = false;
            self.grid_live = None;
        }
        for step in std::mem::take(&mut self.view.grid_steps) {
            self.nudge_grid(&ctx, step);
        }
        self.view.grid_live = self.grid_live.is_some();
        // A dialog is modal: shortcuts wait until it is closed.
        // While hovering the viewport, Space is reserved for canvas panning so
        // `timeline.play-toggle` does not hijack Space+drag.
        if self.dialog.is_none() && !self.palette.is_open() && self.view.param_dialog.is_none() {
            for action in self.keymap.triggered(&ctx, active) {
                if viewport_hovered
                    && action == "timeline.play-toggle"
                    && ctx.input(|i| i.key_down(egui::Key::Space))
                {
                    continue;
                }
                self.run_action(&ctx, &action);
            }
        }
        self.pie_frame(&ctx);
        let maximized = titlebar::is_maximized(&ctx);
        egui::Panel::top("tsukumoe-menu").show(ui, |ui| self.menu_bar(ui, maximized));
        if let Some(op) = titlebar::frame(&ctx, titlebar::CHROME, maximized) {
            ctx.send_viewport_cmd(titlebar::command(op, maximized));
        }
        self.sync_window_title(&ctx);
        egui::Panel::bottom("tsukumoe-status").show(ui, |ui| self.status_bar(ui));
        egui::CentralPanel::default().show(ui, |ui| {
            let mut layout = self.layouts.current(self.workspace).clone();
            let before = layout.clone();
            dock::show(ui, &mut layout, &mut Panels { editor: self, rs });
            if layout != before {
                *self.layouts.current_mut(self.workspace) = layout;
                self.layouts_dirty = true;
            }
        });
        self.dialogs(&ctx);
        match self.palette.show_with_context(&ctx, &self.keymap, self.doc.is_some()) {
            Some(crate::panels::palette::Out::Action(action)) => {
                self.run_action(&ctx, &action);
            }
            Some(crate::panels::palette::Out::Command(command)) => drop(self.submit(&ctx, command)),
            None => {}
        }
        self.save_trees(&ctx);
        // Writing while a divider is dragged would spam the disk.
        if self.layouts_dirty && !ctx.input(|i| i.pointer.any_down()) {
            let result = self.persist_layouts();
            self.report(&ctx, result, None);
        }
        self.toasts.show(&ctx);
    }
}
