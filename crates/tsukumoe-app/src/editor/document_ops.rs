// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Document lifecycle: opening, saving, autosave recovery, runtime/frame
//! exporting, PSD importing, motion importing, reference image loading, and
//! native file picker dispatch.

use super::*;

/// A background PNG/video frame export task.
pub(super) struct ExportJob {
    pub(super) total: usize,
    pub(super) done: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub(super) encoding: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) rx: std::sync::mpsc::Receiver<Result<(usize, bool), String>>,
}

impl Editor {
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
        let deform_paths = doc.deform_paths();
        self.doc = Some(doc);
        self.store_tree_views();
        self.view = ViewState::default();
        self.view.param_links = links;
        self.view.aids = aids.clone();
        self.aids_saved = aids;
        self.view.deform_paths = deform_paths.clone();
        self.paths_saved = deform_paths;
        self.path_deltas.clear();
        self.last_history_cursor = 0;
        self.path_local_undo.clear();
        self.path_local_redo.clear();
        self.load_tree_views();
        self.mesh_tool = MeshTool::default();
        self.deformer_tool = DeformerTool::default();
        self.bone_tool = BoneTool::default();
        self.path_tool = crate::deform_path::PathTool::default();
        self.recent.push(path);
        self.persist_state()
    }

    /// Writes the parameter links of the view into the project's files.
    pub(super) fn save_links(&mut self) {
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

    /// Starts exporting the timeline's motion into `dir` on a background thread
    /// so the UI stays responsive and can show progress / cancel.
    pub(super) fn start_export_frames(&mut self, ctx: &Context, dir: &Path) {
        self.start_export_frames_with_config(
            ctx,
            dir,
            crate::frames_export::ExportConfig::default(),
        );
    }

    /// Starts exporting the timeline's motion into `dir` with `config` on a background thread.
    pub(super) fn start_export_frames_with_config(
        &mut self,
        ctx: &Context,
        dir: &Path,
        config: crate::frames_export::ExportConfig,
    ) {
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
        let encoding = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let done_bg = done.clone();
        let encoding_bg = encoding.clone();
        let cancel_bg = cancel.clone();
        let ctx_bg = ctx.clone();
        std::thread::spawn(move || {
            let res = (|| -> Result<(usize, bool), String> {
                std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                let count = prepared.render_with_config(
                    config,
                    Some(&cancel_bg),
                    Some(&done_bg),
                    |k, png| {
                        let path = dir.join(crate::frames_export::frame_name(&name, k));
                        std::fs::write(&path, png)
                            .map_err(|e| format!("{}: {e}", path.display()))
                    },
                )?;
                let video = crate::frames_export::ffmpeg_available();
                if video && !cancel_bg.load(std::sync::atomic::Ordering::Relaxed) {
                    encoding_bg.store(true, std::sync::atomic::Ordering::Relaxed);
                    ctx_bg.request_repaint();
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
            encoding,
            cancel,
            rx,
        });
    }

    /// Polls any active background frame export and shows a progress/cancel dialog.
    pub(super) fn poll_export_job(&mut self, ctx: &Context) {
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
                    Err(e) => {
                        let msg = if e == "the model has nothing to draw" {
                            tr(ctx, "frames-err-empty")
                        } else {
                            e
                        };
                        self.toasts.push(ctx, Tone::Error, msg);
                    }
                }
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.export_job = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                let done = job.done.load(std::sync::atomic::Ordering::Relaxed);
                let encoding = job.encoding.load(std::sync::atomic::Ordering::Relaxed);
                let cancelled = job.cancel.load(std::sync::atomic::Ordering::Relaxed);
                let total = job.total.max(1);
                let mut open = true;
                let title = tr(ctx, "dialog-export-frames-title");
                let cancel_flag = job.cancel.clone();
                tsukumoe_ui::dialog(ctx, "dialog-export-progress", &title, &mut open, |ui| {
                    let frac = (done as f32 / total as f32).clamp(0.0, 1.0);
                    tsukumoe_ui::progress(ui, frac);
                    if cancelled {
                        hint(ui, tr(ctx, "frames-cancelling"));
                    } else if encoding {
                        hint(ui, tr(ctx, "frames-encoding"));
                    } else {
                        hint(ui, format!("{done} / {total}"));
                    }
                    ui.add_space(6.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_enabled_ui(!cancelled, |ui| {
                            if button(ui, &tr(ctx, "dialog-cancel"), Variant::Secondary).clicked() {
                                cancel_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                            }
                        });
                    });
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

    /// Writes the deform paths into the project when they changed.
    pub fn sync_deform_paths(&mut self) {
        if self.view.deform_paths != self.paths_saved {
            if let Some(doc) = self.doc.as_mut() {
                doc.set_deform_paths(&self.view.deform_paths);
            }
            self.paths_saved = self.view.deform_paths.clone();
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
            "file.export-frames-browse" => {
                if let Some(path) =
                    self.pick(ctx, PickKind::SaveFolder, "pick-frames-title", parent)
                    && let Some(Dialog::ExportFrames(state)) = self.dialog.as_mut()
                {
                    state.path = path.display().to_string();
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
    pub(super) fn open_interactive(&mut self, ctx: &Context, path: &Path) {
        if let Some(autosave) = crate::project::newer_autosave(path) {
            self.dialog = Some(Dialog::RecoverAutosave {
                path: path.to_owned(),
                autosave,
            });
            return;
        }
        self.open_and_report(ctx, path);
    }

    pub(super) fn open_and_report(&mut self, ctx: &Context, path: &Path) {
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
    pub(super) fn report_export(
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
    pub(super) fn psd_dialog_closed(&mut self, state: &PsdImport) {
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
}

/// The reference image's PNG as an egui texture.
pub(super) fn reference_texture(
    ctx: &Context,
    bytes: &[u8],
) -> Result<egui::TextureHandle, String> {
    let t = tsukumoe_gpu::Texture::from_png(bytes).map_err(|e| e.to_string())?;
    let image =
        egui::ColorImage::from_rgba_unmultiplied([t.width as usize, t.height as usize], &t.rgba);
    Ok(ctx.load_texture("reference", image, egui::TextureOptions::LINEAR))
}
