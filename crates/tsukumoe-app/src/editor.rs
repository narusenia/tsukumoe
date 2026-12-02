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

pub enum Dialog {
    Open(String),
    SaveAs(String),
    SaveLayout(String),
    ConfirmPreset(Preset),
    /// A deletion waiting for a yes.
    Confirm(Box<Pending>),
    /// The settings: look, drag, pie menu, deletion confirmations, shortcuts.
    Settings(Box<SettingsState>),
    /// File > Import PSD.
    PsdImport(Box<PsdImport>),
    /// A folder for a new project (the path-input form of File > New).
    NewProject(String),
    /// A PSD and a folder for a new project (the path-input form).
    NewFromPsd(String, String),
    /// Where to save as a folder project (the path-input form).
    SaveAsFolder(String),
    /// Where to write the runtime file (the path-input form of File > Export).
    Export(String),
    /// File > Export found problems in the model; nothing is written.
    ExportProblems(Vec<String>),
    /// A motion file to import (the path-input form of the timeline's import).
    ImportMotion(String),
    /// A PNG file to keep as the reference image (the path-input form).
    Reference(String),
    /// Where to write the frames of the timeline's motion (the path-input form).
    ExportFrames(String),
    /// Unsaved changes guard before closing or replacing the open document.
    UnsavedChanges(UnsavedAction),
    /// A newer `.autosave` was found when opening a project.
    RecoverAutosave {
        path: PathBuf,
        autosave: PathBuf,
    },
}

/// What proceeds after the user resolves [`Dialog::UnsavedChanges`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnsavedAction {
    Close,
    Action(String),
}

/// What a confirmed deletion does.
pub enum Then {
    Tree(Vec<Selection>),
    Param(Op),
    Mesh(Op),
}

/// A deletion that asked first: what it is about, and what to do on yes.
pub struct Pending {
    kind: Kind,
    /// The names it is about, already translated and joined.
    what: String,
    /// How many elements go, when that is more than what is named.
    count: Option<usize>,
    then: Then,
    /// The "don't ask again" box.
    skip: bool,
    /// Drawn at least once: the focus has been put on Cancel.
    shown: bool,
}

/// A background PNG/video frame export task.
struct ExportJob {
    total: usize,
    done: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    rx: std::sync::mpsc::Receiver<Result<(usize, bool), String>>,
}

/// Who owns the active live edit being coalesced into one undo step.
#[derive(Clone, Debug, PartialEq, Eq)]
enum LiveOwner {
    Inspector(String),
    MeshGrid(String),
}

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
    /// The view aids as the project has them, to write only on a change.
    aids_saved: crate::view_aids::ViewAids,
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
            aids_saved: Default::default(),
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

    pub fn open(&mut self, path: &Path) -> Result<(), String> {
        match Document::open(path) {
            Ok(doc) => self.install_document(doc, path),
            Err(e) => {
                self.recent.remove(path);
                let _ = self.persist_state();
                Err(e)
            }
        }
    }

    /// Opens an autosave snapshot as a recovered copy of `path`.
    pub fn open_from_autosave(&mut self, path: &Path, autosave: &Path) -> Result<(), String> {
        let doc = Document::open_from_autosave(path, autosave)?;
        self.install_document(doc, path)
    }

    fn install_document(&mut self, doc: Document, path: &Path) -> Result<(), String> {
        let links = doc.param_links();
        let aids = doc.view_aids();
        self.doc = Some(doc);
        self.store_tree_views();
        self.view = ViewState::default();
        self.view.param_links = links;
        self.view.aids = aids.clone();
        self.aids_saved = aids;
        self.load_tree_views();
        self.mesh_tool = MeshTool::default();
        self.deformer_tool = DeformerTool::default();
        self.bone_tool = BoneTool::default();
        self.recent.push(path);
        self.persist_state()
    }

    /// Writes the parameter links of the view into the project's files.
    fn save_links(&mut self) {
        if let Some(doc) = self.doc.as_mut() {
            doc.set_param_links(&self.view.param_links);
        }
    }

    pub fn save(&mut self) -> Result<(), String> {
        self.doc.as_mut().map_or(Ok(()), Document::save)
    }

    pub fn save_as(&mut self, path: &Path) -> Result<(), String> {
        let Some(doc) = self.doc.as_mut() else {
            return Ok(());
        };
        doc.save_to(path)?;
        self.recent.push(path);
        self.persist_state()
    }

    /// The single entry for UI edits: sends `command` to the dispatcher and
    /// shows a failure as an error toast (the model stays as it was).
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
            Ok(()) => true,
            Err(e) => {
                self.toasts.push(ctx, Tone::Error, e);
                false
            }
        }
    }

    /// Sends the result of a mesh tool operation, or shows why it failed.
    pub fn apply_mesh_op(&mut self, ctx: &Context, op: Result<Op, ToolError>) {
        match op {
            Ok((command, label)) => {
                self.submit_labeled(ctx, command, Some(label));
            }
            Err(e) => self.toasts.push(ctx, Tone::Error, tr(ctx, e.key())),
        }
    }

    /// The elements the selection names, for making a deformer around them: a
    /// mesh, every mesh under a part, or a deformer.
    fn deformer_targets(&self) -> Vec<Target> {
        let Some(doc) = &self.doc else {
            return Vec::new();
        };
        let model = doc.dispatcher.model();
        let mut out: Vec<Target> = Vec::new();
        for item in self.view.selected() {
            let found = match item {
                Selection::Mesh(n) => vec![Target::Mesh(n)],
                Selection::Warp(n) | Selection::Rotation(n) => vec![Target::Deformer(n)],
                Selection::Part(n) => tree_model::meshes_under_part(model, &n)
                    .into_iter()
                    .map(Target::Mesh)
                    .collect(),
                Selection::Glue(_) | Selection::Bone(_) => Vec::new(),
            };
            for t in found {
                if !out.contains(&t) {
                    out.push(t);
                }
            }
        }
        out
    }

    /// Makes a warp or a rotation deformer around the selection and selects it.
    fn run_deformer_action(&mut self, ctx: &Context, action: &str) {
        let targets = self.deformer_targets();
        let Some(doc) = &self.doc else {
            return;
        };
        let model = doc.dispatcher.model();
        let warp = action == "deformer.create-warp";
        let result = if warp {
            let (rows, columns) = match self.deformer_tool.grid_auto {
                true => deformer_ops::auto_grid_of(model, &targets).unwrap_or((4, 4)),
                false => self.deformer_tool.grid,
            };
            deformer_ops::create_warp(model, &targets, rows, columns)
        } else {
            deformer_ops::create_rotation(model, &targets)
        };
        match result {
            Ok((command, label)) => {
                let name = label.rsplit(": ").next().unwrap_or_default().to_owned();
                if self.submit_labeled(ctx, command, Some(label)) {
                    self.view.select_only(if warp {
                        Selection::Warp(name)
                    } else {
                        Selection::Rotation(name)
                    });
                    self.view.tool = Tool::Deformer;
                    self.view.touch();
                }
            }
            Err(e) => self.toasts.push(ctx, Tone::Error, tr(ctx, e.key())),
        }
    }

    /// Sets the opacity of the keyform of a deformer the sliders are on, or
    /// says that they are not on a key.
    pub fn set_deformer_opacity(&mut self, ctx: &Context, name: &str, opacity: f32) {
        let Some(doc) = &self.doc else { return };
        let model = doc.dispatcher.model();
        let at = crate::keyed::values(model, &self.view);
        match crate::keyed::deformer_opacity_command(model, name, &at, opacity) {
            Ok(Some(command)) => {
                self.submit_labeled(ctx, command, Some(format!("deformer_opacity: {name}")));
            }
            Ok(None) => {}
            Err(refusal) => {
                let crate::keyed::Refusal::OffKey(label) = &refusal else {
                    return;
                };
                let text = format!("{} ({label})", tr(ctx, refusal.key()));
                self.toasts.push(ctx, Tone::Error, text);
            }
        }
    }

    /// What the parameter panel asked for, sent through the one door. A
    /// rename carries the slider value and the focus to the new name.
    pub fn apply_parameter_out(&mut self, ctx: &Context, out: parameters::Out) {
        match out {
            parameters::Out::Op((command, label)) => {
                let deleted = match &command {
                    tsukumoe_core::command::Command::Batch { commands } => {
                        commands.iter().find_map(|c| match c {
                            tsukumoe_core::command::Command::RemoveParameter { name } => {
                                Some(name.clone())
                            }
                            _ => None,
                        })
                    }
                    _ => None,
                };
                if self.submit_labeled(ctx, command, Some(label))
                    && let Some(name) = deleted
                {
                    self.view.forget_param(&name);
                    self.save_links();
                }
            }
            parameters::Out::Confirm(kind, name, op) => {
                self.ask(ctx, kind, name, None, Then::Param(op));
            }
            parameters::Out::Rename { from, to } => {
                let command = tsukumoe_core::command::Command::RenameParameter {
                    name: from.clone(),
                    new_name: to.clone(),
                };
                if self.submit_labeled(ctx, command, Some(format!("param_rename: {from} -> {to}")))
                {
                    self.view.rename_param(&from, &to);
                    self.save_links();
                    // Drivers' expressions were rewritten; anything outside the editor was not.
                    let text = tr(ctx, "tree-rename-external");
                    self.toasts.push(ctx, Tone::Neutral, text);
                }
            }
            parameters::Out::Links(links) => {
                self.view.param_links = links;
                self.save_links();
            }
            parameters::Out::Error(key) => self.toasts.push(ctx, Tone::Error, tr(ctx, key)),
        }
    }

    /// What the timeline asked for, sent through the one door.
    pub fn apply_timeline_out(&mut self, ctx: &Context, out: timeline::Out) {
        match out {
            timeline::Out::Command(command, label) => {
                self.submit_labeled(ctx, command, Some(label));
            }
            timeline::Out::Error(key) => self.toasts.push(ctx, Tone::Error, tr(ctx, key)),
            timeline::Out::Import if self.picker.is_native() => {
                self.pending.push("timeline.import-motion".to_owned());
            }
            timeline::Out::Import => self.dialog = Some(Dialog::ImportMotion(String::new())),
        }
    }

    /// Starts exporting the timeline's motion into `dir` on a background thread
    /// so the UI stays responsive and can show progress / cancel.
    fn start_export_frames(&mut self, ctx: &Context, dir: &Path) {
        if self.export_job.is_some() {
            return;
        }
        let Some(doc) = self.doc.as_ref() else { return };
        let model = doc.dispatcher.model();
        let Some((name, motion)) = self.view.timeline.current(model) else {
            return self
                .toasts
                .push(ctx, Tone::Error, tr(ctx, "frames-no-motion"));
        };
        let name = name.to_owned();
        let fps = motion.fps;
        let total = crate::frames_export::frame_count(motion);
        let prepared = match crate::frames_export::prepare(model, doc.project(), motion) {
            Ok(p) => p,
            Err(e) => {
                self.toasts.push(ctx, Tone::Error, e);
                return;
            }
        };
        let dir = dir.to_path_buf();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let done_bg = done.clone();
        let cancel_bg = cancel.clone();
        let ctx_bg = ctx.clone();
        std::thread::spawn(move || {
            let res = (|| -> Result<(usize, bool), String> {
                std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                let count =
                    prepared.render_cancellable(Some(&cancel_bg), Some(&done_bg), |k, png| {
                        let path = dir.join(crate::frames_export::frame_name(&name, k));
                        std::fs::write(&path, png).map_err(|e| format!("{}: {e}", path.display()))
                    })?;
                let video = crate::frames_export::ffmpeg_available();
                if video {
                    crate::frames_export::encode(&dir, &name, fps)?;
                }
                Ok((count, video))
            })();
            let _ = tx.send(res);
            ctx_bg.request_repaint();
        });
        self.export_job = Some(ExportJob {
            total,
            done,
            cancel,
            rx,
        });
    }

    /// Polls any active background frame export and shows a progress/cancel dialog.
    fn poll_export_job(&mut self, ctx: &Context) {
        let Some(job) = self.export_job.as_ref() else {
            return;
        };
        match job.rx.try_recv() {
            Ok(result) => {
                let cancelled = job.cancel.load(std::sync::atomic::Ordering::Relaxed);
                self.export_job = None;
                match result {
                    Ok((count, video)) => {
                        let key = if video {
                            "frames-exported-video"
                        } else {
                            "frames-exported"
                        };
                        self.toasts.push(
                            ctx,
                            Tone::Success,
                            tr_args(ctx, key, &[("count", Arg::from(count))]),
                        );
                    }
                    Err(_) if cancelled => {}
                    Err(e) => self.toasts.push(ctx, Tone::Error, e),
                }
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.export_job = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                let done = job.done.load(std::sync::atomic::Ordering::Relaxed);
                let total = job.total.max(1);
                let mut open = true;
                let title = tr(ctx, "dialog-export-frames-title");
                let cancel_flag = job.cancel.clone();
                tsukumoe_ui::dialog(ctx, "dialog-export-progress", &title, &mut open, |ui| {
                    let frac = (done as f32 / total as f32).clamp(0.0, 1.0);
                    tsukumoe_ui::progress(ui, frac);
                    hint(ui, format!("{done} / {total}"));
                    ui.add_space(6.0);
                    if button(ui, &tr(ctx, "dialog-cancel"), Variant::Secondary).clicked() {
                        cancel_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                });
                if !open {
                    cancel_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
            }
        }
    }

    /// Writes the timeline's motion into `dir` as a PNG sequence, and as a video
    /// when `ffmpeg` is there.
    pub fn export_frames(&mut self, ctx: &Context, dir: &Path) {
        let Some(doc) = self.doc.as_ref() else { return };
        let model = doc.dispatcher.model();
        let Some((name, motion)) = self.view.timeline.current(model) else {
            return self
                .toasts
                .push(ctx, Tone::Error, tr(ctx, "frames-no-motion"));
        };
        let (name, motion) = (name.to_owned(), motion.clone());
        let write = || -> Result<(usize, bool), String> {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let count = crate::frames_export::render(model, doc.project(), &motion, |k, png| {
                let path = dir.join(crate::frames_export::frame_name(&name, k));
                std::fs::write(&path, png).map_err(|e| format!("{}: {e}", path.display()))
            })?;
            let video = crate::frames_export::ffmpeg_available();
            if video {
                crate::frames_export::encode(dir, &name, motion.fps)?;
            }
            Ok((count, video))
        };
        match write() {
            Ok((count, video)) => {
                let key = if video {
                    "frames-exported-video"
                } else {
                    "frames-exported"
                };
                self.toasts.push(
                    ctx,
                    Tone::Success,
                    tr_args(ctx, key, &[("count", Arg::from(count))]),
                );
            }
            Err(e) => self.toasts.push(ctx, Tone::Error, e),
        }
    }

    /// Reads a motion file and adds it to the open model as a new motion.
    /// Keeps the PNG at `path` in the project as the reference image and shows it.
    pub fn load_reference(&mut self, ctx: &Context, path: &Path) {
        let read = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()));
        let result = read.and_then(|bytes| {
            let texture =
                reference_texture(ctx, &bytes).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok((bytes, texture))
        });
        match result {
            Ok((bytes, texture)) => {
                if let Some(doc) = self.doc.as_mut() {
                    doc.set_reference_image(Some(bytes));
                    self.view.reference = Some(crate::view::ReferenceTexture(texture));
                    self.view.reference_tried = true;
                    self.view.aids.reference = Some(crate::view_aids::Reference::default());
                    self.view.aids_open = true;
                    self.sync_aids();
                }
            }
            Err(e) => self.toasts.push(ctx, Tone::Error, e),
        }
    }

    /// Drops the reference image from the view and the project.
    pub fn remove_reference(&mut self) {
        if let Some(doc) = self.doc.as_mut() {
            doc.set_reference_image(None);
        }
        self.view.reference = None;
        self.view.reference_tried = true;
        self.view.aids.reference = None;
        self.sync_aids();
    }

    /// Reads the project's reference image once, when the view first needs it.
    pub fn show_reference(&mut self, ctx: &Context) {
        if self.view.reference_tried {
            return;
        }
        self.view.reference_tried = true;
        let texture = self
            .doc
            .as_ref()
            .and_then(|d| d.reference_image())
            .and_then(|bytes| reference_texture(ctx, bytes).ok());
        self.view.reference = texture.map(crate::view::ReferenceTexture);
        if self.view.reference.is_none() {
            self.view.aids.reference = None;
        }
    }

    /// Writes the view aids into the project when they changed.
    pub fn sync_aids(&mut self) {
        if self.view.aids != self.aids_saved {
            if let Some(doc) = self.doc.as_mut() {
                doc.set_view_aids(&self.view.aids);
            }
            self.aids_saved = self.view.aids.clone();
        }
    }

    pub fn import_motion(&mut self, ctx: &Context, path: &Path) {
        let Some(doc) = self.doc.as_ref() else { return };
        let read = std::fs::read_to_string(path)
            .map_err(|e| e.to_string())
            .and_then(|text| crate::motion_import::parse(&text))
            .map_err(|e| format!("{}: {e}", path.display()));
        let file = match read {
            Ok(file) => file,
            Err(e) => return self.toasts.push(ctx, Tone::Error, e),
        };
        let import = crate::motion_import::commands(doc.dispatcher.model(), &file);
        let (name, curves, skipped) = (import.name.clone(), import.curves, import.skipped);
        if self.submit_labeled(ctx, import.command, Some(format!("motion_import: {name}"))) {
            self.view.timeline.select_motion(Some(name.clone()));
            let args = [
                ("name", Arg::from(name.as_str())),
                ("curves", Arg::from(curves)),
                ("skipped", Arg::from(skipped)),
            ];
            self.toasts
                .push(ctx, Tone::Success, tr_args(ctx, "timeline-imported", &args));
        }
    }

    /// What a tree panel asked for, sent through the one door.
    pub fn apply_tree_out(&mut self, ctx: &Context, out: tree::Out) {
        match out {
            tree::Out::Command(command) => {
                self.submit(ctx, command);
            }
            tree::Out::Reparent(targets, parent) => {
                let Some(doc) = &self.doc else { return };
                let model = doc.dispatcher.model();
                // One batch for all of them (one undo step). A target that is the new
                // parent itself is left out; a loop is refused by the model.
                let mut commands = Vec::new();
                let mut label = String::new();
                for target in targets.iter().filter(|t| {
                    !matches!(t, deformer_ops::Target::Deformer(n) if Some(n.as_str()) == parent.as_deref())
                }) {
                    match deformer_ops::set_parent(model, target, parent.as_deref()) {
                        Ok((command, l)) => {
                            commands.push(command);
                            label = l;
                        }
                        Err(e) => {
                            self.toasts.push(ctx, Tone::Error, tr(ctx, e.key()));
                            return;
                        }
                    }
                }
                match commands.len() {
                    0 => {}
                    1 => {
                        let command = commands.remove(0);
                        self.submit_labeled(ctx, command, Some(label));
                    }
                    n => {
                        let to = parent.as_deref().unwrap_or("-");
                        self.submit_labeled(
                            ctx,
                            tsukumoe_core::command::Command::Batch { commands },
                            Some(format!("deformer_set_parent: {n} items -> {to}")),
                        );
                    }
                }
            }
            tree::Out::Rename { kind, from, to } => {
                let command = tree_ops::rename_command(kind, &from, &to);
                let old = tree_ops::renamed(kind, &from);
                let was_selected = self.view.is_selected(&old);
                let renamed =
                    self.submit_labeled(ctx, command, Some(format!("tree_rename: {from} -> {to}")));
                if renamed && was_selected {
                    self.view.select_only(tree_ops::renamed(kind, &to));
                }
                // Anything outside the editor that names it (the runtime API, a .tmod) is
                // left as it was: say so, once.
                if renamed {
                    let text = tr(ctx, "tree-rename-external");
                    self.toasts.push(ctx, Tone::Neutral, text);
                }
            }
            tree::Out::Mirror(Ok((command, label))) => {
                self.submit_labeled(ctx, command, Some(label));
            }
            tree::Out::Mirror(Err(key)) => self.toasts.push(ctx, Tone::Error, tr(ctx, key)),
            tree::Out::Reset(items) => self.reset_deformers(ctx, &items),
            tree::Out::Delete(items) => {
                let Some(doc) = &self.doc else { return };
                let plan = tree_ops::delete_plan(doc.dispatcher.model(), &items);
                if plan.commands.is_empty() {
                    return;
                }
                let what = names_of(ctx, &items);
                self.ask(ctx, Kind::Tree, what, Some(plan.count), Then::Tree(items));
            }
            tree::Out::Duplicate(items) => {
                let Some(doc) = &self.doc else { return };
                match tree_ops::duplicate_commands(doc.dispatcher.model(), &items) {
                    Ok((commands, made)) if !commands.is_empty() => {
                        let label = match made.as_slice() {
                            [one] => format!("tree_duplicate: {}", selection_name(one)),
                            many => format!("tree_duplicate: {} items", many.len()),
                        };
                        if self.submit_labeled(
                            ctx,
                            tsukumoe_core::command::Command::Batch { commands },
                            Some(label),
                        ) {
                            self.view.select_all(made);
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        let text = format!("{} ({e})", tr(ctx, e.key()));
                        self.toasts.push(ctx, Tone::Error, text);
                    }
                }
            }
            tree::Out::SetPart(item, part) => {
                if let Some(command) = tree_ops::set_part_command(&item, part.as_deref()) {
                    let label = format!("tree_set_part: {}", selection_name(&item));
                    self.submit_labeled(ctx, command, Some(label));
                }
            }
        }
    }

    /// Moves the origin of the rotation `name` and keeps what hangs from it where it is drawn.
    pub fn move_axis(&mut self, ctx: &Context, name: &str, origin: [f32; 2]) {
        let Some(doc) = &self.doc else { return };
        match deformer_ops::move_axis(doc.dispatcher.model(), name, origin) {
            Ok((command, label)) => {
                self.submit_labeled(ctx, command, Some(label));
            }
            Err(e) => {
                let text = format!("{} ({e})", tr(ctx, e.key()));
                self.toasts.push(ctx, Tone::Error, text);
            }
        }
    }

    /// Puts the base shape of the deformers in `items` back to its initial
    /// state, as one undo step.
    pub fn reset_deformers(&mut self, ctx: &Context, items: &[Selection]) {
        let Some(doc) = &self.doc else { return };
        let at = crate::keyed::values(doc.dispatcher.model(), &self.view);
        match deformer_ops::reset_at(doc.dispatcher.model(), items, &at) {
            Ok((command, label)) => {
                self.submit_labeled(ctx, command, Some(label));
            }
            Err(e) => self.toasts.push(ctx, Tone::Error, tr(ctx, e.key())),
        }
    }

    /// Runs `then` now, or asks first when `kind` is set to ask. Every
    /// deletion from the UI comes through here.
    fn ask(&mut self, ctx: &Context, kind: Kind, what: String, count: Option<usize>, then: Then) {
        if self.confirm.asks(kind) {
            self.dialog = Some(Dialog::Confirm(Box::new(Pending {
                kind,
                what,
                count,
                then,
                skip: false,
                shown: false,
            })));
        } else {
            self.run_then(ctx, then);
        }
    }

    fn run_then(&mut self, ctx: &Context, then: Then) {
        match then {
            Then::Tree(items) => self.delete_items(ctx, &items),
            Then::Param(op) => self.apply_parameter_out(ctx, parameters::Out::Op(op)),
            Then::Mesh(op) => {
                self.mesh_tool.clear_selection();
                self.apply_mesh_op(ctx, Ok(op));
            }
        }
    }

    fn save_confirm(&mut self, ctx: &Context) {
        if let Some(dir) = &self.settings_dir
            && let Err(e) = settings::write(dir, CONFIRM_FILE, &self.confirm.to_json())
        {
            self.toasts.push(ctx, Tone::Error, e);
        }
    }

    /// Deletes `items` (a part with what is under it) as one undo step.
    fn delete_items(&mut self, ctx: &Context, items: &[Selection]) {
        let Some(doc) = &self.doc else { return };
        let plan = tree_ops::delete_plan(doc.dispatcher.model(), items);
        if plan.commands.is_empty() {
            return;
        }
        let label = match items {
            [one] => format!("tree_delete: {}", selection_name(one)),
            many => format!("tree_delete: {} items", many.len()),
        };
        if self.submit_labeled(
            ctx,
            tsukumoe_core::command::Command::Batch {
                commands: plan.commands,
            },
            Some(label),
        ) {
            self.view.clear_selection();
        }
    }

    /// A mesh tool key (delete, connect, flip) on the mesh being edited.
    fn run_mesh_action(&mut self, ctx: &Context, action: &str) {
        if action == "mesh.edge-pen" {
            if self.view.tool == Tool::Mesh {
                self.mesh_tool.pen = !self.mesh_tool.pen;
                self.mesh_tool.cancel();
            }
            return;
        }
        let Some(name) = self.mesh_tool.mesh().map(str::to_owned) else {
            return;
        };
        if action == "mesh.glue-source" || action == "mesh.glue" {
            return self.run_glue_action(ctx, action, &name);
        }
        let Some(g) = self
            .doc
            .as_ref()
            .and_then(|d| mesh_tool::geometry_of(d.dispatcher.model(), &name))
        else {
            return;
        };
        if self.view.tool != Tool::Mesh {
            return;
        }
        let op = match action {
            "mesh.delete-vertices" | "mesh.delete-edge" => {
                // Ask on a copy: cancelling must keep the selection.
                let mut copy = self.mesh_tool.clone();
                let op = if action == "mesh.delete-edge" {
                    copy.delete_edge(&name, &g)
                } else {
                    copy.delete_selected(&name, &g)
                };
                return match op {
                    Ok(op) => self.ask(ctx, Kind::Vertices, name, None, Then::Mesh(op)),
                    Err(e) => self.apply_mesh_op(ctx, Err(e)),
                };
            }
            "mesh.connect" => self.mesh_tool.connect_selected(&name, &g),
            "mesh.weld" => self.mesh_tool.weld_selected(&name, &g),
            "mesh.weld-near" => self.mesh_tool.weld_near(&name, &g),
            "mesh.retriangulate" => self.mesh_tool.retriangulate(&name, &g),
            "mesh.fill-grid" => {
                if self.mesh_tool.grid_auto
                    && let Some(alpha) = self.texture_alpha_of(&name)
                {
                    self.mesh_tool.grid =
                        mesh_tool::auto_grid(&alpha, self.mesh_tool.contour.threshold);
                }
                self.mesh_tool.fill_grid(&name, &g)
            }
            "mesh.reset" => self.mesh_tool.reset(&name, &g),
            "mesh.even-outline" => self.mesh_tool.even_outline(&name, &g),
            "mesh.contour" => {
                let alpha = self.texture_alpha_of(&name);
                self.mesh_tool.contour_mesh(&name, &g, alpha.as_ref())
            }
            _ => self.mesh_tool.flip_selected(&name, &g),
        };
        let filled = action == "mesh.fill-grid" && op.is_ok();
        self.apply_mesh_op(ctx, op);
        if filled {
            self.live_edit = self
                .doc
                .as_ref()
                .map(|d| (LiveOwner::MeshGrid(name.clone()), d.dispatcher.revision()));
            self.grid_live = Some((name, g));
        }
    }

    /// Changes the grid just laid by `step` rows and columns, replacing it.
    /// Does nothing once anything else was done after the fill.
    fn nudge_grid(&mut self, ctx: &Context, step: i32) -> bool {
        let Some((name, g)) = self.grid_live.clone() else {
            return false;
        };
        let owner = LiveOwner::MeshGrid(name.clone());
        let revision = self.doc.as_ref().map(|d| d.dispatcher.revision());
        let live = self
            .live_edit
            .as_ref()
            .is_some_and(|(k, r)| *k == owner && Some(*r) == revision);
        if !live || self.view.tool != Tool::Mesh {
            self.grid_live = None;
            return false;
        }
        let (c, r) = self.mesh_tool.grid;
        let bump = |n: u32| n.saturating_add_signed(step).clamp(2, 64);
        self.mesh_tool.grid = (bump(c), bump(r));
        self.mesh_tool.grid_auto = false;
        let op = self.mesh_tool.fill_grid(&name, &g);
        match op {
            Ok((command, label)) => {
                self.submit_live_owned(ctx, Some(command), Some(label), owner, false)
            }
            Err(e) => self.toasts.push(ctx, Tone::Error, tr(ctx, e.key())),
        }
        true
    }

    /// The alpha of the texture the mesh `name` uses; `None` when it cannot be read.
    fn texture_alpha_of(&self, name: &str) -> Option<mesh_tool::AlphaImage> {
        let d = self.doc.as_ref()?;
        let model = d.dispatcher.model();
        let texture = model.meshes().get(model.meshes().find(name)?)?.texture;
        let (width, height, data) = d.texture_alpha(texture).ok()?;
        Some(mesh_tool::AlphaImage {
            width,
            height,
            data,
        })
    }

    /// `mesh.glue-source` marks the selected vertices of the mesh being edited;
    /// `mesh.glue` glues them to the selected vertices of another mesh.
    fn run_glue_action(&mut self, ctx: &Context, action: &str, mesh: &str) {
        if self.view.tool != Tool::Mesh {
            return;
        }
        let vertices = self.mesh_tool.vertices().clone();
        if action == "mesh.glue-source" {
            if vertices.is_empty() {
                self.toasts
                    .push(ctx, Tone::Error, tr(ctx, "glue-err-no-vertices"));
            } else {
                self.view.glue_source = Some((mesh.to_owned(), vertices));
            }
            return;
        }
        let Some(doc) = &self.doc else { return };
        match crate::glue::create(doc.dispatcher.model(), &self.view, mesh, &vertices) {
            Ok((command, label)) => {
                let name = label.rsplit(": ").next().unwrap_or_default().to_owned();
                if self.submit_labeled(ctx, command, Some(label)) {
                    self.view.glue_source = None;
                    self.view.select_only(Selection::Glue(name));
                    self.view.touch();
                }
            }
            Err(key) => self.toasts.push(ctx, Tone::Error, tr(ctx, key)),
        }
    }

    fn save_keymap(&mut self, ctx: &Context) {
        if let Some(dir) = &self.settings_dir
            && let Err(e) = settings::write(dir, KEYMAP_FILE, &self.keymap.to_json(ctx))
        {
            self.toasts.push(ctx, Tone::Error, e);
        }
    }

    /// Whether `action` would replace the open document.
    fn replaces_document(action: &str) -> bool {
        matches!(
            action,
            "file.open" | "file.open-folder" | "file.new" | "file.new-from-psd"
        ) || action.starts_with("file.open-recent:")
    }

    /// Runs an action by name (a key press, a menu item, a pie menu item) and
    /// says whether it knows the name. Unknown names, e.g. from a hand-edited
    /// keymap, do nothing. `file.open-recent:<path>` and `layout.load:<name>`
    /// carry their argument after the colon.
    pub fn run_action(&mut self, ctx: &Context, action: &str) -> bool {
        if Self::replaces_document(action) && self.doc.as_ref().is_some_and(Document::dirty) {
            self.dialog = Some(Dialog::UnsavedChanges(UnsavedAction::Action(
                action.to_owned(),
            )));
            return true;
        }
        self.run_action_unguarded(ctx, action)
    }

    fn run_action_unguarded(&mut self, ctx: &Context, action: &str) -> bool {
        if action == "edit.repeat" {
            return match self.last_repeatable.clone() {
                Some(last) => self.run_action(ctx, &last),
                None => true,
            };
        }
        if action.starts_with("mesh.") || action.starts_with("deformer.") {
            self.last_repeatable = Some(action.to_owned());
        }
        match action {
            "file.open" | "file.open-folder" | "file.new" | "file.new-from-psd"
                if self.picker.is_native() =>
            {
                self.pending.push(action.to_owned());
            }
            "file.export" => {
                let problems = self.doc.as_ref().map(Document::export_problems);
                match problems {
                    None => {}
                    Some(p) if !p.is_empty() => self.dialog = Some(Dialog::ExportProblems(p)),
                    Some(_) if self.picker.is_native() => self.pending.push(action.to_owned()),
                    Some(_) => self.dialog = Some(Dialog::Export(String::new())),
                }
            }
            "file.export-frames" => {
                if self.doc.is_none() {
                } else if self.picker.is_native() {
                    self.pending.push(action.to_owned());
                } else {
                    self.dialog = Some(Dialog::ExportFrames(String::new()));
                }
            }
            "file.save-as" | "file.save-as-folder" | "file.import-psd"
                if self.picker.is_native() =>
            {
                if self.doc.is_some() {
                    self.pending.push(action.to_owned());
                }
            }
            "file.open" | "file.open-folder" => self.dialog = Some(Dialog::Open(String::new())),
            "file.new" => self.dialog = Some(Dialog::NewProject(String::new())),
            "file.new-from-psd" => {
                self.dialog = Some(Dialog::NewFromPsd(String::new(), String::new()));
            }
            "file.save-as" => {
                if self.doc.is_some() {
                    self.dialog = Some(Dialog::SaveAs(String::new()));
                }
            }
            "file.save-as-folder" => {
                if self.doc.is_some() {
                    self.dialog = Some(Dialog::SaveAsFolder(String::new()));
                }
            }
            "view.reference-load" => {
                if self.doc.is_none() {
                } else if self.picker.is_native() {
                    self.pending.push(action.to_owned());
                } else {
                    self.dialog = Some(Dialog::Reference(String::new()));
                }
            }
            "view.reference-remove" => self.remove_reference(),
            "file.save" => {
                let r = self.save();
                self.report(ctx, r, Some(tr(ctx, "app-saved")));
            }
            "file.import-psd" => {
                if self.doc.is_some() {
                    self.dialog = Some(Dialog::PsdImport(Box::default()));
                }
            }
            "edit.undo" => drop(self.undo()),
            "edit.redo" => drop(self.redo()),
            "view.palette" => self.open_palette(ctx),
            "view.settings" => self.open_settings(SettingsTab::General),
            "view.pie-settings" => self.open_settings(SettingsTab::Pie),
            "view.drag-settings" | "view.confirm-settings" => {
                self.open_settings(SettingsTab::Controls);
            }
            "view.keymap-settings" => self.open_settings(SettingsTab::Shortcuts),
            "layout.save" => self.dialog = Some(Dialog::SaveLayout(String::new())),
            // Holding the key repeats the press; reopening would move the menu
            // to the pointer every time.
            "view.pie-menu" => {
                if self.pie.is_none() {
                    let at = ctx.pointer_latest_pos().unwrap_or_default();
                    self.pie = Some(tsukumoe_ui::PieMenu::open(
                        at,
                        self.pie_config.items(ctx, self.view.tool.key()),
                    ));
                }
            }
            "mesh.delete-vertices"
            | "mesh.connect"
            | "mesh.flip-edge"
            | "mesh.edge-pen"
            | "mesh.delete-edge"
            | "mesh.weld"
            | "mesh.weld-near"
            | "mesh.glue-source"
            | "mesh.glue"
            | "mesh.retriangulate"
            | "mesh.fill-grid"
            | "mesh.reset"
            | "mesh.even-outline"
            | "mesh.contour" => {
                self.run_mesh_action(ctx, action);
            }
            "deformer.create-warp" | "deformer.create-rotation" => {
                self.run_deformer_action(ctx, action);
            }
            "mesh.symmetry" => {
                self.mesh_tool.symmetry = !self.mesh_tool.symmetry;
            }
            "proportional.toggle" => {
                self.view.proportional.on = !self.view.proportional.on;
            }
            "deformer.reset" => {
                let items = self.view.selected();
                self.reset_deformers(ctx, &items);
            }
            "viewport.zoom-in" | "viewport.zoom-out" => {
                if self.nudge_grid(ctx, if action.ends_with("in") { 1 } else { -1 }) {
                    return true;
                }
                let f = if action.ends_with("in") { 1.25 } else { 0.8 };
                self.view.camera.zoom_at(f, [0.5, 0.5]);
                self.view.touch();
            }
            "timeline.play-toggle" => {
                let duration = self.doc.as_ref().and_then(|d| {
                    let (_, m) = self.view.timeline.current(d.dispatcher.model())?;
                    Some(m.duration)
                });
                if let Some(duration) = duration {
                    self.view.timeline.toggle_play(duration);
                }
            }
            "viewport.solo" => {
                // The selection alone, or the solo ended when it is already the one.
                let item = self.view.selection.clone().filter(|s| {
                    matches!(
                        s,
                        Selection::Part(_)
                            | Selection::Mesh(_)
                            | Selection::Warp(_)
                            | Selection::Rotation(_)
                    )
                });
                self.view.solo = match (&self.view.solo, item) {
                    (Some(now), Some(sel)) if *now == sel => None,
                    (_, Some(sel)) => Some(sel),
                    (_, None) => None,
                };
                self.view.touch();
            }
            "view.toggle-grid" | "view.toggle-rulers" | "view.toggle-snap"
            | "view.toggle-stats" => {
                let aids = &mut self.view.aids;
                match action {
                    "view.toggle-grid" => aids.grid = !aids.grid,
                    "view.toggle-rulers" => aids.rulers = !aids.rulers,
                    "view.toggle-snap" => aids.snap = !aids.snap,
                    _ => aids.stats = !aids.stats,
                }
                self.sync_aids();
                self.view.touch();
            }
            "view.clear-guides" => {
                self.view.aids.guides_x.clear();
                self.view.aids.guides_y.clear();
                self.sync_aids();
                self.view.touch();
            }
            "edit.select-none" => {
                self.view.clear_selection();
                self.view.touch();
            }
            "timeline.rewind" => {
                self.view.timeline.seek(0.0);
            }
            "timeline.import-motion" => {
                if self.doc.is_none() {
                } else if self.picker.is_native() {
                    self.pending.push(action.to_owned());
                } else {
                    self.dialog = Some(Dialog::ImportMotion(String::new()));
                }
            }
            "viewport.reset-camera" => {
                self.view.camera.reset();
                self.view.touch();
            }
            "viewport.flip-horizontal" => {
                self.view.camera.flip_x = !self.view.camera.flip_x;
                self.view.touch();
            }
            other => {
                if let Some(id) = other
                    .strip_prefix("panel.show.")
                    .filter(|id| crate::workspace::PANELS.contains(id))
                {
                    self.layouts.current_mut(self.workspace).show_panel(id);
                    self.layouts_dirty = true;
                } else if let Some(style) = other
                    .strip_prefix("view.tab-style.")
                    .and_then(TabStyle::from_key)
                {
                    self.tab_style = style;
                    let _ = self.persist_state();
                } else if let Some(tool) = Tool::from_action(other) {
                    self.view.tool = tool;
                } else if let Some(path) = other.strip_prefix("file.open-recent:") {
                    let path = PathBuf::from(path);
                    self.open_interactive(ctx, &path);
                } else if let Some(name) = other.strip_prefix("layout.load:") {
                    if self.layouts.load_named(self.workspace, name) {
                        self.layouts_dirty = true;
                    }
                } else if let Some(preset) = other
                    .strip_prefix("layout.preset.")
                    .and_then(|k| Preset::ALL.into_iter().find(|p| p.key() == k))
                {
                    self.dialog = Some(Dialog::ConfirmPreset(preset));
                } else {
                    return false;
                }
            }
        }
        true
    }

    /// Runs the actions that wait for a file dialog. Call it once a frame
    /// where the window (`parent`) is at hand; the dialog blocks until closed.
    pub fn process_pending(&mut self, ctx: &Context, parent: Option<&eframe::Frame>) {
        for action in std::mem::take(&mut self.pending) {
            self.run_picked(ctx, &action, parent);
        }
    }

    /// Asks the picker; remembers the folder it was answered in.
    fn pick(
        &mut self,
        ctx: &Context,
        kind: PickKind,
        title_key: &str,
        parent: Option<&eframe::Frame>,
    ) -> Option<PathBuf> {
        let filter = match kind {
            PickKind::OpenProject | PickKind::SaveProject => Some(tr(ctx, "pick-filter-project")),
            PickKind::Export => Some(tr(ctx, "pick-filter-runtime")),
            PickKind::Psd => Some(tr(ctx, "pick-filter-psd")),
            PickKind::Motion => Some(tr(ctx, "pick-filter-motion")),
            PickKind::Image => Some(tr(ctx, "pick-filter-png")),
            PickKind::OpenFolder | PickKind::SaveFolder | PickKind::NewFolder => None,
        };
        let request = PickRequest {
            kind,
            title: tr(ctx, title_key),
            filter,
            start_dir: self.last_dir.clone(),
        };
        let path = self.picker.pick(&request, parent)?;
        let folder = match kind {
            PickKind::OpenFolder | PickKind::SaveFolder | PickKind::NewFolder => Some(&*path),
            _ => path.parent(),
        };
        if let Some(folder) = folder.filter(|f| !f.as_os_str().is_empty()) {
            self.last_dir = Some(folder.to_owned());
            let _ = self.persist_state();
        }
        Some(path)
    }

    fn run_picked(&mut self, ctx: &Context, action: &str, parent: Option<&eframe::Frame>) {
        match action {
            "file.open" | "file.open-folder" => {
                let (kind, title) = if action == "file.open" {
                    (PickKind::OpenProject, "pick-open-title")
                } else {
                    (PickKind::OpenFolder, "pick-open-folder-title")
                };
                if let Some(path) = self.pick(ctx, kind, title, parent) {
                    self.open_interactive(ctx, &path);
                }
            }
            "file.save-as" => {
                if let Some(mut path) =
                    self.pick(ctx, PickKind::SaveProject, "pick-save-title", parent)
                {
                    if path.extension().is_none() {
                        path.set_extension("tsukumoe");
                    }
                    let r = self.save_as(&path);
                    self.report(ctx, r, Some(tr(ctx, "app-saved")));
                }
            }
            "file.export" => {
                if let Some(mut path) =
                    self.pick(ctx, PickKind::Export, "pick-export-title", parent)
                {
                    if path.extension().is_none() {
                        path.set_extension("tmod");
                    }
                    let r = self.export_runtime(&path);
                    self.report_export(ctx, r);
                }
            }
            "file.export-frames" => {
                if let Some(path) =
                    self.pick(ctx, PickKind::SaveFolder, "pick-frames-title", parent)
                {
                    self.start_export_frames(ctx, &path);
                }
            }
            "view.reference-load" => {
                if let Some(path) = self.pick(ctx, PickKind::Image, "pick-reference-title", parent)
                {
                    self.load_reference(ctx, &path);
                }
            }
            "timeline.import-motion" => {
                if let Some(path) = self.pick(ctx, PickKind::Motion, "pick-motion-title", parent) {
                    self.import_motion(ctx, &path);
                }
            }
            "file.save-as-folder" => {
                if let Some(path) =
                    self.pick(ctx, PickKind::SaveFolder, "pick-save-folder-title", parent)
                {
                    let r = self.save_as_folder(&path);
                    self.report(ctx, r, Some(tr(ctx, "app-saved")));
                }
            }
            "file.new" => {
                if let Some(path) =
                    self.pick(ctx, PickKind::NewFolder, "pick-new-folder-title", parent)
                {
                    let r = self.create_and_open(&path);
                    let ok = tr_args(
                        ctx,
                        "app-opened",
                        &[("name", Arg::from(path.display().to_string().as_str()))],
                    );
                    self.report(ctx, r, Some(ok));
                }
            }
            "file.new-from-psd" => {
                let Some(psd) = self.pick(ctx, PickKind::Psd, "pick-psd-title", parent) else {
                    return;
                };
                let Some(dir) =
                    self.pick(ctx, PickKind::NewFolder, "pick-new-folder-title", parent)
                else {
                    return;
                };
                let r = self.new_from_psd(&psd, &dir);
                self.report(ctx, r, None);
            }
            "file.import-psd" => {
                if let Some(psd) = self.pick(ctx, PickKind::Psd, "pick-psd-title", parent) {
                    let mut state = PsdImport::new();
                    state.path = psd.display().to_string();
                    state.start();
                    self.dialog = Some(Dialog::PsdImport(Box::new(state)));
                }
            }
            _ => {}
        }
    }

    /// Interactive open: offers autosave recovery when a newer `.autosave` exists.
    fn open_interactive(&mut self, ctx: &Context, path: &Path) {
        if let Some(autosave) = crate::project::newer_autosave(path) {
            self.dialog = Some(Dialog::RecoverAutosave {
                path: path.to_owned(),
                autosave,
            });
            return;
        }
        self.open_and_report(ctx, path);
    }

    fn open_and_report(&mut self, ctx: &Context, path: &Path) {
        let r = self.open(path);
        let ok = tr_args(
            ctx,
            "app-opened",
            &[("name", Arg::from(path.display().to_string().as_str()))],
        );
        self.report(ctx, r, Some(ok));
    }

    /// Writes the open document as a `.tmod` runtime file.
    pub fn export_runtime(&mut self, path: &Path) -> Result<tsukumoe_format::AtlasReport, String> {
        let atlas = self.options.atlas_options();
        match self.doc.as_mut() {
            Some(doc) => doc.export_runtime(path, atlas.as_ref()),
            None => Ok(Default::default()),
        }
    }

    /// Tells the result of an export: the textures packed into pages, when they were.
    fn report_export(
        &mut self,
        ctx: &Context,
        result: Result<tsukumoe_format::AtlasReport, String>,
    ) {
        let message = result.as_ref().ok().map(|r| {
            if r.before == r.after {
                tr(ctx, "app-exported")
            } else {
                tr_args(
                    ctx,
                    "app-exported-atlas",
                    &[
                        ("before", Arg::from(r.before)),
                        ("after", Arg::from(r.after)),
                    ],
                )
            }
        });
        self.report(ctx, result.map(|_| ()), message);
    }

    /// Saves the open document as a folder project.
    pub fn save_as_folder(&mut self, path: &Path) -> Result<(), String> {
        let Some(doc) = self.doc.as_mut() else {
            return Ok(());
        };
        doc.save_to_folder(path)?;
        self.recent.push(path);
        self.persist_state()
    }

    /// Makes an empty folder project in `dir` and opens it.
    pub fn create_and_open(&mut self, dir: &Path) -> Result<(), String> {
        let written = crate::project::create_project(dir)?;
        self.open(dir).inspect_err(|_| {
            crate::project::discard_project(dir, &written);
        })
    }

    /// Makes an empty folder project in `dir`, opens it and shows the import
    /// dialog for `psd`. Cancelling the dialog removes the project again and
    /// brings back the document that was open.
    pub fn new_from_psd(&mut self, psd: &Path, dir: &Path) -> Result<(), String> {
        let written = crate::project::create_project(dir)?;
        let previous = self.doc.take();
        if let Err(e) = self.open(dir) {
            self.doc = previous;
            crate::project::discard_project(dir, &written);
            return Err(e);
        }
        self.stash = previous;
        let mut state = PsdImport::new();
        state.path = psd.display().to_string();
        state.created = Some((dir.to_owned(), written));
        state.start();
        self.dialog = Some(Dialog::PsdImport(Box::new(state)));
        Ok(())
    }

    /// The import dialog closed. A new project whose import was not confirmed
    /// is removed and the earlier document comes back.
    fn psd_dialog_closed(&mut self, state: &PsdImport) {
        let Some((dir, written)) = &state.created else {
            return;
        };
        if state.confirmed {
            self.stash = None;
            return;
        }
        crate::project::discard_project(dir, written);
        self.recent.remove(dir);
        self.doc = self.stash.take();
        self.store_tree_views();
        self.view = ViewState::default();
        self.load_tree_views();
        self.viewport_stale = true;
        let _ = self.persist_state();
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

    /// Opens the command palette at the pointer (the middle of the window when
    /// the pointer is outside it).
    pub fn open_palette(&mut self, ctx: &Context) {
        let at = ctx
            .pointer_latest_pos()
            .unwrap_or_else(|| ctx.content_rect().center());
        self.palette.open_at(at);
    }

    pub fn undo(&mut self) -> bool {
        let changed = self.doc.as_mut().is_some_and(|d| d.dispatcher.undo());
        if changed {
            self.sanitize_after_model_change();
        }
        changed
    }

    pub fn redo(&mut self) -> bool {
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
        crate::options::set_tuning(&self.options);
        self.autosave_tick(&ctx);
        if let Some(doc) = &mut self.doc {
            doc.dispatcher
                .set_history_limit(self.options.history_limit as usize);
            timeline::tick(&ctx, doc.dispatcher.model(), &mut self.view);
        }
        let active: &[&str] = if self.viewport_hovered {
            match self.view.tool {
                Tool::Select => &["viewport", "viewport:select"],
                Tool::Mesh => &["viewport", "viewport:mesh"],
                Tool::Deformer => &["viewport", "viewport:deformer"],
                Tool::Bone => &["viewport", "viewport:bone"],
            }
        } else {
            &[]
        };
        self.viewport_hovered = false;
        for step in std::mem::take(&mut self.view.grid_steps) {
            self.nudge_grid(&ctx, step);
        }
        self.view.grid_live = self.grid_live.is_some();
        // A dialog is modal: shortcuts wait until it is closed.
        if self.dialog.is_none() && !self.palette.is_open() {
            for action in self.keymap.triggered(&ctx, active) {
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
        match self.palette.show(&ctx, &self.keymap) {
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

    /// The menu as shown now, from [`menu::MENU`] and the editor's state.
    pub fn menu_entries(&self, ctx: &Context) -> Vec<menu::Entry> {
        let (can_undo, can_redo) = self.doc.as_ref().map_or((false, false), |d| {
            (d.dispatcher.can_undo(), d.dispatcher.can_redo())
        });
        let state = menu::State {
            has_doc: self.doc.is_some(),
            can_undo,
            can_redo,
            recent: self
                .recent
                .paths()
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            saved_layouts: self
                .layouts
                .saved
                .iter()
                .filter(|s| s.workspace == self.workspace)
                .map(|s| s.name.clone())
                .collect(),
            visible_panels: crate::workspace::PANELS
                .iter()
                .filter(|id| self.layouts.current(self.workspace).is_visible(id))
                .map(|id| (*id).to_owned())
                .collect(),
            tab_style: self.tab_style,
            solo: self.view.solo.is_some(),
            grid: self.view.aids.grid,
            rulers: self.view.aids.rulers,
            snap: self.view.aids.snap,
            stats: self.view.aids.stats,
        };
        menu::resolve(menu::MENU, &state, &|key| tr(ctx, key), &|action| {
            self.keymap.shortcut_text(ctx, action)
        })
    }

    /// The title bar row: names, the menu (not with the system menu bar) and
    /// the workspace tabs, with the window buttons at their side.
    fn menu_bar(&mut self, ui: &mut Ui, maximized: bool) {
        let ctx = ui.ctx().clone();
        let t = |key: &str| tr(&ctx, key);
        let native = self.native_menu;
        let entries = (!native).then(|| self.menu_entries(&ctx));
        let mut chosen = None;
        let mut switch = None;
        let name = self.doc.as_ref().map(|d| (d.name().to_owned(), d.dirty()));
        let workspace = self.workspace;
        let has_doc = self.doc.is_some();
        let can_undo = self.doc.as_ref().is_some_and(|d| d.dispatcher.can_undo());
        let can_redo = self.doc.as_ref().is_some_and(|d| d.dispatcher.can_redo());
        let op = titlebar::show(ui, titlebar::CHROME, maximized, |ui| {
            ui.label(egui::RichText::new(t("app-title")).strong());
            ui.add_space(4.0);
            if let Some((name, dirty)) = &name {
                hint(
                    ui,
                    format!("{name}{}", if *dirty { " \u{25cf}" } else { "" }),
                );
            }
            ui.separator();
            egui::MenuBar::new().ui(ui, |ui| {
                if let Some(entries) = &entries {
                    for entry in entries {
                        if let menu::Entry::Sub { label, entries } = entry {
                            ui.menu_button(label, |ui| show_entries(ui, entries, &mut chosen));
                        }
                    }
                    ui.separator();
                }
                // One workspace needs no switcher.
                if Workspace::SHOWN.len() > 1 {
                    let mut selected = Workspace::SHOWN
                        .iter()
                        .position(|w| *w == workspace)
                        .unwrap_or(0);
                    let names: Vec<String> = Workspace::SHOWN
                        .iter()
                        .map(|w| t(&format!("workspace-{}", w.key())))
                        .collect();
                    let names_ref: Vec<&str> = names.iter().map(String::as_str).collect();
                    if tsukumoe_ui::tabs(ui, &mut selected, &names_ref).changed() {
                        switch = Some(Workspace::SHOWN[selected]);
                    }
                }
            });
            ui.separator();
            ui.add_enabled_ui(can_undo, |ui| {
                if tsukumoe_ui::icon_button(ui, Icon::Undo, &t("menu-undo"), Variant::Ghost)
                    .clicked()
                {
                    chosen = Some("edit.undo".into());
                }
            });
            ui.add_enabled_ui(can_redo, |ui| {
                if tsukumoe_ui::icon_button(ui, Icon::Redo, &t("menu-redo"), Variant::Ghost)
                    .clicked()
                {
                    chosen = Some("edit.redo".into());
                }
            });
            ui.add_enabled_ui(has_doc, |ui| {
                if tsukumoe_ui::icon_button(ui, Icon::Save, &t("menu-save"), Variant::Ghost)
                    .clicked()
                {
                    chosen = Some("file.save".into());
                }
            });
            if tsukumoe_ui::icon_button(ui, Icon::Search, &t("menu-palette"), Variant::Ghost)
                .clicked()
            {
                chosen = Some("view.palette".into());
            }
            if tsukumoe_ui::icon_button(ui, Icon::Settings, &t("menu-settings"), Variant::Ghost)
                .clicked()
            {
                chosen = Some("view.settings".into());
            }
        });
        if let Some(op) = op {
            if op == titlebar::WindowOp::Close
                && !self.allow_close
                && self.doc.as_ref().is_some_and(Document::dirty)
            {
                self.dialog = Some(Dialog::UnsavedChanges(UnsavedAction::Close));
            } else {
                ctx.send_viewport_cmd(titlebar::command(op, maximized));
            }
        }
        if let Some(w) = switch {
            self.switch_workspace(w);
        }
        if let Some(action) = chosen {
            self.run_action(&ctx, &action);
        }
    }

    /// The OS title (task bar, Mission Control) follows the project.
    fn sync_window_title(&mut self, ctx: &Context) {
        let app = tr(ctx, "app-title");
        let title = match &self.doc {
            Some(d) => format!("{}{} - {app}", d.name(), if d.dirty() { " *" } else { "" }),
            None => app,
        };
        if title != self.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let selected = self.view.selected();
        ui.horizontal(|ui| match &self.doc {
            Some(doc) => {
                hint(ui, doc.name());
                if doc.dirty() {
                    tsukumoe_ui::badge(ui, &tr(&ctx, "app-unsaved"), Tone::Warning);
                }
                if let Some(e) = doc.dispatcher.error() {
                    tsukumoe_ui::badge(ui, e, Tone::Error);
                }
                ui.with_layout(
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| match selected.as_slice() {
                        [] => {}
                        [one] => {
                            let (Selection::Part(n)
                            | Selection::Mesh(n)
                            | Selection::Warp(n)
                            | Selection::Rotation(n)
                            | Selection::Glue(n)
                            | Selection::Bone(n)) = one;
                            hint(ui, n.clone());
                        }
                        many => {
                            hint(
                                ui,
                                tsukumoe_ui::tr_args(
                                    &ctx,
                                    "tree-selected-count",
                                    &[("count", many.len().into())],
                                ),
                            );
                        }
                    },
                );
            }
            None => {
                hint(ui, tr(&ctx, "app-no-project"));
            }
        });
    }

    fn dialogs(&mut self, ctx: &Context) {
        let Some(mut dialog) = self.dialog.take() else {
            self.last_dialog_id = None;
            return;
        };
        let t = |key: &str| tr(ctx, key);
        if let Dialog::Confirm(pending) = dialog {
            self.confirm_dialog(ctx, pending);
            return;
        }
        if let Dialog::UnsavedChanges(next) = dialog {
            self.unsaved_dialog(ctx, next);
            return;
        }
        if let Dialog::RecoverAutosave { path, autosave } = dialog {
            self.recover_autosave_dialog(ctx, path, autosave);
            return;
        }
        if let Dialog::PsdImport(state) = &mut dialog {
            let mut open = true;
            self.psd_dialog(ctx, state, &mut open);
            if open {
                self.dialog = Some(dialog);
            } else if let Dialog::PsdImport(state) = &dialog {
                self.psd_dialog_closed(state);
            }
            return;
        }
        if let Dialog::Settings(state) = &mut dialog {
            let mut open = true;
            self.settings_dialog(ctx, state, &mut open);
            if open {
                self.dialog = Some(dialog);
            }
            return;
        }
        let mut open = true;
        let mut done = false;
        let mut cancel = false;
        let (title, id) = match &dialog {
            Dialog::Open(_) => (t("dialog-open-title"), "dialog-open"),
            Dialog::SaveAs(_) => (t("dialog-save-as-title"), "dialog-save-as"),
            Dialog::NewProject(_) => (t("dialog-new-title"), "dialog-new"),
            Dialog::NewFromPsd(..) => (t("dialog-new-from-psd-title"), "dialog-new-from-psd"),
            Dialog::SaveAsFolder(_) => (t("dialog-save-folder-title"), "dialog-save-folder"),
            Dialog::Export(_) => (t("dialog-export-title"), "dialog-export"),
            Dialog::ExportProblems(_) => {
                (t("dialog-export-problems-title"), "dialog-export-problems")
            }
            Dialog::ImportMotion(_) => (t("dialog-import-motion-title"), "dialog-import-motion"),
            Dialog::Reference(_) => (t("dialog-reference-title"), "dialog-reference"),
            Dialog::ExportFrames(_) => (t("dialog-export-frames-title"), "dialog-export-frames"),
            Dialog::SaveLayout(_) => (t("layout-save-title"), "dialog-save-layout"),
            Dialog::ConfirmPreset(_) => (t("layout-confirm-title"), "dialog-confirm-preset"),
            Dialog::Confirm(_)
            | Dialog::Settings(_)
            | Dialog::PsdImport(_)
            | Dialog::UnsavedChanges(_)
            | Dialog::RecoverAutosave { .. } => {
                unreachable!("handled above")
            }
        };
        let focus_first = self.last_dialog_id != Some(id);
        self.last_dialog_id = Some(id);
        tsukumoe_ui::dialog(ctx, id, &title, &mut open, |ui| {
            match &mut dialog {
                Dialog::Open(text)
                | Dialog::SaveAs(text)
                | Dialog::Export(text)
                | Dialog::ImportMotion(text)
                | Dialog::Reference(text) => {
                    let name = t("dialog-path");
                    let r = text_input(ui, text, &name, &name);
                    if focus_first {
                        r.request_focus();
                    }
                }
                Dialog::NewProject(text)
                | Dialog::SaveAsFolder(text)
                | Dialog::ExportFrames(text) => {
                    let name = t("dialog-folder-path");
                    let r = text_input(ui, text, &name, &name);
                    if focus_first {
                        r.request_focus();
                    }
                }
                Dialog::NewFromPsd(psd, folder) => {
                    let name = t("dialog-psd-file-path");
                    let r = text_input(ui, psd, &name, &name);
                    if focus_first {
                        r.request_focus();
                    }
                    let name = t("dialog-folder-path");
                    text_input(ui, folder, &name, &name);
                }
                Dialog::ExportProblems(problems) => {
                    hint(ui, t("dialog-export-problems-body"));
                    for p in problems.iter() {
                        label(ui, p.clone());
                    }
                }
                Dialog::SaveLayout(text) => {
                    let name = t("layout-name");
                    let r = text_input(ui, text, &name, &name);
                    if focus_first {
                        r.request_focus();
                    }
                }
                Dialog::ConfirmPreset(_) => {
                    hint(ui, t("layout-confirm-body"));
                }
                Dialog::Confirm(_)
                | Dialog::Settings(_)
                | Dialog::PsdImport(_)
                | Dialog::UnsavedChanges(_)
                | Dialog::RecoverAutosave { .. } => {}
            }
            ui.add_space(8.0);
            let blank = match &dialog {
                Dialog::Open(text)
                | Dialog::SaveAs(text)
                | Dialog::Export(text)
                | Dialog::ImportMotion(text)
                | Dialog::Reference(text)
                | Dialog::NewProject(text)
                | Dialog::SaveAsFolder(text)
                | Dialog::ExportFrames(text)
                | Dialog::SaveLayout(text) => text.trim().is_empty(),
                Dialog::NewFromPsd(psd, folder) => {
                    psd.trim().is_empty() || folder.trim().is_empty()
                }
                _ => false,
            };
            // The confirming button sits at the right edge, the way out beside it.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_enabled_ui(!blank, |ui| {
                    done = button(ui, &t("dialog-ok"), Variant::Primary).clicked();
                });
                if button(ui, &t("dialog-cancel"), Variant::Secondary).clicked() {
                    cancel = true;
                }
            });
            done |= !blank && ui.input(|i| i.key_pressed(egui::Key::Enter));
        });
        open &= !cancel;
        if done {
            match &dialog {
                Dialog::Open(text) if !text.trim().is_empty() => {
                    let path = PathBuf::from(text.trim());
                    self.open_interactive(ctx, &path);
                }
                Dialog::SaveAs(text) if !text.trim().is_empty() => {
                    let r = self.save_as(Path::new(text.trim()));
                    self.report(ctx, r, Some(t("app-saved")));
                }
                Dialog::NewProject(text) if !text.trim().is_empty() => {
                    let path = PathBuf::from(text.trim());
                    let r = self.create_and_open(&path);
                    let ok = tr_args(
                        ctx,
                        "app-opened",
                        &[("name", Arg::from(path.display().to_string().as_str()))],
                    );
                    self.report(ctx, r, Some(ok));
                }
                Dialog::NewFromPsd(psd, folder)
                    if !psd.trim().is_empty() && !folder.trim().is_empty() =>
                {
                    let r = self.new_from_psd(Path::new(psd.trim()), Path::new(folder.trim()));
                    self.report(ctx, r, None);
                }
                Dialog::SaveAsFolder(text) if !text.trim().is_empty() => {
                    let r = self.save_as_folder(Path::new(text.trim()));
                    self.report(ctx, r, Some(t("app-saved")));
                }
                Dialog::Export(text) if !text.trim().is_empty() => {
                    let r = self.export_runtime(Path::new(text.trim()));
                    self.report_export(ctx, r);
                }
                Dialog::ImportMotion(text) if !text.trim().is_empty() => {
                    self.import_motion(ctx, Path::new(text.trim()));
                }
                Dialog::Reference(text) if !text.trim().is_empty() => {
                    self.load_reference(ctx, Path::new(text.trim()));
                }
                Dialog::ExportFrames(text) if !text.trim().is_empty() => {
                    self.start_export_frames(ctx, Path::new(text.trim()));
                }
                Dialog::SaveLayout(text) => {
                    if self.layouts.save_named(self.workspace, text) {
                        self.layouts_dirty = true;
                    }
                }
                Dialog::ConfirmPreset(preset) => self.apply_preset(*preset),
                _ => {}
            }
            open = false;
        }
        if open {
            self.dialog = Some(dialog);
        }
    }
}

impl Editor {
    /// Asks whether to save unsaved changes before closing or replacing the open document.
    fn unsaved_dialog(&mut self, ctx: &Context, next: UnsavedAction) {
        let t = |key: &str| tr(ctx, key);
        let name = self.doc.as_ref().map_or_else(String::new, Document::name);
        let mut open = true;
        let mut choice: Option<bool> = None; // Some(true) = save, Some(false) = discard
        let mut cancelled = false;
        tsukumoe_ui::dialog(
            ctx,
            "dialog-unsaved",
            &t("unsaved-title"),
            &mut open,
            |ui| {
                label(
                    ui,
                    tr_args(ctx, "unsaved-body", &[("name", Arg::from(name.as_str()))]),
                );
                ui.add_space(12.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if button(ui, &t("unsaved-save"), Variant::Primary).clicked() {
                        choice = Some(true);
                    }
                    if button(ui, &t("unsaved-discard"), Variant::Danger).clicked() {
                        choice = Some(false);
                    }
                    if button(ui, &t("dialog-cancel"), Variant::Secondary).clicked() {
                        cancelled = true;
                    }
                });
            },
        );
        if let Some(save) = choice {
            if save {
                let r = self.save();
                if r.is_err() {
                    self.report(ctx, r, None);
                    return;
                }
                self.report(ctx, Ok(()), Some(t("app-saved")));
            }
            match next {
                UnsavedAction::Close => {
                    self.allow_close = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                UnsavedAction::Action(action) => {
                    self.run_action_unguarded(ctx, &action);
                }
            }
        } else if open && !cancelled {
            self.dialog = Some(Dialog::UnsavedChanges(next));
        }
    }

    /// Offers to recover a newer `.autosave` snapshot found beside `path`.
    fn recover_autosave_dialog(&mut self, ctx: &Context, path: PathBuf, autosave: PathBuf) {
        let t = |key: &str| tr(ctx, key);
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let mut open = true;
        let mut recover = false;
        let mut discard = false;
        let mut cancelled = false;
        tsukumoe_ui::dialog(
            ctx,
            "dialog-recover-autosave",
            &t("autosave-recover-title"),
            &mut open,
            |ui| {
                label(
                    ui,
                    tr_args(
                        ctx,
                        "autosave-recover-body",
                        &[("name", Arg::from(name.as_str()))],
                    ),
                );
                ui.add_space(12.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if button(ui, &t("autosave-recover"), Variant::Primary).clicked() {
                        recover = true;
                    }
                    if button(ui, &t("autosave-discard"), Variant::Secondary).clicked() {
                        discard = true;
                    }
                    if button(ui, &t("dialog-cancel"), Variant::Secondary).clicked() {
                        cancelled = true;
                    }
                });
            },
        );
        if recover {
            let r = self.open_from_autosave(&path, &autosave);
            let ok = tr_args(
                ctx,
                "app-opened",
                &[("name", Arg::from(path.display().to_string().as_str()))],
            );
            self.report(ctx, r, Some(ok));
        } else if discard {
            crate::project::remove_autosave_at(&autosave);
            self.open_and_report(ctx, &path);
        } else if open && !cancelled {
            self.dialog = Some(Dialog::RecoverAutosave { path, autosave });
        }
    }

    /// A deletion waiting for a yes. Focus starts on Cancel so that Enter does
    /// not delete; Delete is a click or Cmd/Ctrl+Enter, Escape cancels.
    fn confirm_dialog(&mut self, ctx: &Context, mut pending: Box<Pending>) {
        let t = |key: &str| tr(ctx, key);
        let mut open = true;
        let mut cancelled = false;
        let mut done = ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter));
        tsukumoe_ui::dialog(
            ctx,
            "dialog-confirm",
            &t("confirm-title"),
            &mut open,
            |ui| {
                label(ui, t(pending.kind.key()));
                ui.add_space(4.0);
                hint(ui, pending.what.clone());
                if let Some(count) = pending.count {
                    hint(
                        ui,
                        tr_args(ctx, "confirm-count", &[("count", Arg::from(count))]),
                    );
                }
                hint(ui, t("confirm-undo"));
                ui.add_space(4.0);
                checkbox(ui, &mut pending.skip, &t("confirm-skip"));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    done |= button(ui, &t("confirm-delete"), Variant::Danger).clicked();
                    let cancel = button(ui, &t("dialog-cancel"), Variant::Secondary);
                    if !pending.shown {
                        cancel.request_focus();
                    }
                    cancelled |= cancel.clicked();
                });
            },
        );
        pending.shown = true;
        open &= !cancelled;
        if done {
            if pending.skip {
                self.confirm.set(pending.kind, false);
                self.save_confirm(ctx);
            }
            self.run_then(ctx, pending.then);
        } else if open {
            self.dialog = Some(Dialog::Confirm(pending));
        }
    }
}

impl Editor {
    /// File > Import PSD: path, then the diff with the choices, then one
    /// command. The state is `PsdImport`; this only draws and forwards.
    fn psd_dialog(&mut self, ctx: &Context, state: &mut PsdImport, open: &mut bool) {
        let t = |key: &str| tr(ctx, key);
        let Some(doc) = self.doc.as_mut() else {
            *open = false;
            return;
        };
        if state.poll(doc) || state.stage == Stage::Loading {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        let candidates = state.match_candidates();
        let rows = state.rows();
        let mut load = false;
        let mut confirm = false;
        let mut cancel = false;
        let mut remove: Option<(String, bool)> = None;
        let mut matched: Option<(String, Option<String>)> = None;
        let none = t("psd-none");
        let title = t("psd-title");
        tsukumoe_ui::dialog_sized(ctx, "dialog-psd-import", &title, 640.0, open, |ui| {
            match state.stage {
                Stage::Path => {
                    let name = t("psd-path");
                    let response = text_input(ui, &mut state.path, &name, &name);
                    response.request_focus();
                    if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        load = true;
                    }
                }
                Stage::Loading => {
                    hint(ui, t("psd-loading"));
                }
                Stage::Review => {
                    hint(ui, state.path.clone());
                    if rows.is_empty() {
                        hint(ui, t("psd-nothing"));
                    }
                    egui::ScrollArea::vertical()
                        .max_height(320.0)
                        .show(ui, |ui| {
                            for row in &rows {
                                ui.horizontal_wrapped(|ui| {
                                    let (key, tone) = match row.kind {
                                        RowKind::AddGroup => ("psd-row-add-group", Tone::Success),
                                        RowKind::AddLayer => ("psd-row-add-layer", Tone::Success),
                                        RowKind::ImageChanged => ("psd-row-image", Tone::Warning),
                                        RowKind::Updated => ("psd-row-updated", Tone::Neutral),
                                        RowKind::Missing { .. } => ("psd-row-missing", Tone::Error),
                                    };
                                    tsukumoe_ui::badge(ui, &t(key), tone);
                                    label(ui, row.key.clone());
                                    if !row.detail.is_empty() {
                                        hint(ui, row.detail.clone());
                                    }
                                    if let RowKind::Missing { remove: current } = row.kind {
                                        let mut value = current;
                                        if checkbox(ui, &mut value, &t("psd-remove")).changed() {
                                            remove = Some((row.key.clone(), value));
                                        }
                                    }
                                    let can_match = !candidates.is_empty()
                                        && (row.kind == RowKind::AddLayer
                                            || row.matched_with.is_some());
                                    if can_match && state.is_new_layer(&row.key) {
                                        let mut value = row.matched_with.clone();
                                        let mut options: Vec<(Option<String>, String)> =
                                            vec![(None, none.clone())];
                                        options.extend(
                                            candidates.iter().map(|c| (Some(c.clone()), c.clone())),
                                        );
                                        let refs: Vec<(Option<String>, &str)> = options
                                            .iter()
                                            .map(|(v, n)| (v.clone(), n.as_str()))
                                            .collect();
                                        if tsukumoe_ui::select(
                                            ui,
                                            ("psd-match", &row.key),
                                            &t("psd-match"),
                                            &mut value,
                                            &refs,
                                        )
                                        .changed()
                                        {
                                            matched = Some((row.key.clone(), value));
                                        }
                                    }
                                });
                            }
                        });
                    for note in state.notes() {
                        hint(ui, format!("{}: {}", note.layer, note.message));
                    }
                }
            }
            if let Some(e) = &state.error {
                tsukumoe_ui::badge(ui, e, Tone::Error);
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                match state.stage {
                    Stage::Path => load |= button(ui, &t("psd-read"), Variant::Primary).clicked(),
                    Stage::Loading => {}
                    Stage::Review => {
                        ui.add_enabled_ui(state.can_confirm(), |ui| {
                            confirm = button(ui, &t("psd-import"), Variant::Primary).clicked();
                        });
                    }
                }
                cancel = button(ui, &t("dialog-cancel"), Variant::Secondary).clicked();
            });
        });
        if let Some((key, value)) = remove {
            state.set_remove(&key, value, doc);
        }
        if let Some((new, old)) = matched {
            state.set_match(&new, old.as_deref(), doc);
        }
        if load {
            state.start();
        }
        if confirm {
            match state.confirm(doc) {
                Ok(()) => {
                    let layers = state.plan().map_or(0, |p| p.items.len());
                    self.toasts.push(
                        ctx,
                        Tone::Success,
                        tr_args(ctx, "psd-imported", &[("count", Arg::from(layers))]),
                    );
                    // The viewport and thumbnail atlas read textures lazily when rebuilt.
                    self.viewport_stale = true;
                    self.view.atlas = Atlas::default();
                    *open = false;
                }
                Err(e) => state.error = Some(e),
            }
        }
        if cancel {
            *open = false;
        }
    }
}

/// The dock's view of the editor: panel names and their contents.
/// Draws `entries` as egui menu items; the action of a clicked one goes to `chosen`.
fn show_entries(ui: &mut Ui, entries: &[menu::Entry], chosen: &mut Option<String>) {
    for entry in entries {
        match entry {
            menu::Entry::Separator => {
                ui.separator();
            }
            menu::Entry::Sub { label, entries } => {
                tsukumoe_ui::menu_sub_icon(ui, None, label, |ui| show_entries(ui, entries, chosen));
            }
            menu::Entry::Item {
                action,
                label,
                enabled,
                shortcut,
                checked,
            } => {
                let clicked = if checked.is_some() {
                    ui.add_enabled_ui(*enabled, |ui| {
                        tsukumoe_ui::menu_item_checked(ui, label, shortcut.as_deref(), *checked)
                    })
                    .inner
                } else {
                    let icon = crate::actions::icon_of(action);
                    tsukumoe_ui::menu_item_icon(ui, icon, label, shortcut.as_deref(), *enabled)
                };
                if clicked.clicked() {
                    *chosen = Some(action.clone());
                    ui.close();
                }
            }
        }
    }
}

struct Panels<'a> {
    editor: &'a mut Editor,
    rs: Option<&'a RenderState>,
}

impl PanelHost for Panels<'_> {
    fn title(&self, ctx: &Context, id: &str) -> String {
        tr(ctx, &format!("panel-{id}"))
    }

    fn tab_style(&self) -> TabStyle {
        self.editor.tab_style
    }

    fn icon(&self, id: &str) -> Option<Icon> {
        Some(match id {
            "viewport" => Icon::Image,
            "tree" => Icon::ListTree,
            "deformers" => Icon::Grid,
            "parameters" => Icon::Sliders,
            "keys" => Icon::Diamond,
            "inspector" => Icon::Info,
            "history" => Icon::History,
            "timeline" => Icon::Play,
            "expressions" => Icon::Smile,
            "physics" => Icon::Activity,
            "model_settings" => Icon::Settings,
            "bones" => Icon::Bone,
            _ => return None,
        })
    }

    fn ui(&mut self, ui: &mut Ui, id: &str) {
        let ctx = ui.ctx().clone();
        let editor = &mut *self.editor;
        if id == "viewport" {
            editor.show_reference(&ctx);
            editor.sync_aids();
        }
        let Some(doc) = editor.doc.as_mut() else {
            match id {
                "viewport" => {
                    for action in splash::show(ui, editor.recent.paths()) {
                        editor.run_action(&ctx, &action);
                    }
                }
                _ => {
                    hint(ui, tr(&ctx, "app-no-project"));
                }
            }
            return;
        };
        match id {
            "history" => {
                let before = doc.dispatcher.cursor();
                history::show(ui, &mut doc.dispatcher);
                if doc.dispatcher.cursor() != before {
                    editor.sanitize_after_model_change();
                }
            }
            "timeline" => {
                for out in timeline::show(ui, doc.dispatcher.model(), &mut editor.view) {
                    editor.apply_timeline_out(&ctx, out);
                }
            }
            "expressions" => {
                for expressions::Out::Command(command, label) in
                    expressions::show(ui, doc.dispatcher.model(), &mut editor.view)
                {
                    editor.submit_labeled(&ctx, command, Some(label));
                }
            }
            "physics" => {
                for physics::Out::Command(command, label) in
                    physics::show(ui, doc.dispatcher.model(), &mut editor.view)
                {
                    editor.submit_labeled(&ctx, command, Some(label));
                }
            }
            "bones" => {
                for out in bones::show(ui, doc.dispatcher.model(), &mut editor.view) {
                    match out {
                        bones::Out::Command(command, label) => {
                            let renamed = match &command {
                                tsukumoe_core::command::Command::RenameBone {
                                    new_name, ..
                                } => Some(new_name.clone()),
                                _ => None,
                            };
                            if editor.submit_labeled(&ctx, command, Some(label))
                                && let Some(new_name) = renamed
                            {
                                editor.view.select_only(Selection::Bone(new_name));
                            }
                        }
                        bones::Out::Error(key) => {
                            editor.toasts.push(&ctx, Tone::Error, tr(&ctx, key));
                        }
                    }
                }
            }
            "model_settings" => {
                for model_settings::Out::Command(command, label) in
                    model_settings::show(ui, doc.dispatcher.model(), &mut editor.view)
                {
                    editor.submit_labeled(&ctx, command, Some(label));
                }
            }
            "tree" | "deformers" => {
                let panel = if id == "tree" {
                    tree_model::Panel::Parts
                } else {
                    tree_model::Panel::Deformers
                };
                if !editor.view.atlas.is_loaded() {
                    editor.view.atlas = Atlas::load(&ctx, &doc.project().files);
                }
                for out in tree::show(ui, doc.dispatcher.model(), &mut editor.view, panel) {
                    editor.apply_tree_out(&ctx, out);
                }
            }
            "parameters" => {
                for out in parameters::show(ui, doc.dispatcher.model(), &mut editor.view) {
                    editor.apply_parameter_out(&ctx, out);
                }
            }
            "keys" => {
                for out in keys::show(ui, doc.dispatcher.model(), &mut editor.view) {
                    editor.apply_parameter_out(&ctx, out);
                }
            }
            "inspector" => {
                let mut requests = inspector::Requests::default();
                let at = crate::keyed::values(doc.dispatcher.model(), &editor.view);
                let selected = editor.view.selected();
                let command = inspector::show_selected(
                    ui,
                    doc.dispatcher.model(),
                    &selected,
                    editor.view.selection.as_ref(),
                    Some(&editor.deformer_tool),
                    &mut requests,
                    &at,
                );
                if let Some((name, opacity)) = requests.opacity.take() {
                    editor.set_deformer_opacity(&ctx, &name, opacity);
                }
                if let Some((name, origin)) = requests.move_axis.take() {
                    editor.move_axis(&ctx, &name, origin);
                }
                if let Some(name) = requests.fit_warp.take()
                    && let Some(doc) = editor.doc.as_ref()
                {
                    let result =
                        crate::deformer_ops::fit_warp_to_children(doc.dispatcher.model(), &name);
                    match result {
                        Ok((cmd, label)) => {
                            editor.submit_labeled(&ctx, cmd, Some(label));
                        }
                        Err(e) => editor.toasts.push(&ctx, Tone::Error, tr(&ctx, e.key())),
                    }
                }
                if requests.reset {
                    let items = editor.view.selected();
                    editor.reset_deformers(&ctx, &items);
                }
                match requests.live.take() {
                    Some(live) => editor.submit_live(&ctx, command, live.key, live.ended),
                    None => {
                        if matches!(editor.live_edit, Some((LiveOwner::Inspector(_), _))) {
                            editor.live_edit = None;
                        }
                        if let Some(command) = command {
                            editor.submit(&ctx, command);
                        }
                    }
                }
            }
            "viewport" => match self.rs {
                Some(rs) => {
                    if !editor.view.atlas.is_loaded() {
                        editor.view.atlas = Atlas::load(&ctx, &doc.project().files);
                    }
                    if editor.viewport.as_ref().map(Viewport::doc_id) != Some(doc.id) {
                        if let Some(mut old) = editor.viewport.take() {
                            old.cleanup(rs);
                        }
                        match Viewport::new(rs, doc) {
                            Ok(v) => editor.viewport = Some(v),
                            Err(e) => {
                                hint(ui, e);
                            }
                        }
                    }
                    if let Some(vp) = editor.viewport.as_mut() {
                        // The tools work on the mesh and the deformer chosen last.
                        let mesh = editor.view.last_mesh();
                        editor.mesh_tool.set_mesh(mesh.as_deref());
                        let deformer = editor.view.last_deformer();
                        editor.deformer_tool.set_deformer(deformer.as_deref());
                        let (response, ops, actions) = vp.show(
                            ui,
                            rs,
                            doc,
                            &mut editor.view,
                            &editor.drag,
                            &mut editor.mesh_tool,
                            &mut editor.deformer_tool,
                            &mut editor.bone_tool,
                            &editor.keymap,
                        );
                        let menu_outs = std::mem::take(&mut vp.menu_outs);
                        editor.viewport_hovered = response.hovered();
                        for op in ops {
                            editor.apply_mesh_op(&ctx, op);
                        }
                        for action in actions {
                            editor.run_action(&ctx, action);
                        }
                        for out in menu_outs {
                            editor.apply_tree_out(&ctx, out);
                        }
                    }
                }
                None => viewport::placeholder(ui, true),
            },
            _ => {
                hint(ui, tr(&ctx, "panel-empty"));
            }
        }
    }
}

/// The name an element of the selection has.
/// The first few names, then how many more.
fn names_of(ctx: &Context, items: &[Selection]) -> String {
    let mut text = items
        .iter()
        .take(3)
        .map(selection_name)
        .collect::<Vec<_>>()
        .join(", ");
    if items.len() > 3 {
        let more = tr_args(
            ctx,
            "confirm-more",
            &[("count", Arg::from(items.len() - 3))],
        );
        text = format!("{text}, {more}");
    }
    text
}

fn selection_name(s: &Selection) -> &str {
    match s {
        Selection::Part(n)
        | Selection::Mesh(n)
        | Selection::Warp(n)
        | Selection::Rotation(n)
        | Selection::Glue(n)
        | Selection::Bone(n) => n,
    }
}

/// The reference image's PNG as an egui texture.
fn reference_texture(ctx: &Context, bytes: &[u8]) -> Result<egui::TextureHandle, String> {
    let t = tsukumoe_gpu::Texture::from_png(bytes).map_err(|e| e.to_string())?;
    let image =
        egui::ColorImage::from_rgba_unmultiplied([t.width as usize, t.height as usize], &t.rgba);
    Ok(ctx.load_texture("reference", image, egui::TextureOptions::LINEAR))
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    fn scratch(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tsukumoe-app-editor-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn harness(editor: Editor) -> Harness<'static, Editor> {
        Harness::builder()
            .with_size(egui::vec2(1200.0, 700.0))
            .build_ui_state(
                |ui, editor: &mut Editor| {
                    tsukumoe_ui::init(ui.ctx());
                    editor.ui(ui, None);
                },
                editor,
            )
    }

    #[test]
    fn switching_workspaces_keeps_the_document_and_separate_layouts() {
        let dir = scratch("ws");
        let mut editor = Editor::new(Some(dir.clone()));
        editor
            .open(
                &Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../tsukumoe-format/tests/fixtures/minimal"),
            )
            .unwrap();
        editor
            .doc
            .as_mut()
            .unwrap()
            .dispatcher
            .submit(tsukumoe_core::command::Command::AddPart {
                name: "P".into(),
                parent: None,
            })
            .unwrap();
        let mut h = harness(editor);
        h.run();
        assert!(h.query_by_label("Animation").is_some());
        h.state_mut().switch_workspace(Workspace::Animation);
        h.run();
        let e = h.state();
        assert_eq!(e.workspace, Workspace::Animation);
        let d = e.doc.as_ref().unwrap();
        assert!(
            d.dirty() && d.dispatcher.can_undo(),
            "model and history survive"
        );
        assert_ne!(
            e.layouts.current(Workspace::Modeling),
            e.layouts.current(Workspace::Animation)
        );
        assert_eq!(
            Editor::new(Some(dir.clone())).workspace,
            Workspace::Animation
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_preset_change_is_saved_and_restored() {
        let dir = scratch("preset");
        let mut editor = Editor::new(Some(dir.clone()));
        editor.apply_preset(Preset::Cubism);
        let mut h = harness(editor);
        h.run();
        let again = Editor::new(Some(dir.clone()));
        assert_eq!(
            again.layouts.current(Workspace::Modeling),
            &crate::workspace::builtin_layout(Preset::Cubism, Workspace::Modeling)
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_solo_action_isolates_the_selection_and_a_second_press_ends_it() {
        use crate::view::Selection;
        let mut editor = Editor::new(None);
        let ctx = Context::default();
        // Nothing selected: nothing to solo.
        assert!(editor.run_action(&ctx, "viewport.solo"));
        assert!(editor.view.solo.is_none());
        editor.view.selection = Some(Selection::Part("Head".into()));
        assert!(editor.run_action(&ctx, "viewport.solo"));
        assert_eq!(editor.view.solo, Some(Selection::Part("Head".into())));
        // The same selection again ends it; another one replaces it.
        assert!(editor.run_action(&ctx, "viewport.solo"));
        assert!(editor.view.solo.is_none());
        editor.view.selection = Some(Selection::Mesh("Eye".into()));
        assert!(editor.run_action(&ctx, "viewport.solo"));
        editor.view.selection = Some(Selection::Part("Head".into()));
        assert!(editor.run_action(&ctx, "viewport.solo"));
        assert_eq!(editor.view.solo, Some(Selection::Part("Head".into())));
        assert!(editor.keymap.shortcut("viewport.solo").is_some());
    }

    #[test]
    fn the_proportional_action_flips_the_option_and_the_key_is_o() {
        let mut editor = Editor::new(None);
        let ctx = Context::default();
        assert!(!editor.view.proportional.on);
        assert!(editor.run_action(&ctx, "proportional.toggle"));
        assert!(editor.view.proportional.on);
        assert!(editor.run_action(&ctx, "proportional.toggle"));
        assert!(!editor.view.proportional.on);
        assert_eq!(
            editor.keymap.shortcut("proportional.toggle"),
            Some(egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::O
            ))
        );
    }

    #[test]
    fn the_parameter_panel_renames_binds_and_deletes_through_the_one_door() {
        let mut editor = open_minimal();
        let ctx = Context::default();
        let p = {
            let m = editor.doc.as_ref().unwrap().dispatcher.model();
            m.parameters()
                .get(m.parameters().find("ParamAngle").unwrap())
                .unwrap()
                .clone()
        };
        editor.view.set_param("ParamAngle", &p, 0.5);
        editor.view.param_focus = Some("ParamAngle".into());
        // Rename: the model, the slider value and the focus follow.
        editor.apply_parameter_out(
            &ctx,
            parameters::Out::Rename {
                from: "ParamAngle".into(),
                to: "Angle".into(),
            },
        );
        let m = editor.doc.as_ref().unwrap().dispatcher.model();
        assert!(
            m.parameters().find("Angle").is_some() && m.parameters().find("ParamAngle").is_none()
        );
        assert_eq!(editor.view.param("Angle", &p), 0.5);
        assert_eq!(editor.view.param_focus.as_deref(), Some("Angle"));
        // An error becomes a toast and no step.
        let steps = editor.doc.as_ref().unwrap().dispatcher.log().len();
        editor.apply_parameter_out(&ctx, parameters::Out::Error("param-err-no-element"));
        assert_eq!(editor.doc.as_ref().unwrap().dispatcher.log().len(), steps);
        // A parameter a motion still names cannot be deleted: nothing changes.
        let delete = |e: &Editor, name: &str| {
            let m = e.doc.as_ref().unwrap().dispatcher.model();
            crate::param_ops::delete_parameter(m, name).unwrap()
        };
        let op = delete(&editor, "Angle");
        editor.apply_parameter_out(&ctx, parameters::Out::Op(op));
        assert_eq!(editor.doc.as_ref().unwrap().dispatcher.log().len(), steps);
        assert!(
            editor
                .doc
                .as_ref()
                .unwrap()
                .dispatcher
                .model()
                .parameters()
                .find("Angle")
                .is_some()
        );
        assert_eq!(editor.view.param_focus.as_deref(), Some("Angle"));
        // A fresh one can: one step, and the view forgets it.
        let op =
            crate::param_ops::create_parameter(editor.doc.as_ref().unwrap().dispatcher.model());
        editor.apply_parameter_out(&ctx, parameters::Out::Op(op));
        editor.view.param_focus = Some("Param".into());
        let op = delete(&editor, "Param");
        editor.apply_parameter_out(&ctx, parameters::Out::Op(op));
        assert_eq!(
            editor.doc.as_ref().unwrap().dispatcher.log().len(),
            steps + 2
        );
        assert!(editor.view.param_focus.is_none());
    }

    #[test]
    fn edits_go_through_one_door_and_failures_surface() {
        use tsukumoe_core::command::Command;
        let mut editor = Editor::new(None);
        let ctx = Context::default();
        assert!(!editor.submit(
            &ctx,
            Command::AddPart {
                name: "x".into(),
                parent: None
            }
        ));
        editor
            .open(
                &Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../tsukumoe-format/tests/fixtures/minimal"),
            )
            .unwrap();
        let add = || Command::AddPart {
            name: "P".into(),
            parent: None,
        };
        assert!(editor.submit(&ctx, add()));
        let parts = |e: &Editor| e.doc.as_ref().unwrap().dispatcher.model().parts().len();
        let n = parts(&editor);
        assert!(!editor.submit(&ctx, add()), "duplicate name fails");
        assert_eq!(parts(&editor), n);
        assert!(!editor.toasts.is_empty());
        assert!(editor.doc.as_ref().unwrap().dispatcher.error().is_some());
        assert!(editor.undo() && parts(&editor) == n - 1);
        assert!(editor.redo() && parts(&editor) == n);
    }

    /// An editor that opens its own path-input dialogs on every OS.
    fn plain() -> Editor {
        let mut editor = Editor::new(None);
        editor.picker = Box::new(crate::picker::PathInputPicker);
        editor
    }

    fn open_minimal() -> Editor {
        let mut editor = plain();
        editor
            .open(
                &Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../tsukumoe-format/tests/fixtures/minimal"),
            )
            .unwrap();
        editor
    }

    #[test]
    fn a_reference_image_is_kept_in_the_project_and_the_aids_are_written_on_a_change() {
        let dir = scratch("reference");
        std::fs::create_dir_all(&dir).unwrap();
        let png = tsukumoe_psd::Image {
            width: 4,
            height: 2,
            rgba: vec![200; 4 * 2 * 4],
        }
        .to_png()
        .unwrap();
        let file = dir.join("ref.png");
        std::fs::write(&file, &png).unwrap();
        let bad = dir.join("bad.png");
        std::fs::write(&bad, b"not a png").unwrap();

        let ctx = Context::default();
        let mut editor = open_minimal();
        editor.load_reference(&ctx, &bad);
        assert!(editor.view.reference.is_none() && !editor.toasts.is_empty());
        assert!(editor.doc.as_ref().unwrap().reference_image().is_none());

        editor.load_reference(&ctx, &file);
        assert!(editor.view.reference.is_some());
        let doc = editor.doc.as_ref().unwrap();
        assert_eq!(doc.reference_image(), Some(&png[..]));
        assert!(
            doc.view_aids().reference.is_some(),
            "written with the project"
        );

        editor.view.aids.grid = true;
        editor.view.aids.guides_x.push(3.0);
        editor.sync_aids();
        let aids = editor.doc.as_ref().unwrap().view_aids();
        assert!(aids.grid && aids.guides_x == [3.0]);

        editor.remove_reference();
        let doc = editor.doc.as_ref().unwrap();
        assert!(doc.reference_image().is_none() && doc.view_aids().reference.is_none());
        assert!(editor.view.reference.is_none());
    }

    #[test]
    fn importing_a_psd_through_the_dialog_changes_the_document_in_one_step() {
        use tsukumoe_psd::writer::{LayerSpec, Node, PsdSpec, write};
        let dir = scratch("psd");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.psd");
        let layer = Node::Layer(LayerSpec::solid("bg", 0, 0, 8, 8, [1, 2, 3, 255]));
        std::fs::write(&file, write(&PsdSpec::new(8, 8, vec![layer]))).unwrap();

        let ctx = Context::default();
        let mut none = plain();
        assert!(none.run_action(&ctx, "file.import-psd"));
        assert!(none.dialog.is_none(), "needs a project");

        let mut editor = open_minimal();
        assert!(editor.run_action(&ctx, "file.import-psd"));
        let Some(Dialog::PsdImport(mut state)) = editor.dialog.take() else {
            panic!("the dialog did not open");
        };
        state.path = file.display().to_string();
        state.load_blocking(editor.doc.as_ref().unwrap());
        assert!(state.can_confirm());
        editor.dialog = Some(Dialog::PsdImport(state));
        // The dialog draws in the review stage.
        let mut harness = harness(editor);
        harness.run();
        let mut editor = harness.into_state();
        let Some(Dialog::PsdImport(mut state)) = editor.dialog.take() else {
            panic!("the dialog closed");
        };
        let doc = editor.doc.as_mut().unwrap();
        let before = doc.dispatcher.model().meshes().len();
        state.confirm(doc).unwrap();
        assert_eq!(doc.dispatcher.model().meshes().len(), before + 1);
        assert!(doc.dispatcher.undo());
        assert_eq!(doc.dispatcher.model().meshes().len(), before);
    }

    #[test]
    fn menu_actions_open_their_dialogs_and_unknown_names_are_refused() {
        let ctx = Context::default();
        let mut editor = plain();
        assert!(editor.run_action(&ctx, "file.save-as"));
        assert!(editor.dialog.is_none(), "nothing to save without a project");
        let mut editor = open_minimal();
        assert!(editor.run_action(&ctx, "file.save-as"));
        assert!(matches!(editor.dialog, Some(Dialog::SaveAs(_))));
        assert!(editor.run_action(&ctx, "layout.preset.cubism"));
        assert!(matches!(
            editor.dialog,
            Some(Dialog::ConfirmPreset(Preset::Cubism))
        ));
        assert!(editor.run_action(&ctx, "view.keymap-settings"));
        assert!(matches!(editor.dialog, Some(Dialog::Settings(_))));
        for (action, tab) in [
            ("view.settings", SettingsTab::General),
            ("view.drag-settings", SettingsTab::Controls),
            ("view.pie-settings", SettingsTab::Pie),
            ("view.confirm-settings", SettingsTab::Controls),
            ("view.keymap-settings", SettingsTab::Shortcuts),
        ] {
            assert!(editor.run_action(&ctx, action));
            assert!(
                matches!(&editor.dialog, Some(Dialog::Settings(s)) if s.tab == tab),
                "{action}"
            );
        }
        assert!(editor.run_action(&ctx, "layout.save"));
        assert!(matches!(editor.dialog, Some(Dialog::SaveLayout(_))));
        assert!(!editor.run_action(&ctx, "layout.preset.nope"));
        assert!(!editor.run_action(&ctx, "nonsense.action"));
    }

    #[test]
    fn a_live_inspector_edit_is_one_undo_step() {
        use tsukumoe_core::command::Command;
        let ctx = Context::default();
        let mut editor = open_minimal();
        let tri = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        assert!(editor.submit(
            &ctx,
            Command::AddMesh {
                name: "A".into(),
                part: "Face".into(),
                positions: tri.clone(),
                uvs: tri,
                indices: vec![0, 1, 2],
            }
        ));
        let steps = |e: &Editor| e.doc.as_ref().unwrap().dispatcher.log().len();
        let opacity = |e: &Editor| {
            let m = e.doc.as_ref().unwrap().dispatcher.model();
            m.meshes()
                .get(m.meshes().find("A").unwrap())
                .unwrap()
                .opacity
        };
        let before = steps(&editor);
        for (value, ended) in [(0.9, false), (0.6, false), (0.3, true)] {
            editor.submit_live(
                &ctx,
                Some(Command::SetMeshOpacity {
                    name: "A".into(),
                    opacity: value,
                }),
                "A/mesh-opacity".into(),
                ended,
            );
        }
        assert_eq!(steps(&editor), before + 1);
        assert_eq!(opacity(&editor), 0.3);
        assert!(editor.undo());
        assert_eq!(opacity(&editor), 1.0);
        // Another edit in between ends the merging: the next change is a new step.
        editor.submit_live(
            &ctx,
            Some(Command::SetMeshOpacity {
                name: "A".into(),
                opacity: 0.5,
            }),
            "A/mesh-opacity".into(),
            false,
        );
        assert!(editor.submit(
            &ctx,
            Command::SetMeshDrawOrder {
                name: "A".into(),
                draw_order: 700.0
            }
        ));
        let count = steps(&editor);
        editor.submit_live(
            &ctx,
            Some(Command::SetMeshOpacity {
                name: "A".into(),
                opacity: 0.4,
            }),
            "A/mesh-opacity".into(),
            true,
        );
        assert_eq!(steps(&editor), count + 1);
    }

    #[test]
    fn mesh_keys_send_one_named_command_and_show_why_they_fail() {
        use crate::mesh_tool::Mapper;
        use tsukumoe_core::command::Command;
        let mut editor = open_minimal();
        let ctx = Context::default();
        // A 3 x 3 grid, so an inner vertex can be removed.
        let (mut positions, mut indices) = (Vec::new(), Vec::new());
        for y in 0..3 {
            for x in 0..3 {
                positions.push([x as f32, y as f32]);
            }
        }
        for y in 0..2u32 {
            for x in 0..2u32 {
                let a = y * 3 + x;
                indices.extend([a, a + 1, a + 4, a, a + 4, a + 3]);
            }
        }
        for command in [
            Command::AddPart {
                name: "MeshEditPart".into(),
                parent: None,
            },
            Command::AddMesh {
                name: "MeshEditGrid".into(),
                part: "MeshEditPart".into(),
                positions: positions.clone(),
                uvs: positions.clone(),
                indices,
            },
        ] {
            assert!(editor.submit(&ctx, command));
        }
        editor.view.tool = Tool::Mesh;
        editor.mesh_tool.set_mesh(Some("MeshEditGrid"));
        let steps = editor.doc.as_ref().unwrap().dispatcher.log().len();
        // Nothing selected: refused with a message, no command.
        assert!(editor.run_action(&ctx, "mesh.delete-vertices"));
        assert_eq!(editor.doc.as_ref().unwrap().dispatcher.log().len(), steps);
        // Select the middle vertex and delete it.
        let m = Mapper {
            origin: [0.0, 0.0],
            size: [200.0, 200.0],
            view: [0.0, 0.0, 2.0, 2.0],
        };
        let indices = {
            let d = &editor.doc.as_ref().unwrap().dispatcher;
            d.model()
                .meshes()
                .get(d.model().meshes().find("MeshEditGrid").unwrap())
                .unwrap()
                .indices
                .clone()
        };
        editor
            .mesh_tool
            .click(&positions, &indices, &m, [100.0, 100.0], false);
        assert!(editor.run_action(&ctx, "mesh.delete-vertices"));
        // It asks first, and nothing changes (the selection stays) until the yes.
        assert!(matches!(
            &editor.dialog,
            Some(Dialog::Confirm(p)) if p.kind == crate::confirm::Kind::Vertices && p.count.is_none()
        ));
        assert_eq!(editor.doc.as_ref().unwrap().dispatcher.log().len(), steps);
        assert_eq!(editor.mesh_tool.vertices().len(), 1);
        let Some(Dialog::Confirm(pending)) = editor.dialog.take() else {
            panic!("a pending deletion");
        };
        editor.run_then(&ctx, pending.then);
        assert!(editor.mesh_tool.vertices().is_empty());
        let d = &mut editor.doc.as_mut().unwrap().dispatcher;
        assert_eq!(d.log().len(), steps + 1);
        assert_eq!(
            d.name_of(steps).as_deref(),
            Some("mesh_remove_vertices: MeshEditGrid")
        );
        let count = |d: &crate::dispatcher::Dispatcher| {
            let model = d.model();
            model
                .meshes()
                .get(model.meshes().find("MeshEditGrid").unwrap())
                .unwrap()
                .positions
                .len()
        };
        assert_eq!(count(d), 8);
        assert!(d.undo());
        assert_eq!(count(d), 9);
        // C needs the texture of the mesh; the test project has none, so it
        // says so and sends nothing.
        let before = editor.doc.as_ref().unwrap().dispatcher.log().len();
        assert!(editor.run_action(&ctx, "mesh.contour"));
        assert_eq!(editor.doc.as_ref().unwrap().dispatcher.log().len(), before);
        // G fills a grid: one more step, named, and one undo returns.
        assert!(editor.run_action(&ctx, "mesh.fill-grid"));
        let d = &mut editor.doc.as_mut().unwrap().dispatcher;
        assert_eq!(d.log().len(), steps + 1);
        assert_eq!(
            d.name_of(steps).as_deref(),
            Some("mesh_fill_grid: MeshEditGrid")
        );
        assert!(count(d) > 9);
        let laid = count(d);
        // + and - re-lay the grid as that same one step.
        assert!(editor.run_action(&ctx, "viewport.zoom-in"));
        let d = &editor.doc.as_ref().unwrap().dispatcher;
        assert_eq!(d.log().len(), steps + 1);
        assert!(count(d) > laid);
        assert!(editor.run_action(&ctx, "viewport.zoom-out"));
        let d = &mut editor.doc.as_mut().unwrap().dispatcher;
        assert_eq!(d.log().len(), steps + 1);
        assert_eq!(count(d), laid);
        assert!(d.undo());
        assert_eq!(count(d), 9);
        // Repeat runs the last mesh action again (here the grid fill, as one more step).
        assert!(editor.run_action(&ctx, "edit.repeat"));
        let d = &mut editor.doc.as_mut().unwrap().dispatcher;
        assert_eq!(d.log().len(), steps + 1);
        assert_eq!(
            d.name_of(steps).as_deref(),
            Some("mesh_fill_grid: MeshEditGrid")
        );
        assert!(d.undo());
        // Other tools ignore the keys.
        editor.view.tool = Tool::Select;
        editor
            .mesh_tool
            .click(&positions, &indices, &m, [100.0, 100.0], false);
        assert!(editor.run_action(&ctx, "mesh.delete-vertices"));
        assert_eq!(count(&editor.doc.as_ref().unwrap().dispatcher), 9);
        // Outside the mesh tool, mesh.retriangulate does not hijack the active tool,
        // and the keymap resolves D to tool.deformer instead of mesh.retriangulate.
        assert!(editor.run_action(&ctx, "mesh.retriangulate"));
        assert_eq!(editor.view.tool, Tool::Select);
        assert_eq!(
            crate::actions::context_of("mesh.retriangulate"),
            Some("viewport:mesh")
        );
        assert_eq!(crate::actions::context_of("tool.deformer"), None);
    }

    #[test]
    fn several_selected_meshes_get_a_parent_in_one_step_and_a_deformer_with_children_can_go() {
        use crate::deformer_ops::Target;
        use crate::view::Selection;
        use tsukumoe_core::command::Command;
        let mut editor = open_minimal();
        let ctx = Context::default();
        let tri = vec![[0.0, 0.0], [2.0, 0.0], [2.0, 3.0]];
        let mut commands = vec![Command::AddPart {
            name: "MP".into(),
            parent: None,
        }];
        for name in ["MA", "MB"] {
            commands.push(Command::AddMesh {
                name: name.into(),
                part: "MP".into(),
                positions: tri.clone(),
                uvs: vec![[0.0, 0.0]; 3],
                indices: vec![0, 1, 2],
            });
        }
        for command in commands {
            assert!(editor.submit(&ctx, command));
        }
        // A warp around MA, then both meshes are put under it with one click.
        editor.view.selection = Some(Selection::Mesh("MA".into()));
        assert!(editor.run_action(&ctx, "deformer.create-warp"));
        let steps = |e: &Editor| e.doc.as_ref().unwrap().dispatcher.log().len();
        let base = steps(&editor);
        editor.apply_tree_out(
            &ctx,
            tree::Out::Reparent(
                vec![Target::Mesh("MA".into()), Target::Mesh("MB".into())],
                Some("Warp".into()),
            ),
        );
        assert_eq!(steps(&editor), base + 1, "one undo step for both");
        let parent_of = |e: &Editor, n: &str| {
            let m = e.doc.as_ref().unwrap().dispatcher.model();
            m.meshes().get(m.meshes().find(n).unwrap()).unwrap().parent
        };
        assert!(parent_of(&editor, "MA").is_some() && parent_of(&editor, "MB").is_some());
        // Deleting the warp frees the meshes instead of being refused.
        let before = steps(&editor);
        editor.delete_items(&ctx, &[Selection::Warp("Warp".into())]);
        assert_eq!(steps(&editor), before + 1);
        assert!(parent_of(&editor, "MA").is_none() && parent_of(&editor, "MB").is_none());
        let model = editor.doc.as_ref().unwrap().dispatcher.model();
        assert!(model.warps().find("Warp").is_none() && model.validate().is_empty());
    }

    #[test]
    fn the_deformer_keys_wrap_the_selection_and_undo_in_one_step() {
        use crate::view::Selection;
        use tsukumoe_core::command::Command;
        let mut editor = open_minimal();
        let ctx = Context::default();
        for command in [
            Command::AddPart {
                name: "DefPart".into(),
                parent: None,
            },
            Command::AddMesh {
                name: "DefMesh".into(),
                part: "DefPart".into(),
                positions: vec![[0.0, 0.0], [2.0, 0.0], [2.0, 3.0]],
                uvs: vec![[0.0, 0.0]; 3],
                indices: vec![0, 1, 2],
            },
        ] {
            assert!(editor.submit(&ctx, command));
        }
        let steps = |e: &Editor| e.doc.as_ref().unwrap().dispatcher.log().len();
        let base = steps(&editor);
        // Nothing selected: a message and no command.
        assert!(editor.run_action(&ctx, "deformer.create-warp"));
        assert_eq!(steps(&editor), base);
        // A mesh selected: one command, the warp is selected and the tool switches.
        editor.view.selection = Some(Selection::Mesh("DefMesh".into()));
        editor.deformer_tool.grid = (2, 3);
        editor.deformer_tool.grid_auto = false;
        assert!(editor.run_action(&ctx, "deformer.create-warp"));
        assert_eq!(steps(&editor), base + 1);
        assert_eq!(editor.view.selection, Some(Selection::Warp("Warp".into())));
        assert_eq!(editor.view.tool, Tool::Deformer);
        let d = &mut editor.doc.as_mut().unwrap().dispatcher;
        assert_eq!(
            d.name_of(base).as_deref(),
            Some("deformer_create_warp: Warp")
        );
        let warp = d.model().warps().find("Warp").unwrap();
        assert_eq!(d.model().warps().get(warp).unwrap().base_points.len(), 12);
        assert!(d.undo());
        assert!(d.model().warps().find("Warp").is_none());
        // Several meshes selected: one warp around all of them, one undo step.
        assert!(editor.submit(
            &ctx,
            Command::AddMesh {
                name: "DefMesh2".into(),
                part: "DefPart".into(),
                positions: vec![[8.0, 0.0], [10.0, 0.0], [10.0, 3.0]],
                uvs: vec![[0.0, 0.0]; 3],
                indices: vec![0, 1, 2],
            }
        ));
        editor
            .view
            .select_meshes(vec!["DefMesh".into(), "DefMesh2".into()]);
        let before = steps(&editor);
        assert!(editor.run_action(&ctx, "deformer.create-warp"));
        assert_eq!(steps(&editor), before + 1);
        let d = &mut editor.doc.as_mut().unwrap().dispatcher;
        let warp = d.model().warps().find("Warp").unwrap();
        let mesh_parent = |d: &crate::dispatcher::Dispatcher, n: &str| {
            let id = d.model().meshes().find(n).unwrap();
            d.model().meshes().get(id).unwrap().parent
        };
        use tsukumoe_core::rig::DeformerRef;
        assert_eq!(mesh_parent(d, "DefMesh"), Some(DeformerRef::Warp(warp)));
        assert_eq!(mesh_parent(d, "DefMesh2"), Some(DeformerRef::Warp(warp)));
        let grid = &d.model().warps().get(warp).unwrap().base_points;
        assert!(grid[0][0] < 0.0 && grid.last().unwrap()[0] > 10.0);
        assert!(d.undo());
        assert_eq!(mesh_parent(d, "DefMesh"), None);
        assert_eq!(mesh_parent(d, "DefMesh2"), None);
        // A part selected: the rotation deformer wraps the meshes under it.
        editor.view.selection = Some(Selection::Part("DefPart".into()));
        assert!(editor.run_action(&ctx, "deformer.create-rotation"));
        assert_eq!(
            editor.view.selection,
            Some(Selection::Rotation("Rotation".into()))
        );
        let d = &editor.doc.as_ref().unwrap().dispatcher;
        let mesh = d.model().meshes().find("DefMesh").unwrap();
        assert!(d.model().meshes().get(mesh).unwrap().parent.is_some());
    }

    #[test]
    fn the_tree_renames_deletes_duplicates_and_moves_through_the_one_door() {
        use crate::tree_model::Kind;
        use tsukumoe_core::command::Command;
        let mut editor = open_minimal();
        let ctx = Context::default();
        for command in [
            Command::AddPart {
                name: "TreeA".into(),
                parent: None,
            },
            Command::AddPart {
                name: "TreeB".into(),
                parent: Some("TreeA".into()),
            },
            Command::AddMesh {
                name: "TreeMesh".into(),
                part: "TreeB".into(),
                positions: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
                uvs: vec![[0.0, 0.0]; 3],
                indices: vec![0, 1, 2],
            },
        ] {
            assert!(editor.submit(&ctx, command));
        }
        let steps = |e: &Editor| e.doc.as_ref().unwrap().dispatcher.log().len();
        let model = |e: &Editor| {
            let d = &e.doc.as_ref().unwrap().dispatcher;
            (
                d.model().meshes().find("TreeMesh").is_some(),
                d.model().parts().find("TreeB").is_some(),
            )
        };
        let base = steps(&editor);
        // Rename: one step, named, and the selection follows.
        editor.view.select_only(Selection::Mesh("TreeMesh".into()));
        editor.apply_tree_out(
            &ctx,
            tree::Out::Rename {
                kind: Kind::Mesh,
                from: "TreeMesh".into(),
                to: "Renamed".into(),
            },
        );
        assert_eq!(steps(&editor), base + 1);
        assert_eq!(
            editor.view.selection,
            Some(Selection::Mesh("Renamed".into()))
        );
        let d = &editor.doc.as_ref().unwrap().dispatcher;
        assert_eq!(
            d.name_of(base).as_deref(),
            Some("tree_rename: TreeMesh -> Renamed")
        );
        // A rename says once that outside users of the old name are not updated.
        assert!(!editor.toasts.is_empty());
        // A taken name is refused and the model stays.
        editor.apply_tree_out(
            &ctx,
            tree::Out::Rename {
                kind: Kind::Part,
                from: "TreeB".into(),
                to: "TreeA".into(),
            },
        );
        assert_eq!(steps(&editor), base + 1);
        // Duplicate: the copy is selected, one step.
        editor.apply_tree_out(
            &ctx,
            tree::Out::Duplicate(vec![Selection::Mesh("Renamed".into())]),
        );
        assert_eq!(steps(&editor), base + 2);
        assert_eq!(
            editor.view.selection,
            Some(Selection::Mesh("Renamed.copy".into()))
        );
        // Move to another part.
        editor.apply_tree_out(
            &ctx,
            tree::Out::SetPart(Selection::Mesh("Renamed.copy".into()), Some("TreeA".into())),
        );
        assert_eq!(steps(&editor), base + 3);
        // A part with something under it asks first; nothing goes until it is confirmed.
        editor.apply_tree_out(
            &ctx,
            tree::Out::Delete(vec![Selection::Part("TreeB".into())]),
        );
        assert!(matches!(
            &editor.dialog,
            Some(Dialog::Confirm(p)) if p.kind == crate::confirm::Kind::Tree && p.count == Some(2)
        ));
        assert_eq!(steps(&editor), base + 3);
        assert_eq!(model(&editor), (false, true));
        editor.delete_items(&ctx, &[Selection::Part("TreeB".into())]);
        assert_eq!(steps(&editor), base + 4);
        assert!(editor.view.selection.is_none());
        let d = &mut editor.doc.as_mut().unwrap().dispatcher;
        assert_eq!(d.name_of(base + 3).as_deref(), Some("tree_delete: TreeB"));
        // One undo brings the part and its mesh back.
        assert!(d.undo());
        assert!(
            d.model().parts().find("TreeB").is_some()
                && d.model().meshes().find("Renamed").is_some()
        );
        assert!(d.model().validate().is_empty());
        // A mesh asks too, and goes with the yes; switched off, it goes at once.
        editor.dialog = None;
        editor.apply_tree_out(
            &ctx,
            tree::Out::Delete(vec![Selection::Mesh("Renamed.copy".into())]),
        );
        assert!(matches!(editor.dialog, Some(Dialog::Confirm(_))));
        editor.dialog = None;
        editor.confirm.set(crate::confirm::Kind::Tree, false);
        editor.apply_tree_out(
            &ctx,
            tree::Out::Delete(vec![Selection::Mesh("Renamed.copy".into())]),
        );
        assert!(editor.dialog.is_none());
        // The undone step is replaced by the new one.
        let d = &editor.doc.as_ref().unwrap().dispatcher;
        assert_eq!(
            d.name_of(d.log().len() - 1).as_deref(),
            Some("tree_delete: Renamed.copy")
        );
    }

    #[test]
    fn a_deletion_asks_until_its_kind_is_switched_off_and_that_is_saved() {
        let dir = std::env::temp_dir().join(format!("tsukumoe-app-confirm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut editor = open_minimal();
        editor.settings_dir = Some(dir.clone());
        let ctx = Context::default();
        let create = |e: &mut Editor| {
            let op = crate::param_ops::create_parameter(e.doc.as_ref().unwrap().dispatcher.model());
            e.apply_parameter_out(&ctx, parameters::Out::Op(op));
        };
        let delete = |e: &mut Editor| {
            let op = crate::param_ops::delete_parameter(
                e.doc.as_ref().unwrap().dispatcher.model(),
                "Param",
            )
            .unwrap();
            e.apply_parameter_out(
                &ctx,
                parameters::Out::Confirm(crate::confirm::Kind::Parameter, "Param".into(), op),
            );
        };
        let steps = |e: &Editor| e.doc.as_ref().unwrap().dispatcher.log().len();
        create(&mut editor);
        let base = steps(&editor);
        delete(&mut editor);
        assert!(matches!(
            &editor.dialog,
            Some(Dialog::Confirm(p)) if p.kind == crate::confirm::Kind::Parameter
        ));
        assert_eq!(steps(&editor), base);
        // Switched off: it goes at once, and the choice survives a restart.
        editor.dialog = None;
        editor.confirm.set(crate::confirm::Kind::Parameter, false);
        editor.save_confirm(&ctx);
        delete(&mut editor);
        assert!(editor.dialog.is_none());
        assert_eq!(steps(&editor), base + 1);
        let again = Editor::new(Some(dir.clone()));
        assert!(
            !again.confirm.asks(crate::confirm::Kind::Parameter)
                && again.confirm.asks(crate::confirm::Kind::Tree)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_panel_actions_bring_a_panel_to_the_front_in_this_workspace_only() {
        use crate::workspace::PANELS;
        let ctx = Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear();
        let mut editor = Editor::new(None);
        for id in PANELS {
            assert!(editor.run_action(&ctx, &format!("panel.show.{id}")), "{id}");
            let layout = editor.layouts.current(editor.workspace);
            assert!(layout.is_visible(id), "{id} shows after its action");
        }
        // A tab group shows one tab at a time: selecting one hides the other.
        editor.run_action(&ctx, "panel.show.tree");
        editor.run_action(&ctx, "panel.show.deformers");
        let layout = editor.layouts.current(editor.workspace);
        assert!(layout.is_visible("deformers") && !layout.is_visible("tree"));
        // The menu says so too.
        let entries = editor.menu_entries(&ctx);
        let checked = |action: &str| {
            fn find(entries: &[menu::Entry], action: &str) -> Option<Option<bool>> {
                entries.iter().find_map(|e| match e {
                    menu::Entry::Item {
                        action: a, checked, ..
                    } if a == action => Some(*checked),
                    menu::Entry::Sub { entries, .. } => find(entries, action),
                    _ => None,
                })
            }
            find(&entries, action).flatten()
        };
        assert_eq!(checked("panel.show.deformers"), Some(true));
        assert_eq!(checked("panel.show.tree"), Some(false));
        // The other workspace keeps its own layout.
        let other = Workspace::ALL
            .iter()
            .copied()
            .find(|w| *w != editor.workspace)
            .unwrap();
        let before = editor.layouts.current(other).clone();
        editor.run_action(&ctx, "panel.show.history");
        assert_eq!(*editor.layouts.current(other), before);
        // A layout that lacks the panel gets it in the right strip.
        let layout = editor.layouts.current_mut(editor.workspace);
        layout.remove("bones");
        assert!(!layout.contains("bones"));
        editor.run_action(&ctx, "panel.show.bones");
        let layout = editor.layouts.current(editor.workspace);
        assert!(layout.right.panels.contains(&"bones".to_owned()) && layout.is_visible("bones"));
        // An unknown panel is not an action.
        assert!(!editor.run_action(&ctx, "panel.show.nope"));
    }

    #[test]
    fn the_tab_style_is_chosen_from_the_menu_and_kept_in_the_settings() {
        let dir = scratch("tab-style");
        let ctx = Context::default();
        let mut editor = Editor::new(Some(dir.clone()));
        assert_eq!(editor.tab_style, TabStyle::Full);
        assert!(editor.run_action(&ctx, "view.tab-style.compact"));
        assert_eq!(editor.tab_style, TabStyle::Compact);
        // A new editor reads it back.
        assert_eq!(Editor::new(Some(dir.clone())).tab_style, TabStyle::Compact);
        assert!(editor.run_action(&ctx, "view.tab-style.full"));
        assert_eq!(Editor::new(Some(dir.clone())).tab_style, TabStyle::Full);
        // A damaged setting gives the default.
        crate::settings::write(&dir, STATE_FILE, r#"{"tab_style":"wide"}"#).unwrap();
        assert_eq!(Editor::new(Some(dir.clone())).tab_style, TabStyle::Full);
        assert!(!editor.run_action(&ctx, "view.tab-style.wide"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_tree_state_is_saved_per_workspace_and_comes_back() {
        use crate::tree_model::{Kind, Sort};
        let dir = scratch("tree-state");
        let ctx = Context::default();
        let mut editor = Editor::new(Some(dir.clone()));
        editor.view.parts.filter = "eye".into();
        editor.view.parts.sort = Sort::Name;
        editor.view.deformers.toggle_kind(Kind::Rotation);
        editor.save_trees(&ctx);
        // The other workspace has its own state, starting from the default.
        let other = Workspace::ALL
            .iter()
            .copied()
            .find(|w| *w != editor.workspace)
            .unwrap();
        let first = editor.workspace;
        editor.switch_workspace(other);
        assert_eq!(editor.view.parts.filter, "");
        editor.view.parts.hidden_only = true;
        editor.save_trees(&ctx);
        editor.switch_workspace(first);
        assert_eq!(editor.view.parts.filter, "eye");
        assert!(!editor.view.parts.hidden_only);
        // A new editor reads both back.
        let mut again = Editor::new(Some(dir.clone()));
        assert_eq!(again.workspace, first);
        assert_eq!(again.view.parts.filter, "eye");
        assert_eq!(again.view.parts.sort, Sort::Name);
        assert!(again.view.deformers.kinds.contains(&Kind::Rotation));
        again.switch_workspace(other);
        assert!(again.view.parts.hidden_only && again.view.parts.filter.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn closed_folders_survive_opening_a_project_and_forget_names_that_are_gone() {
        let dir = scratch("tree-folders");
        let ctx = Context::default();
        let mut editor = open_minimal();
        editor.settings_dir = Some(dir.clone());
        // `Fold` is a part with a part in it; `Gone` does not exist.
        for (name, parent) in [("Fold", None), ("Inside", Some("Fold"))] {
            assert!(editor.submit(
                &ctx,
                tsukumoe_core::command::Command::AddPart {
                    name: name.into(),
                    parent: parent.map(Into::into),
                }
            ));
        }
        editor.view.parts.set_open("p:Fold", false);
        editor.view.parts.set_open("p:Gone", false);
        editor.save_trees(&ctx);
        assert!(editor.view.parts.collapsed.contains("p:Fold"));
        assert!(!editor.view.parts.collapsed.contains("p:Gone"));
        // Reopening the project keeps what was closed.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tsukumoe-format/tests/fixtures/minimal");
        // (The reopened project has no `Fold`, so the closed state goes with it.)
        editor.view.parts.set_open("p:Face", false);
        editor.open(&path).unwrap();
        assert!(editor.view.parts.collapsed.contains("p:Face"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_damaged_tree_file_gives_the_defaults_without_failing() {
        let dir = scratch("tree-damaged");
        for text in [
            "",
            "not json",
            "[1,2]",
            r#"{"modeling":7,"animation":{"parts":{"sort":"x"}}}"#,
        ] {
            crate::settings::write(&dir, TREE_FILE, text).unwrap();
            let editor = Editor::new(Some(dir.clone()));
            assert!(editor.view.parts.collapsed.is_empty() && editor.view.parts.filter.is_empty());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reset_puts_the_selected_deformers_back_in_one_step_and_says_when_there_is_nothing_to_do() {
        use tsukumoe_core::command::{Command, RotationBase};
        let mut editor = open_minimal();
        let ctx = Context::default();
        for command in [
            Command::AddPart {
                name: "ResetPart".into(),
                parent: None,
            },
            Command::AddWarpDeformer {
                name: "ResetWarp".into(),
                part: "ResetPart".into(),
                parent: None,
                rows: 1,
                columns: 1,
                base_points: vec![[0.0, 0.0], [2.0, 0.0], [0.0, 2.0], [2.0, 2.0]],
            },
            // Bent after it was made: a reset goes back to the made grid.
            Command::SetWarpBasePoints {
                name: "ResetWarp".into(),
                points: vec![[0.0, 0.0], [2.0, 0.3], [0.0, 2.0], [2.0, 2.0]],
            },
            Command::AddRotationDeformer {
                name: "ResetTurn".into(),
                part: "ResetPart".into(),
                parent: None,
                base: RotationBase {
                    origin: [1.0, 1.0],
                    angle_degrees: 25.0,
                    scale: 1.0,
                    reflect_x: false,
                    reflect_y: false,
                },
            },
        ] {
            assert!(editor.submit(&ctx, command));
        }
        let steps = |e: &Editor| e.doc.as_ref().unwrap().dispatcher.log().len();
        let base = steps(&editor);
        // Nothing selected: a message, no step.
        assert!(editor.run_action(&ctx, "deformer.reset"));
        assert_eq!(steps(&editor), base);
        // Both selected: one step.
        editor.view.select_all(vec![
            Selection::Warp("ResetWarp".into()),
            Selection::Rotation("ResetTurn".into()),
        ]);
        assert!(editor.run_action(&ctx, "deformer.reset"));
        assert_eq!(steps(&editor), base + 1);
        let d = &mut editor.doc.as_mut().unwrap().dispatcher;
        assert_eq!(d.name_of(base).as_deref(), Some("deformer_reset: 2 items"));
        let turn = d
            .model()
            .rotations()
            .get(d.model().rotations().find("ResetTurn").unwrap())
            .unwrap();
        assert_eq!(
            (turn.base.angle_degrees, turn.base.origin),
            (0.0, [1.0, 1.0])
        );
        let warp = d
            .model()
            .warps()
            .get(d.model().warps().find("ResetWarp").unwrap())
            .unwrap();
        assert_eq!(warp.base_points[1], [2.0, 0.0]);
        // Reset again: already initial, so nothing happens.
        assert!(editor.run_action(&ctx, "deformer.reset"));
        assert_eq!(steps(&editor), base + 1);
        // The tree's menu asks the same way.
        let d = &mut editor.doc.as_mut().unwrap().dispatcher;
        assert!(d.undo());
        editor.apply_tree_out(
            &ctx,
            tree::Out::Reset(vec![Selection::Warp("ResetWarp".into())]),
        );
        assert_eq!(steps(&editor), base + 1);
        let d = &editor.doc.as_ref().unwrap().dispatcher;
        assert_eq!(
            d.name_of(base).as_deref(),
            Some("deformer_reset: ResetWarp")
        );
    }

    #[test]
    fn moving_an_axis_is_one_named_step_that_keeps_the_children_and_a_failure_says_why() {
        use tsukumoe_core::command::{Command, RotationBase};
        let mut editor = open_minimal();
        let ctx = Context::default();
        for command in [
            Command::AddPart {
                name: "AxisPart".into(),
                parent: None,
            },
            Command::AddRotationDeformer {
                name: "AxisRot".into(),
                part: "AxisPart".into(),
                parent: None,
                base: RotationBase {
                    origin: [1.0, 1.0],
                    angle_degrees: 30.0,
                    scale: 1.0,
                    reflect_x: false,
                    reflect_y: false,
                },
            },
            Command::AddMesh {
                name: "AxisMesh".into(),
                part: "AxisPart".into(),
                positions: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
                uvs: vec![[0.0, 0.0]; 3],
                indices: vec![0, 1, 2],
            },
            Command::SetMeshParent {
                name: "AxisMesh".into(),
                parent: Some("AxisRot".into()),
            },
        ] {
            assert!(editor.submit(&ctx, command));
        }
        let steps = |e: &Editor| e.doc.as_ref().unwrap().dispatcher.log().len();
        let base = steps(&editor);
        let drawn = |e: &Editor| {
            let m = e.doc.as_ref().unwrap().dispatcher.model();
            let mesh = m
                .meshes()
                .get(m.meshes().find("AxisMesh").unwrap())
                .unwrap();
            let space = tsukumoe_core::deformer_space::Space::of(m, mesh.parent).unwrap();
            mesh.positions
                .iter()
                .map(|&p| space.point_to_world(p))
                .collect::<Vec<_>>()
        };
        let before = drawn(&editor);
        editor.move_axis(&ctx, "AxisRot", [3.0, 0.5]);
        assert_eq!(steps(&editor), base + 1);
        let d = &editor.doc.as_ref().unwrap().dispatcher;
        assert_eq!(
            d.name_of(base).as_deref(),
            Some("deformer_move_axis: AxisRot")
        );
        for (a, b) in before.iter().zip(drawn(&editor)) {
            assert!((a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3);
        }
        // An unknown rotation: a message, no step.
        editor.move_axis(&ctx, "Nope", [0.0, 0.0]);
        assert_eq!(steps(&editor), base + 1);
    }

    #[test]
    fn every_menu_action_is_a_known_action() {
        let ctx = Context::default();
        let mut editor = open_minimal();
        for action in crate::mesh_tool::MENU_ACTIONS {
            assert!(editor.run_action(&ctx, action), "{action}");
        }
        for action in crate::deformer_tool::MENU_ACTIONS {
            assert!(actions::ACTIONS.contains(&action), "{action}");
            assert!(editor.run_action(&ctx, action), "{action}");
        }
    }

    #[test]
    fn a_shortcut_runs_its_action_and_tools_switch() {
        use tsukumoe_core::command::Command;
        let mut editor = open_minimal();
        let ctx = Context::default();
        assert!(editor.submit(
            &ctx,
            Command::AddPart {
                name: "P".into(),
                parent: None
            }
        ));
        let mut h = harness(editor);
        h.run();
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
        h.run();
        assert!(
            !h.state().doc.as_ref().unwrap().dispatcher.can_undo(),
            "Mod+Z undid it"
        );
        h.key_press(egui::Key::M);
        h.run();
        assert_eq!(h.state().view.tool, Tool::Mesh);
        h.state_mut().run_action(&ctx, "nonsense.action");
    }

    fn frame(ctx: &Context, events: Vec<egui::Event>, mut f: impl FnMut(&Context)) {
        let input = egui::RawInput {
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| f(ui.ctx()));
        out.textures_delta.clear();
    }

    #[test]
    fn the_pie_menu_opens_on_its_key_and_releasing_toward_an_item_runs_it() {
        let ctx = Context::default();
        let mut editor = Editor::new(None);
        editor.pie_config = PieConfig::from_json(
            r#"{"items":[{"action":"tool.mesh-edit"},{"action":"tool.deformer"},{"action":"tool.select"},{"action":"edit.redo"}]}"#,
        );
        let at = egui::pos2(400.0, 400.0);
        frame(&ctx, vec![egui::Event::PointerMoved(at)], |ctx| {
            editor.run_action(ctx, "view.pie-menu");
            editor.pie_frame(ctx);
        });
        assert!(editor.pie.is_some(), "open while the key is held");
        // release straight up: the first item
        let key = |pressed| egui::Event::Key {
            key: egui::Key::Q,
            physical_key: Some(egui::Key::Q),
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        frame(
            &ctx,
            vec![
                egui::Event::PointerMoved(at + egui::vec2(0.0, -60.0)),
                key(false),
            ],
            |ctx| {
                editor.pie_frame(ctx);
            },
        );
        assert!(editor.pie.is_none());
        assert_eq!(editor.view.tool, Tool::Mesh);
        // releasing at the center cancels without running anything
        editor.view.tool = Tool::Select;
        frame(&ctx, vec![egui::Event::PointerMoved(at)], |ctx| {
            editor.run_action(ctx, "view.pie-menu");
            editor.pie_frame(ctx);
        });
        frame(&ctx, vec![key(false)], |ctx| editor.pie_frame(ctx));
        assert!(editor.pie.is_none());
        assert_eq!(editor.view.tool, Tool::Select);
    }

    #[test]
    fn a_repeated_key_press_does_not_move_the_open_pie_menu() {
        let ctx = Context::default();
        let mut editor = Editor::new(None);
        editor.pie_config = PieConfig::from_json(
            r#"{"items":[{"action":"tool.mesh-edit"},{"action":"tool.deformer"},{"action":"tool.select"},{"action":"edit.redo"}]}"#,
        );
        let at = egui::pos2(400.0, 400.0);
        frame(&ctx, vec![egui::Event::PointerMoved(at)], |ctx| {
            editor.run_action(ctx, "view.pie-menu");
            editor.pie_frame(ctx);
        });
        // the key repeats while the pointer is elsewhere
        let away = at + egui::vec2(300.0, 0.0);
        frame(&ctx, vec![egui::Event::PointerMoved(away)], |ctx| {
            editor.run_action(ctx, "view.pie-menu");
            editor.pie_frame(ctx);
        });
        // straight up from where it first opened still picks the first item
        let release = egui::Event::Key {
            key: egui::Key::Q,
            physical_key: Some(egui::Key::Q),
            pressed: false,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        frame(
            &ctx,
            vec![
                egui::Event::PointerMoved(at + egui::vec2(0.0, -60.0)),
                release,
            ],
            |ctx| editor.pie_frame(ctx),
        );
        assert_eq!(editor.view.tool, Tool::Mesh);
    }

    #[test]
    fn user_key_assignments_are_saved_and_restored() {
        let dir = scratch("keymap");
        let ctx = Context::default();
        let mut editor = Editor::new(Some(dir.clone()));
        editor.keymap.bind("edit.undo", None, "Mod+Y").unwrap();
        editor.save_keymap(&ctx);
        let again = Editor::new(Some(dir.clone()));
        assert_eq!(
            again.keymap.keys_text("edit.undo", None).as_deref(),
            Some("Mod+Y")
        );
        // a damaged file falls back to the preset
        settings::write(&dir, KEYMAP_FILE, "{").unwrap();
        let broken = Editor::new(Some(dir.clone()));
        assert_eq!(
            broken.keymap.keys_text("edit.undo", None).as_deref(),
            Some("Mod+Z")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn opening_a_missing_project_reports_and_keeps_going() {
        let mut editor = Editor::new(None);
        assert!(editor.open(Path::new("/no/such")).is_err());
        assert!(editor.doc.is_none() && editor.recent.paths().is_empty());
    }

    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../tsukumoe-format/tests/fixtures/minimal")
    }

    fn with_fake(settings: Option<PathBuf>) -> (Editor, crate::picker::Fake, Context) {
        let mut editor = Editor::new(settings);
        let fake = crate::picker::Fake::default();
        editor.picker = Box::new(fake.clone());
        (editor, fake, Context::default())
    }

    fn run(editor: &mut Editor, ctx: &Context, action: &str) {
        assert!(editor.run_action(ctx, action));
        editor.process_pending(ctx, None);
    }

    #[test]
    fn a_cancelled_dialog_does_nothing() {
        let (mut editor, fake, ctx) = with_fake(None);
        for action in [
            "file.new",
            "file.new-from-psd",
            "file.open",
            "file.open-folder",
        ] {
            run(&mut editor, &ctx, action);
        }
        assert!(editor.doc.is_none() && editor.dialog.is_none());
        assert!(editor.last_dir.is_none());
        assert_eq!(
            fake.0.borrow().requests.len(),
            4,
            "new-from-psd stops after the PSD"
        );
    }

    #[test]
    fn new_project_creates_opens_and_remembers_the_folder() {
        let dir = scratch("newproj");
        std::fs::create_dir_all(&dir).unwrap();
        let (mut editor, fake, ctx) = with_fake(Some(dir.join("settings")));
        fake.answer(dir.join("p"));
        run(&mut editor, &ctx, "file.new");
        let doc = editor.doc.as_ref().unwrap();
        assert!(doc.dispatcher.model().meshes().is_empty());
        assert!(dir.join("p/manifest.json").is_file());
        assert_eq!(
            fake.0.borrow().requests[0].kind,
            crate::picker::PickKind::NewFolder
        );
        assert_eq!(editor.last_dir.as_deref(), Some(dir.join("p").as_path()));
        // The next dialog starts there, also after a restart.
        fake.answer(dir.join("p2"));
        run(&mut editor, &ctx, "file.new");
        assert_eq!(
            fake.0.borrow().requests[1].start_dir.as_deref(),
            Some(dir.join("p").as_path())
        );
        let again = Editor::new(Some(dir.join("settings")));
        assert_eq!(again.last_dir, editor.last_dir);
    }

    #[test]
    fn a_folder_that_is_not_empty_is_refused_and_nothing_changes() {
        let dir = scratch("newfull");
        std::fs::create_dir_all(dir.join("full")).unwrap();
        std::fs::write(dir.join("full/keep.txt"), b"x").unwrap();
        let (mut editor, fake, ctx) = with_fake(None);
        editor.open(&fixture()).unwrap();
        fake.answer(dir.join("full"));
        run(&mut editor, &ctx, "file.new");
        assert_eq!(editor.doc.as_ref().unwrap().name(), "minimal");
        assert_eq!(std::fs::read_dir(dir.join("full")).unwrap().count(), 1);
    }

    #[test]
    fn open_save_and_import_use_the_picked_paths() {
        let dir = scratch("picked");
        std::fs::create_dir_all(&dir).unwrap();
        let (mut editor, fake, ctx) = with_fake(None);
        fake.answer(fixture());
        run(&mut editor, &ctx, "file.open-folder");
        assert_eq!(editor.doc.as_ref().unwrap().name(), "minimal");
        assert_eq!(
            fake.0.borrow().requests[0].kind,
            crate::picker::PickKind::OpenFolder
        );
        // Save as: the archive gets its extension; as folder: a folder even with a dot.
        fake.answer(dir.join("saved"));
        run(&mut editor, &ctx, "file.save-as");
        assert!(dir.join("saved.tsukumoe").is_file());
        fake.answer(dir.join("f.v1"));
        run(&mut editor, &ctx, "file.save-as-folder");
        assert!(dir.join("f.v1/manifest.json").is_file());
        // Export: the runtime file gets its extension and the project stays as saved.
        fake.answer(dir.join("out"));
        run(&mut editor, &ctx, "file.export");
        let tmod = std::fs::read(dir.join("out.tmod")).unwrap();
        assert!(!tmod.is_empty());
        assert!(!editor.doc.as_ref().unwrap().dirty());
        // Import PSD: the dialog opens on the picked file.
        fake.answer(dir.join("x.psd"));
        run(&mut editor, &ctx, "file.import-psd");
        let Some(Dialog::PsdImport(state)) = &editor.dialog else {
            panic!("no import dialog");
        };
        assert!(state.path.ends_with("x.psd"));
        // Saving needs a project.
        let (mut none, fake, ctx) = with_fake(None);
        fake.answer(dir.join("y"));
        run(&mut none, &ctx, "file.save-as");
        run(&mut none, &ctx, "file.import-psd");
        run(&mut none, &ctx, "file.export");
        assert!(fake.0.borrow().requests.is_empty());
    }

    #[test]
    fn an_export_packs_the_textures_and_says_so() {
        use tsukumoe_core::command::Command;
        let dir = scratch("atlas-export");
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = Context::default();
        let mut editor = open_minimal();
        // Four meshes with a texture each, added to the project's files.
        let mut commands = vec![Command::AddPart {
            name: "Q".into(),
            parent: None,
        }];
        for i in 0..4u32 {
            commands.push(Command::AddMesh {
                name: format!("T{i}"),
                part: "Q".into(),
                positions: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
                uvs: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
                indices: vec![0, 1, 2, 0, 2, 3],
            });
            commands.push(Command::SetMeshTexture {
                name: format!("T{i}"),
                texture: i,
            });
        }
        for c in commands {
            assert!(editor.submit(&ctx, c));
        }
        for i in 0..4 {
            let png = tsukumoe_psd::Image {
                width: 8,
                height: 8,
                rgba: vec![40 * (i as u8 + 1); 8 * 8 * 4],
            }
            .to_png()
            .unwrap();
            editor
                .doc
                .as_mut()
                .unwrap()
                .put_file(&format!("textures/t{i}.png"), png);
        }
        let report = editor.export_runtime(&dir.join("packed.tmod")).unwrap();
        assert!(report.after < report.before, "{report:?}");
        editor.options.atlas = false;
        let plain = editor.export_runtime(&dir.join("plain.tmod")).unwrap();
        assert_eq!(plain.before, plain.after);
    }

    fn psd_file(dir: &Path) -> PathBuf {
        use tsukumoe_psd::writer::{LayerSpec, Node, PsdSpec, write};
        let layer = Node::Layer(LayerSpec::solid("bg", 0, 0, 8, 8, [1, 2, 3, 255]));
        let file = dir.join("a.psd");
        std::fs::write(&file, write(&PsdSpec::new(8, 8, vec![layer]))).unwrap();
        file
    }

    #[test]
    fn a_new_project_from_a_psd_imports_in_one_step_or_leaves_nothing() {
        let dir = scratch("fromps");
        std::fs::create_dir_all(&dir).unwrap();
        let psd = psd_file(&dir);
        let (mut editor, fake, ctx) = with_fake(None);
        editor.open(&fixture()).unwrap();

        // Confirmed: one undo reverts the import; the project folder stays.
        fake.answer(&psd);
        fake.answer(dir.join("p"));
        run(&mut editor, &ctx, "file.new-from-psd");
        let Some(Dialog::PsdImport(mut state)) = editor.dialog.take() else {
            panic!("no import dialog");
        };
        state.load_blocking(editor.doc.as_ref().unwrap());
        state.confirm(editor.doc.as_mut().unwrap()).unwrap();
        editor.psd_dialog_closed(&state);
        let doc = editor.doc.as_mut().unwrap();
        assert_eq!(doc.dispatcher.model().meshes().len(), 1);
        assert!(doc.dispatcher.undo());
        assert!(doc.dispatcher.model().meshes().is_empty());
        assert!(editor.stash.is_none() && dir.join("p/manifest.json").is_file());

        // Cancelled: the folder is gone and the earlier project is back.
        let (mut editor, fake, _) = with_fake(None);
        editor.open(&fixture()).unwrap();
        fake.answer(&psd);
        fake.answer(dir.join("q"));
        run(&mut editor, &ctx, "file.new-from-psd");
        assert!(dir.join("q").is_dir());
        let Some(Dialog::PsdImport(state)) = editor.dialog.take() else {
            panic!("no import dialog");
        };
        editor.psd_dialog_closed(&state);
        assert!(!dir.join("q").exists());
        assert_eq!(editor.doc.as_ref().unwrap().name(), "minimal");
    }

    #[test]
    fn export_frames_without_a_picked_motion_writes_nothing() {
        let dir = scratch("frames");
        let (mut editor, fake, ctx) = with_fake(None);
        editor.open(&fixture()).unwrap();
        fake.answer(dir.join("none"));
        run(&mut editor, &ctx, "file.export-frames");
        assert!(!dir.join("none").exists());
    }

    #[test]
    fn unsaved_changes_guard_blocks_replacing_dirty_document() {
        let (mut editor, _fake, ctx) = with_fake(None);
        editor.open(&fixture()).unwrap();
        editor.submit(
            &ctx,
            tsukumoe_core::command::Command::AddPart {
                name: "DirtyPart".into(),
                parent: None,
            },
        );
        assert!(editor.doc.as_ref().unwrap().dirty());
        editor.run_action(&ctx, "file.open");
        assert!(
            matches!(
                editor.dialog,
                Some(Dialog::UnsavedChanges(UnsavedAction::Action(ref a))) if a == "file.open"
            ),
            "expected UnsavedChanges dialog when opening over a dirty document"
        );
    }
}
