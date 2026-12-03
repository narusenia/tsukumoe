// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Modal dialogs owned by [`Editor`]: file path inputs, unsaved-changes guard,
//! autosave recovery, deletion confirmation, settings, and PSD import.

use super::*;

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
    /// Frame/video export options and destination folder.
    ExportFrames(ExportFramesState),
    /// Unsaved changes guard before closing or replacing the open document.
    UnsavedChanges(UnsavedAction),
    /// A newer `.autosave` was found when opening a project.
    RecoverAutosave {
        path: PathBuf,
        autosave: PathBuf,
    },
}

/// Options shown in [`Dialog::ExportFrames`].
#[derive(Clone, Debug)]
pub struct ExportFramesState {
    pub path: String,
    pub long_side: u32,
    pub transparent: bool,
    pub bg_rgb: [f32; 3],
}

impl Default for ExportFramesState {
    fn default() -> Self {
        Self {
            path: String::new(),
            long_side: crate::frames_export::LONG_SIDE,
            transparent: true,
            bg_rgb: [0.0, 0.0, 0.0],
        }
    }
}

impl ExportFramesState {
    pub fn config(&self) -> crate::frames_export::ExportConfig {
        let background = (!self.transparent).then(|| {
            [
                (self.bg_rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                (self.bg_rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                (self.bg_rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                255,
            ]
        });
        crate::frames_export::ExportConfig {
            long_side: self.long_side.clamp(64, 8192),
            background,
        }
    }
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
    Command(tsukumoe_core::command::Command, Option<String>),
}

/// A deletion that asked first: what it is about, and what to do on yes.
pub struct Pending {
    pub(super) kind: Kind,
    /// The names it is about, already translated and joined.
    pub(super) what: String,
    /// How many elements go, when that is more than what is named.
    pub(super) count: Option<usize>,
    pub(super) then: Then,
    /// The "don't ask again" box.
    pub(super) skip: bool,
    /// Drawn at least once: the focus has been put on Cancel.
    pub(super) shown: bool,
}

impl Editor {
    pub(super) fn dialogs(&mut self, ctx: &Context) {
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
        let motion_summary = self.doc.as_ref().and_then(|doc| {
            let (name, motion) = self.view.timeline.current(doc.dispatcher.model())?;
            Some((
                name.to_owned(),
                motion.fps,
                crate::frames_export::frame_count(motion),
            ))
        });
        let has_native_picker = self.picker.is_native();
        let mut browse_frames = false;
        let focus_first = self.last_dialog_id != Some(id);
        self.last_dialog_id = Some(id);
        tsukumoe_ui::dialog(ctx, id, &title, &mut open, |ui| {
            let mut enter_commit = false;
            let mut is_info_only = false;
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
                    enter_commit =
                        (r.has_focus() || r.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Enter));
                }
                Dialog::NewProject(text) | Dialog::SaveAsFolder(text) => {
                    let name = t("dialog-folder-path");
                    let r = text_input(ui, text, &name, &name);
                    if focus_first {
                        r.request_focus();
                    }
                    enter_commit =
                        (r.has_focus() || r.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Enter));
                }
                Dialog::ExportFrames(state) => {
                    if let Some((name, fps, count)) = &motion_summary {
                        hint(
                            ui,
                            tr_args(
                                ctx,
                                "frames-summary",
                                &[
                                    ("name", Arg::from(name.as_str())),
                                    ("fps", Arg::from(format!("{fps:.0}").as_str())),
                                    ("count", Arg::from(*count)),
                                ],
                            ),
                        );
                    }
                    let path_label = t("dialog-folder-path");
                    tsukumoe_ui::form_row(ui, &path_label, |ui| {
                        ui.horizontal(|ui| {
                            let browse_w = if has_native_picker { 76.0 } else { 0.0 };
                            let r = ui
                                .allocate_ui(
                                    egui::vec2(
                                        (ui.available_width() - browse_w).max(80.0),
                                        tsukumoe_ui::Theme::get(ctx).metrics.control,
                                    ),
                                    |ui| text_input(ui, &mut state.path, &path_label, &path_label),
                                )
                                .inner;
                            if focus_first {
                                r.request_focus();
                            }
                            enter_commit = (r.has_focus() || r.lost_focus())
                                && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            if has_native_picker
                                && button(ui, &t("dialog-browse"), Variant::Secondary).clicked()
                            {
                                browse_frames = true;
                            }
                        });
                    });
                    let res_label = t("frames-resolution");
                    tsukumoe_ui::form_row(ui, &res_label, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            tsukumoe_ui::number_int(
                                ui,
                                &mut state.long_side,
                                64..=8192,
                                &res_label,
                                Some(crate::frames_export::LONG_SIDE),
                            );
                            for preset in [512u32, 1024, 2048] {
                                let v = if state.long_side == preset {
                                    Variant::Primary
                                } else {
                                    Variant::Ghost
                                };
                                if button(ui, &preset.to_string(), v).clicked() {
                                    state.long_side = preset;
                                }
                            }
                        });
                    });
                    let bg_label = t("frames-background");
                    tsukumoe_ui::form_row(ui, &bg_label, |ui| {
                        ui.horizontal(|ui| {
                            checkbox(ui, &mut state.transparent, &t("frames-transparent"));
                            if !state.transparent {
                                tsukumoe_ui::color_picker_rgb(ui, &mut state.bg_rgb, &bg_label);
                            }
                        });
                    });
                }
                Dialog::NewFromPsd(psd, folder) => {
                    let name = t("dialog-psd-file-path");
                    let r1 = text_input(ui, psd, &name, &name);
                    if focus_first {
                        r1.request_focus();
                    }
                    let name = t("dialog-folder-path");
                    let r2 = text_input(ui, folder, &name, &name);
                    if (r1.has_focus() || r1.lost_focus())
                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                    {
                        r2.request_focus();
                    } else if (r2.has_focus() || r2.lost_focus())
                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                    {
                        enter_commit = true;
                    }
                }
                Dialog::ExportProblems(problems) => {
                    is_info_only = true;
                    hint(ui, t("dialog-export-problems-body"));
                    ui.add_space(4.0);
                    egui::ScrollArea::vertical()
                        .max_height(260.0)
                        .show(ui, |ui| {
                            for p in problems.iter() {
                                ui.add(egui::Label::new(p).wrap());
                            }
                        });
                }
                Dialog::SaveLayout(text) => {
                    let name = t("layout-name");
                    let r = text_input(ui, text, &name, &name);
                    if focus_first {
                        r.request_focus();
                    }
                    enter_commit =
                        (r.has_focus() || r.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Enter));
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
                | Dialog::SaveLayout(text) => text.trim().is_empty(),
                Dialog::ExportFrames(state) => state.path.trim().is_empty(),
                Dialog::NewFromPsd(psd, folder) => {
                    psd.trim().is_empty() || folder.trim().is_empty()
                }
                _ => false,
            };
            // The confirming button sits at the right edge, the way out beside it.
            let mut cancel_focused = false;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if is_info_only {
                    if button(ui, &t("dialog-close"), Variant::Primary).clicked() {
                        cancel = true;
                    }
                } else {
                    ui.add_enabled_ui(!blank, |ui| {
                        done = button(ui, &t("dialog-ok"), Variant::Primary).clicked();
                    });
                    let cancel_btn = button(ui, &t("dialog-cancel"), Variant::Secondary);
                    cancel_focused = cancel_btn.has_focus();
                    if cancel_btn.clicked() {
                        cancel = true;
                    }
                }
            });
            if matches!(dialog, Dialog::ConfirmPreset(_))
                && !cancel_focused
                && ui.input(|i| i.key_pressed(egui::Key::Enter))
            {
                done = true;
            }
            done |= !blank && enter_commit;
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
                Dialog::ExportFrames(state) if !state.path.trim().is_empty() => {
                    self.start_export_frames_with_config(
                        ctx,
                        Path::new(state.path.trim()),
                        state.config(),
                    );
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
        if browse_frames {
            self.pending.push("file.export-frames-browse".to_owned());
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
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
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
        let mut go_back = false;
        let mut remove: Option<(String, bool)> = None;
        let mut matched: Option<(String, Option<String>)> = None;
        let none = t("psd-none");
        let title = t("psd-title");
        let focus_first = self.last_dialog_id != Some("dialog-psd-import");
        self.last_dialog_id = Some("dialog-psd-import");
        let path_blank = state.path.trim().is_empty();
        tsukumoe_ui::dialog_sized(ctx, "dialog-psd-import", &title, 640.0, open, |ui| {
            match state.stage {
                Stage::Path => {
                    let name = t("psd-path");
                    let response = text_input(ui, &mut state.path, &name, &name);
                    if focus_first {
                        response.request_focus();
                    }
                    if !path_blank
                        && (response.has_focus() || response.lost_focus())
                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                    {
                        load = true;
                    }
                }
                Stage::Loading => {
                    let msg = match state.progress() {
                        Some((done, total)) => format!("{} ({done} / {total})", t("psd-loading")),
                        None => t("psd-loading"),
                    };
                    hint(ui, msg);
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
                    if !state.notes().is_empty() {
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical()
                            .id_salt("psd-notes")
                            .max_height(100.0)
                            .show(ui, |ui| {
                                for note in state.notes() {
                                    hint(ui, format!("{}: {}", note.layer, note.message));
                                }
                            });
                    }
                }
            }
            if let Some(e) = &state.error {
                ui.add_space(4.0);
                let shown = match e.as_str() {
                    "the reader stopped" => t("psd-err-reader-stopped"),
                    "nothing to import" => t("psd-err-empty"),
                    _ => e.clone(),
                };
                let color = tsukumoe_ui::Theme::get(ctx).colors.error;
                ui.add(egui::Label::new(egui::RichText::new(shown).color(color)).wrap());
            }
            ui.add_space(8.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                match state.stage {
                    Stage::Path => {
                        ui.add_enabled_ui(!path_blank, |ui| {
                            load |= button(ui, &t("psd-read"), Variant::Primary).clicked();
                        });
                    }
                    Stage::Loading => {}
                    Stage::Review => {
                        ui.add_enabled_ui(state.can_confirm(), |ui| {
                            confirm = button(ui, &t("psd-import"), Variant::Primary).clicked();
                        });
                    }
                }
                cancel = button(ui, &t("dialog-cancel"), Variant::Secondary).clicked();
                if state.stage == Stage::Review
                    && state.created.is_none()
                    && button(ui, &t("psd-back"), Variant::Ghost).clicked()
                {
                    go_back = true;
                }
            });
        });
        if go_back {
            state.back_to_path();
            self.last_dialog_id = None;
        }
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
