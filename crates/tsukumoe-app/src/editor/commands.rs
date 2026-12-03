// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Action dispatch, mesh/deformer/glue/parameter/tree/timeline operations, and
//! confirmation routing.

use super::*;

impl Editor {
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
                self.submit_panel_command(ctx, command, Some(label));
            }
            timeline::Out::Error(key) => self.toasts.push(ctx, Tone::Error, tr(ctx, key)),
            timeline::Out::Import if self.picker.is_native() => {
                self.pending.push("timeline.import-motion".to_owned());
            }
            timeline::Out::Import => self.dialog = Some(Dialog::ImportMotion(String::new())),
        }
    }

    /// Submits a command emitted by a dock panel, gating destructive item
    /// deletions behind [`Editor::ask`] so every panel follows the same
    /// confirmation rules.
    pub(super) fn submit_panel_command(
        &mut self,
        ctx: &Context,
        command: tsukumoe_core::command::Command,
        label: Option<String>,
    ) -> bool {
        let destructive = match &command {
            tsukumoe_core::command::Command::RemoveMotion { name }
            | tsukumoe_core::command::Command::RemoveExpression { name }
            | tsukumoe_core::command::Command::RemovePendulum { name }
            | tsukumoe_core::command::Command::RemovePhysicsChain { name }
            | tsukumoe_core::command::Command::RemoveBone { name }
            | tsukumoe_core::command::Command::RemoveHitArea { name } => Some(name.clone()),
            _ => None,
        };
        if let Some(name) = destructive {
            self.ask(ctx, Kind::Tree, name, None, Then::Command(command, label));
            return false;
        }
        self.submit_labeled(ctx, command, label)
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
                if renamed {
                    match kind {
                        tree_model::Kind::Mesh => self.view.deform_paths.rename_mesh(&from, &to),
                        tree_model::Kind::Warp => self.view.deform_paths.rename_warp(&from, &to),
                        _ => {}
                    }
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
            tree::Out::SelectDeformPath(id) => {
                if let Some(path) = self.view.deform_paths.get(id).cloned() {
                    let sel = match path.target {
                        crate::deform_path::PathTarget::Mesh { name } => Selection::Mesh(name),
                        crate::deform_path::PathTarget::Warp { name } => Selection::Warp(name),
                    };
                    self.view.select_only(sel);
                    self.path_tool.active_path = Some(id);
                    self.path_tool.selected_points.clear();
                    self.path_tool.mode = if path.points.len() >= 2 {
                        crate::deform_path::PathMode::Edit
                    } else {
                        crate::deform_path::PathMode::Add
                    };
                    self.view.tool = Tool::Path;
                    self.view.touch();
                }
            }
            tree::Out::DeleteDeformPath(id) => {
                let before = self.view.deform_paths.clone();
                if self.view.deform_paths.remove(id) {
                    self.record_path_local_edit(before);
                    self.path_tool.sanitize(&self.view.deform_paths);
                    self.view.touch();
                }
            }
            tree::Out::NewDeformPath(target) => {
                let sel = match &target {
                    crate::deform_path::PathTarget::Mesh { name } => Selection::Mesh(name.clone()),
                    crate::deform_path::PathTarget::Warp { name } => Selection::Warp(name.clone()),
                };
                let before = self.view.deform_paths.clone();
                let id = self
                    .view
                    .deform_paths
                    .add_path(target, self.path_tool.default_width);
                self.record_path_local_edit(before);
                self.view.select_only(sel);
                self.path_tool.active_path = Some(id);
                self.path_tool.selected_points.clear();
                self.path_tool.mode = crate::deform_path::PathMode::Add;
                self.view.tool = Tool::Path;
                self.view.touch();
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
    pub(super) fn ask(
        &mut self,
        ctx: &Context,
        kind: Kind,
        what: String,
        count: Option<usize>,
        then: Then,
    ) {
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

    pub(super) fn run_then(&mut self, ctx: &Context, then: Then) {
        match then {
            Then::Tree(items) => self.delete_items(ctx, &items),
            Then::Param(op) => self.apply_parameter_out(ctx, parameters::Out::Op(op)),
            Then::Mesh(op) => {
                self.mesh_tool.clear_selection();
                self.apply_mesh_op(ctx, Ok(op));
            }
            Then::Command(command, label) => {
                self.submit_labeled(ctx, command, label);
            }
        }
    }

    pub(super) fn save_confirm(&mut self, ctx: &Context) {
        if let Some(dir) = &self.settings_dir
            && let Err(e) = settings::write(dir, CONFIRM_FILE, &self.confirm.to_json())
        {
            self.toasts.push(ctx, Tone::Error, e);
        }
    }

    /// Deletes `items` (a part with what is under it) as one undo step.
    pub(super) fn delete_items(&mut self, ctx: &Context, items: &[Selection]) {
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
    pub(super) fn nudge_grid(&mut self, ctx: &Context, step: i32) -> bool {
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

    pub(super) fn run_action_unguarded(&mut self, ctx: &Context, action: &str) -> bool {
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
                if let Some(doc) = self.doc.as_ref() {
                    if self.view.timeline.current(doc.dispatcher.model()).is_none() {
                        self.toasts
                            .push(ctx, Tone::Error, tr(ctx, "frames-no-motion"));
                    } else {
                        self.dialog = Some(Dialog::ExportFrames(
                            dialogs::ExportFramesState::default(),
                        ));
                    }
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
            "file.clear-recent" => {
                self.recent.clear();
                let _ = self.persist_state();
            }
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
                    let at = ctx
                        .pointer_latest_pos()
                        .unwrap_or_else(|| ctx.content_rect().center());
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
                let item = self.view.selection().cloned().filter(|s| {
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
                    let layout = self.layouts.current_mut(self.workspace);
                    let before = layout.clone();
                    if layout.left.open.as_deref() == Some(id) {
                        layout.toggle_strip_panel(tsukumoe_ui::dock::Side::Left, id);
                    } else if layout.right.open.as_deref() == Some(id) {
                        layout.toggle_strip_panel(tsukumoe_ui::dock::Side::Right, id);
                    } else {
                        layout.show_panel(id);
                    }
                    if *layout != before {
                        self.layouts_dirty = true;
                    }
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
}

/// The first few names, then how many more.
pub(super) fn names_of(ctx: &Context, items: &[Selection]) -> String {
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

/// The name an element of the selection has.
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
