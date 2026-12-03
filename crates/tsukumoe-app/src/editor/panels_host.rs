// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Dock panel host, unified panel event dispatch, menu bar, title sync, and
//! status bar.

use super::*;

impl Editor {
    /// The menu as shown now, from [`menu::MENU`] and the editor's state.
    pub fn menu_entries(&self, ctx: &Context) -> Vec<menu::Entry> {
        let (can_undo, can_redo) = (self.can_undo(), self.can_redo());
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
            flip_x: self.view.camera.flip_x,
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
    pub(super) fn menu_bar(&mut self, ui: &mut Ui, maximized: bool) {
        let ctx = ui.ctx().clone();
        let t = |key: &str| tr(&ctx, key);
        let native = self.native_menu;
        let entries = (!native).then(|| self.menu_entries(&ctx));
        let mut chosen = None;
        let mut switch = None;
        let name = self.doc.as_ref().map(|d| (d.name().to_owned(), d.dirty()));
        let workspace = self.workspace;
        let has_doc = self.doc.is_some();
        let can_undo = self.can_undo();
        let can_redo = self.can_redo();
        let with_key = |label_key: &str, action: &str| {
            let base = t(label_key);
            match self.keymap.shortcut_text(&ctx, action) {
                Some(k) => format!("{base} ({k})"),
                None => base,
            }
        };
        let undo_tip = with_key("menu-undo", "edit.undo");
        let redo_tip = with_key("menu-redo", "edit.redo");
        let save_tip = with_key("menu-save", "file.save");
        let palette_tip = with_key("menu-palette", "view.palette");
        let settings_tip = with_key("menu-settings", "view.settings");
        let op = titlebar::show(ui, titlebar::CHROME, maximized, |ui| {
            ui.label(egui::RichText::new(t("app-title")).strong());
            ui.add_space(4.0);
            if let Some((name, dirty)) = &name {
                let shown = format!("{name}{}", if *dirty { " \u{25cf}" } else { "" });
                let muted = tsukumoe_ui::Theme::get(&ctx).colors.text_muted;
                ui.scope(|ui| {
                    ui.set_max_width(180.0);
                    ui.add(
                        egui::Label::new(egui::RichText::new(&shown).color(muted)).truncate(),
                    )
                    .on_hover_text(&shown);
                });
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
                if tsukumoe_ui::icon_button(ui, Icon::Undo, &undo_tip, Variant::Ghost).clicked() {
                    chosen = Some("edit.undo".into());
                }
            });
            ui.add_enabled_ui(can_redo, |ui| {
                if tsukumoe_ui::icon_button(ui, Icon::Redo, &redo_tip, Variant::Ghost).clicked() {
                    chosen = Some("edit.redo".into());
                }
            });
            ui.add_enabled_ui(has_doc, |ui| {
                if tsukumoe_ui::icon_button(ui, Icon::Save, &save_tip, Variant::Ghost).clicked() {
                    chosen = Some("file.save".into());
                }
            });
            if tsukumoe_ui::icon_button(ui, Icon::Search, &palette_tip, Variant::Ghost).clicked() {
                chosen = Some("view.palette".into());
            }
            if tsukumoe_ui::icon_button(ui, Icon::Settings, &settings_tip, Variant::Ghost).clicked()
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
    pub(super) fn sync_window_title(&mut self, ctx: &Context) {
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

    pub(super) fn status_bar(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let selected = self.view.selected();
        let tool = self.view.tool;
        let proportional = self.view.proportional.on;
        let snap = self.view.aids.snap;
        let grid = self.view.aids.grid;
        let mut clear_error = false;
        ui.horizontal(|ui| match &self.doc {
            Some(doc) => {
                let muted = tsukumoe_ui::Theme::get(&ctx).colors.text_muted;
                if let Some(icon) = crate::actions::icon_of(tool.action()) {
                    tsukumoe_ui::icon(ui, icon, muted);
                }
                hint(ui, tr(&ctx, &crate::actions::label_key(tool.action())));
                ui.separator();
                ui.scope(|ui| {
                    ui.set_max_width(160.0);
                    ui.add(
                        egui::Label::new(egui::RichText::new(doc.name()).color(muted)).truncate(),
                    )
                    .on_hover_text(doc.name());
                });
                if doc.dirty() {
                    tsukumoe_ui::badge(ui, &tr(&ctx, "app-unsaved"), Tone::Warning);
                }
                if proportional {
                    tsukumoe_ui::badge(ui, &tr(&ctx, "action-proportional-toggle"), Tone::Neutral);
                }
                if snap {
                    tsukumoe_ui::badge(ui, &tr(&ctx, "view-aids-snap"), Tone::Neutral);
                }
                if grid {
                    tsukumoe_ui::badge(ui, &tr(&ctx, "view-aids-grid"), Tone::Neutral);
                }
                if let Some(e) = doc.dispatcher.error() {
                    let err_color = tsukumoe_ui::Theme::get(&ctx).colors.error;
                    ui.scope(|ui| {
                        ui.set_max_width(280.0);
                        ui.add(
                            egui::Label::new(egui::RichText::new(e).color(err_color)).truncate(),
                        )
                        .on_hover_text(e);
                    });
                    if tsukumoe_ui::icon_button(
                        ui,
                        Icon::Close,
                        &tr(&ctx, "dialog-close"),
                        Variant::Ghost,
                    )
                    .clicked()
                    {
                        clear_error = true;
                    }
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
        if clear_error && let Some(doc) = self.doc.as_mut() {
            doc.dispatcher.clear_error();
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

/// Unified output emitted by any dock panel before [`Editor`] applies it.
enum PanelEvent {
    Command {
        command: tsukumoe_core::command::Command,
        label: Option<String>,
        select_bone: Option<String>,
    },
    Live {
        command: Option<tsukumoe_core::command::Command>,
        key: String,
        ended: bool,
    },
    ClearInspectorLive,
    Action(String),
    Tree(tree::Out),
    Parameter(parameters::Out),
    Timeline(timeline::Out),
    MeshOp(Result<crate::mesh_tool::Op, crate::mesh_tool::ToolError>),
    PathDeform(crate::deform_path::PathRelease),
    PathLocalEdit(crate::deform_path::DeformPaths),
    DeformerOpacity(String, f32),
    MoveAxis(String, [f32; 2]),
    FitWarp(String),
    ResetDeformers(Vec<Selection>),
    SetParts(Vec<Selection>, Option<String>),
    Select(Selection),
    HistoryMoved,
    ErrorKey(&'static str),
    ErrorText(String),
}

impl Editor {
    fn dispatch_panel_events(&mut self, ctx: &Context, events: Vec<PanelEvent>) {
        for event in events {
            match event {
                PanelEvent::Command {
                    command,
                    label,
                    select_bone,
                } => {
                    let rename_expr = match &command {
                        tsukumoe_core::command::Command::RenameExpression { new_name, .. } => {
                            Some(new_name.clone())
                        }
                        _ => None,
                    };
                    let rename_physics = match &command {
                        tsukumoe_core::command::Command::RenamePendulum { new_name, .. } => {
                            Some((physics::Kind::Pendulum, new_name.clone()))
                        }
                        tsukumoe_core::command::Command::RenamePhysicsChain {
                            new_name, ..
                        } => Some((physics::Kind::Chain, new_name.clone())),
                        _ => None,
                    };
                    if self.submit_panel_command(ctx, command, label) {
                        if let Some(new_name) = select_bone {
                            self.view.select_only(Selection::Bone(new_name));
                        }
                        if let Some(new_name) = rename_expr {
                            self.view.expression.name = Some(new_name);
                        }
                        if let Some(sel) = rename_physics {
                            self.view.physics.selected = Some(sel);
                        }
                    }
                }
                PanelEvent::Live {
                    command,
                    key,
                    ended,
                } => self.submit_live(ctx, command, key, ended),
                PanelEvent::ClearInspectorLive => {
                    if matches!(self.live_edit, Some((LiveOwner::Inspector(_), _))) {
                        self.live_edit = None;
                    }
                }
                PanelEvent::Action(action) => {
                    self.run_action(ctx, &action);
                }
                PanelEvent::Tree(out) => self.apply_tree_out(ctx, out),
                PanelEvent::Parameter(out) => self.apply_parameter_out(ctx, out),
                PanelEvent::Timeline(out) => self.apply_timeline_out(ctx, out),
                PanelEvent::MeshOp(op) => self.apply_mesh_op(ctx, op),
                PanelEvent::PathDeform(release) => {
                    self.apply_path_deform(ctx, release);
                }
                PanelEvent::PathLocalEdit(before) => {
                    self.record_path_local_edit(before);
                }
                PanelEvent::DeformerOpacity(name, opacity) => {
                    self.set_deformer_opacity(ctx, &name, opacity);
                }
                PanelEvent::MoveAxis(name, origin) => self.move_axis(ctx, &name, origin),
                PanelEvent::FitWarp(name) => {
                    if let Some(doc) = self.doc.as_ref() {
                        match crate::deformer_ops::fit_warp_to_children(
                            doc.dispatcher.model(),
                            &name,
                        ) {
                            Ok((cmd, label)) => {
                                self.submit_labeled(ctx, cmd, Some(label));
                            }
                            Err(e) => self.toasts.push(ctx, Tone::Error, tr(ctx, e.key())),
                        }
                    }
                }
                PanelEvent::ResetDeformers(items) => self.reset_deformers(ctx, &items),
                PanelEvent::SetParts(items, part) => {
                    let commands: Vec<tsukumoe_core::command::Command> = items
                        .iter()
                        .filter_map(|item| tree_ops::set_part_command(item, part.as_deref()))
                        .collect();
                    match commands.len() {
                        0 => {}
                        1 => {
                            let label = format!(
                                "tree_set_part: {}",
                                match &items[0] {
                                    Selection::Part(n)
                                    | Selection::Mesh(n)
                                    | Selection::Warp(n)
                                    | Selection::Rotation(n)
                                    | Selection::Glue(n)
                                    | Selection::Bone(n) => n.as_str(),
                                }
                            );
                            self.submit_labeled(
                                ctx,
                                commands.into_iter().next().unwrap(),
                                Some(label),
                            );
                        }
                        n => {
                            let to = part.as_deref().unwrap_or("-");
                            self.submit_labeled(
                                ctx,
                                tsukumoe_core::command::Command::Batch { commands },
                                Some(format!("tree_set_part: {n} items -> {to}")),
                            );
                        }
                    }
                }
                PanelEvent::Select(sel) => {
                    self.view.select_only(sel);
                    self.view.touch();
                }
                PanelEvent::HistoryMoved => self.sanitize_after_model_change(),
                PanelEvent::ErrorKey(key) => {
                    self.toasts.push(ctx, Tone::Error, tr(ctx, key));
                }
                PanelEvent::ErrorText(msg) => {
                    self.toasts.push(ctx, Tone::Error, msg);
                }
            }
        }
    }
}

pub(super) struct Panels<'a> {
    pub(super) editor: &'a mut Editor,
    pub(super) rs: Option<&'a RenderState>,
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
            "model_settings" => Icon::Layers,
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
            editor.sync_deform_paths();
        }
        let mut events = Vec::new();
        let Some(doc) = editor.doc.as_mut() else {
            match id {
                "viewport" => {
                    for action in splash::show(ui, editor.recent.paths()) {
                        events.push(PanelEvent::Action(action));
                    }
                }
                _ => {
                    hint(ui, tr(&ctx, "app-no-project"));
                }
            }
            editor.dispatch_panel_events(&ctx, events);
            return;
        };
        match id {
            "history" => {
                let before = doc.dispatcher.cursor();
                history::show(ui, &mut doc.dispatcher);
                if doc.dispatcher.cursor() != before {
                    events.push(PanelEvent::HistoryMoved);
                }
            }
            "timeline" => {
                for out in timeline::show(ui, doc.dispatcher.model(), &mut editor.view) {
                    events.push(PanelEvent::Timeline(out));
                }
            }
            "expressions" => {
                for expressions::Out::Command(command, label) in
                    expressions::show(ui, doc.dispatcher.model(), &mut editor.view)
                {
                    events.push(PanelEvent::Command {
                        command,
                        label: Some(label),
                        select_bone: None,
                    });
                }
            }
            "physics" => {
                for out in physics::show(ui, doc.dispatcher.model(), &mut editor.view) {
                    match out {
                        physics::Out::Command(command, label) => {
                            events.push(PanelEvent::Command {
                                command,
                                label: Some(label),
                                select_bone: None,
                            });
                        }
                        physics::Out::Error(msg) => events.push(PanelEvent::ErrorText(msg)),
                    }
                }
            }
            "bones" => {
                for out in bones::show(ui, doc.dispatcher.model(), &mut editor.view) {
                    match out {
                        bones::Out::Command(command, label) => {
                            let select_bone = match &command {
                                tsukumoe_core::command::Command::RenameBone {
                                    new_name, ..
                                } => Some(new_name.clone()),
                                _ => None,
                            };
                            events.push(PanelEvent::Command {
                                command,
                                label: Some(label),
                                select_bone,
                            });
                        }
                        bones::Out::Error(key) => events.push(PanelEvent::ErrorKey(key)),
                    }
                }
            }
            "model_settings" => {
                for model_settings::Out::Command(command, label) in
                    model_settings::show(ui, doc.dispatcher.model(), &mut editor.view)
                {
                    events.push(PanelEvent::Command {
                        command,
                        label: Some(label),
                        select_bone: None,
                    });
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
                for out in tree::show_in(
                    ui,
                    doc.dispatcher.model(),
                    &mut editor.view,
                    panel,
                    editor.path_tool.active_path,
                ) {
                    events.push(PanelEvent::Tree(out));
                }
            }
            "parameters" => {
                for out in parameters::show(ui, doc.dispatcher.model(), &mut editor.view) {
                    events.push(PanelEvent::Parameter(out));
                }
            }
            "keys" => {
                for out in keys::show(ui, doc.dispatcher.model(), &mut editor.view) {
                    events.push(PanelEvent::Parameter(out));
                }
            }
            "inspector" => {
                let mut requests = inspector::Requests {
                    texture_count: doc
                        .project()
                        .files
                        .keys()
                        .filter(|p| p.starts_with("textures/") && p.ends_with(".png"))
                        .count(),
                    locked_state: editor.view.selection().map(|s| editor.view.is_locked(s)),
                    ..inspector::Requests::default()
                };
                let at = crate::keyed::values(doc.dispatcher.model(), &editor.view);
                let selected = editor.view.selected();
                let command = inspector::show_selected(
                    ui,
                    doc.dispatcher.model(),
                    &selected,
                    editor.view.selection(),
                    Some(&editor.deformer_tool),
                    &mut requests,
                    &at,
                );
                if let Some((items, locked)) = requests.set_locked.take() {
                    for item in items {
                        editor.view.set_locked(item, locked);
                    }
                }
                if let Some((name, opacity)) = requests.opacity.take() {
                    events.push(PanelEvent::DeformerOpacity(name, opacity));
                }
                if let Some((name, origin)) = requests.move_axis.take() {
                    events.push(PanelEvent::MoveAxis(name, origin));
                }
                if let Some(name) = requests.fit_warp.take() {
                    events.push(PanelEvent::FitWarp(name));
                }
                if requests.reset {
                    events.push(PanelEvent::ResetDeformers(editor.view.selected()));
                }
                if let Some((targets, parent)) = requests.reparent.take() {
                    events.push(PanelEvent::Tree(tree::Out::Reparent(targets, parent)));
                }
                if let Some((items, part)) = requests.set_part.take() {
                    events.push(PanelEvent::SetParts(items, part));
                }
                if let Some(sel) = requests.select.take() {
                    events.push(PanelEvent::Select(sel));
                }
                match requests.live.take() {
                    Some(live) => events.push(PanelEvent::Live {
                        command,
                        key: live.key,
                        ended: live.ended,
                    }),
                    None => {
                        events.push(PanelEvent::ClearInspectorLive);
                        if let Some(command) = command {
                            events.push(PanelEvent::Command {
                                command,
                                label: None,
                                select_bone: None,
                            });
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
                            &mut editor.path_tool,
                            &editor.keymap,
                        );
                        let menu_outs = std::mem::take(&mut vp.menu_outs);
                        let path_releases = std::mem::take(&mut vp.path_releases);
                        let path_local_before = vp.path_local_before.take();
                        editor.viewport_hovered = response.hovered();
                        if let Some(before) = path_local_before {
                            events.push(PanelEvent::PathLocalEdit(before));
                        }
                        for release in path_releases {
                            events.push(PanelEvent::PathDeform(release));
                        }
                        for op in ops {
                            events.push(PanelEvent::MeshOp(op));
                        }
                        for action in actions {
                            events.push(PanelEvent::Action(action.to_owned()));
                        }
                        for out in menu_outs {
                            events.push(PanelEvent::Tree(out));
                        }
                    }
                }
                None => viewport::placeholder(ui, true),
            },
            _ => {
                hint(ui, tr(&ctx, "panel-empty"));
            }
        }
        editor.dispatch_panel_events(&ctx, events);
    }
}
