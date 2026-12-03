// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Opening and saving a project (a directory or a zip archive, through
//! `tsukumoe-format`) and the recent-projects list.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use std::collections::HashMap;

use tsukumoe_core::arena::Id;
use tsukumoe_core::elements::Part;
use tsukumoe_core::model::Model;
use tsukumoe_core::rig::ArtMesh;
use tsukumoe_format::{Manifest, Project, read_model, write_model};
use tsukumoe_psd::PsdMap;

use crate::dispatcher::Dispatcher;

pub const RECENT_MAX: usize = 10;

/// The names parts and meshes had when the PSD map was last made to agree
/// with the model, by internal id. A rename keeps the id, so comparing these
/// with the model finds renames however they came about (a command, an undo,
/// a redo, two names swapped).
#[derive(Default)]
struct Names {
    parts: HashMap<Id<Part>, String>,
    meshes: HashMap<Id<ArtMesh>, String>,
}

impl Names {
    fn of(model: &Model) -> Self {
        Self {
            parts: model
                .parts()
                .iter()
                .map(|(id, n, _)| (id, n.to_owned()))
                .collect(),
            meshes: model
                .meshes()
                .iter()
                .map(|(id, n, _)| (id, n.to_owned()))
                .collect(),
        }
    }

    /// Old name to new name, for the elements that kept their id and changed name.
    fn renames(&self, model: &Model) -> (HashMap<String, String>, HashMap<String, String>) {
        let parts = model
            .parts()
            .iter()
            .filter_map(|(id, n, _)| {
                let old = self.parts.get(&id)?;
                (old != n).then(|| (old.clone(), n.to_owned()))
            })
            .collect();
        let meshes = model
            .meshes()
            .iter()
            .filter_map(|(id, n, _)| {
                let old = self.meshes.get(&id)?;
                (old != n).then(|| (old.clone(), n.to_owned()))
            })
            .collect();
        (parts, meshes)
    }
}

/// `map` with its part and mesh names changed as `parts` and `meshes` say (all
/// at once, so two names can swap).
pub fn rename_in_map(
    map: &mut PsdMap,
    parts: &HashMap<String, String>,
    meshes: &HashMap<String, String>,
) {
    let part = |n: &mut String| {
        if let Some(new) = parts.get(n.as_str()) {
            *n = new.clone();
        }
    };
    part(&mut map.root_part);
    for g in &mut map.groups {
        part(&mut g.part);
    }
    for l in &mut map.layers {
        part(&mut l.part);
        if let Some(new) = meshes.get(l.mesh.as_str()) {
            l.mesh = new.clone();
        }
    }
}

/// Where the parameter links are kept in the project.
pub const LINKS_PATH: &str = "editor/param-links.json";

/// An open project: its files, the editing model behind the dispatcher, and
/// where it was read from.
pub struct Document {
    /// Distinct for every opened document; views key their caches on it.
    pub id: u64,
    pub path: PathBuf,
    project: Project,
    pub dispatcher: Dispatcher,
    names: Names,
    /// Editor-only project files (`param_links`, `view_aids`, `reference`) changed since last save.
    extra_dirty: bool,
}

impl Document {
    pub fn open(path: &Path) -> Result<Self, String> {
        let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        let project = if path.is_dir() {
            Project::read_dir(path).map_err(|e| err(&e))?
        } else {
            let bytes = fs::read(path).map_err(|e| err(&e))?;
            Project::read_zip(&bytes).map_err(|e| err(&e))?
        };
        let model = read_model(&project).map_err(|e| err(&e))?;
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Ok(Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            path: path.to_owned(),
            project,
            names: Names::of(&model),
            dispatcher: Dispatcher::new(model),
            extra_dirty: false,
        })
    }

    /// Opens an autosave snapshot as a recovered copy of `original_path`,
    /// marked dirty so saving writes back to `original_path`.
    pub fn open_from_autosave(original_path: &Path, autosave: &Path) -> Result<Self, String> {
        let mut doc = Self::open(autosave)?;
        doc.path = original_path.to_owned();
        doc.extra_dirty = true;
        Ok(doc)
    }

    /// The project's files, for the textures the viewport draws.
    pub fn project(&self) -> &Project {
        &self.project
    }

    /// The alpha channel of the `index`-th texture (the order the viewport
    /// loads them in): width, height and one byte per pixel.
    pub fn texture_alpha(&self, index: u32) -> Result<(u32, u32, Vec<u8>), String> {
        let (path, bytes) = self
            .project
            .files
            .iter()
            .filter(|(path, _)| path.starts_with("textures/") && path.ends_with(".png"))
            .nth(index as usize)
            .ok_or_else(|| format!("no texture {index}"))?;
        let texture = tsukumoe_gpu::Texture::from_png(bytes).map_err(|e| format!("{path}: {e}"))?;
        let alpha = texture
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| p[3])
            .collect();
        Ok((texture.width, texture.height, alpha))
    }

    /// The PSD map as it should be read now: the stored one with the names
    /// the parts and meshes have been given since it was made. A map that
    /// cannot be read is returned as it is (the import reports it).
    pub fn psd_map_bytes(&self) -> Option<Vec<u8>> {
        let stored = self.project.files.get(tsukumoe_psd::MAP_PATH)?;
        let (parts, meshes) = self.names.renames(self.dispatcher.model());
        if parts.is_empty() && meshes.is_empty() {
            return Some(stored.clone());
        }
        match PsdMap::parse(stored) {
            Ok(mut map) => {
                rename_in_map(&mut map, &parts, &meshes);
                Some(map.to_json())
            }
            Err(_) => Some(stored.clone()),
        }
    }

    /// Writes the renames into the stored map and takes the names as seen.
    /// Call it before the map is replaced or saved.
    pub fn sync_names(&mut self) {
        if let Some(bytes) = self.psd_map_bytes() {
            self.project
                .files
                .insert(tsukumoe_psd::MAP_PATH.to_owned(), bytes);
        }
        self.names = Names::of(self.dispatcher.model());
    }

    /// The parameter pairs the panel shows as one pad (view data kept with the
    /// project; the model does not know them).
    pub fn param_links(&self) -> Vec<(String, String)> {
        self.project
            .files
            .get(LINKS_PATH)
            .and_then(|b| serde_json::from_slice(b).ok())
            .unwrap_or_default()
    }

    /// Stores the pairs; none removes the file.
    pub fn set_param_links(&mut self, links: &[(String, String)]) {
        let changed = if links.is_empty() {
            self.project.files.remove(LINKS_PATH).is_some()
        } else if let Ok(bytes) = serde_json::to_vec_pretty(links) {
            self.project.files.get(LINKS_PATH) != Some(&bytes) && {
                self.project.files.insert(LINKS_PATH.to_owned(), bytes);
                true
            }
        } else {
            false
        };
        if changed {
            self.extra_dirty = true;
        }
    }

    /// The deform paths kept with the project (editor-only helper curves; the
    /// runtime model does not know them).
    pub fn deform_paths(&self) -> crate::deform_path::DeformPaths {
        self.project
            .files
            .get(crate::deform_path::DEFORM_PATHS_PATH)
            .map(|b| crate::deform_path::DeformPaths::from_json(b))
            .unwrap_or_default()
    }

    /// Stores the deform paths; empty removes the file.
    pub fn set_deform_paths(&mut self, paths: &crate::deform_path::DeformPaths) {
        let changed = if paths.is_empty() {
            self.project
                .files
                .remove(crate::deform_path::DEFORM_PATHS_PATH)
                .is_some()
        } else {
            let bytes = paths.to_json();
            self.project.files.get(crate::deform_path::DEFORM_PATHS_PATH) != Some(&bytes) && {
                self.project
                    .files
                    .insert(crate::deform_path::DEFORM_PATHS_PATH.to_owned(), bytes);
                true
            }
        };
        if changed {
            self.extra_dirty = true;
        }
    }

    /// The view aids kept with the project (grid, guides, ...); the defaults
    /// when there are none.
    pub fn view_aids(&self) -> crate::view_aids::ViewAids {
        self.project
            .files
            .get(crate::view_aids::VIEW_PATH)
            .map(|b| crate::view_aids::ViewAids::from_json(b))
            .unwrap_or_default()
    }

    /// Stores the view aids; the defaults remove the file.
    pub fn set_view_aids(&mut self, aids: &crate::view_aids::ViewAids) {
        let changed = if aids.is_default() {
            self.project
                .files
                .remove(crate::view_aids::VIEW_PATH)
                .is_some()
        } else {
            let bytes = aids.to_json();
            self.project.files.get(crate::view_aids::VIEW_PATH) != Some(&bytes) && {
                self.project
                    .files
                    .insert(crate::view_aids::VIEW_PATH.to_owned(), bytes);
                true
            }
        };
        if changed {
            self.extra_dirty = true;
        }
    }

    /// The reference image's bytes, if the project has one.
    pub fn reference_image(&self) -> Option<&[u8]> {
        self.project
            .files
            .get(crate::view_aids::REFERENCE_PATH)
            .map(Vec::as_slice)
    }

    /// Keeps `bytes` as the reference image; none removes it.
    pub fn set_reference_image(&mut self, bytes: Option<Vec<u8>>) {
        let changed = match bytes {
            Some(bytes) => {
                self.project.files.get(crate::view_aids::REFERENCE_PATH) != Some(&bytes) && {
                    self.project
                        .files
                        .insert(crate::view_aids::REFERENCE_PATH.to_owned(), bytes);
                    true
                }
            }
            None => self
                .project
                .files
                .remove(crate::view_aids::REFERENCE_PATH)
                .is_some(),
        };
        if changed {
            self.extra_dirty = true;
        }
    }

    /// Adds or replaces a file of the project (a texture, the PSD map). It is
    /// written on the next save.
    pub fn put_file(&mut self, path: &str, bytes: Vec<u8>) {
        self.project.files.insert(path.to_owned(), bytes);
        if path == tsukumoe_psd::MAP_PATH {
            // A new map is made for the model as it is now.
            self.names = Names::of(self.dispatcher.model());
        }
    }

    pub fn name(&self) -> String {
        self.path.file_name().map_or_else(
            || self.path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
    }

    pub fn dirty(&self) -> bool {
        self.dispatcher.dirty() || self.extra_dirty
    }

    pub fn save(&mut self) -> Result<(), String> {
        let path = self.path.clone();
        self.save_to(&path)
    }

    /// Saves to `path` (a folder when it is one or has no extension, otherwise
    /// a zip archive) and makes it the document's path.
    pub fn save_to(&mut self, path: &Path) -> Result<(), String> {
        let folder = path.is_dir() || path.extension().is_none();
        self.write_to(path, folder)
    }

    /// The problems that would stop an export, one line each; empty when the model is sound.
    pub fn export_problems(&self) -> Vec<String> {
        self.dispatcher
            .model()
            .validate()
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    /// Writes the runtime format (`.tmod`) to `path`. The project's own file,
    /// its path and its unsaved state are left alone.
    pub fn export_runtime(
        &mut self,
        path: &Path,
        atlas: Option<&tsukumoe_format::AtlasOptions>,
    ) -> Result<tsukumoe_format::AtlasReport, String> {
        let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        self.sync_names();
        write_model(self.dispatcher.model(), &mut self.project).map_err(|e| err(&e))?;
        let (bytes, report) =
            tsukumoe_format::runtime_bytes_with(&self.project, atlas).map_err(|e| err(&e))?;
        fs::write(path, bytes).map_err(|e| err(&e))?;
        Ok(report)
    }

    /// Saves as a folder project whatever the name looks like.
    pub fn save_to_folder(&mut self, path: &Path) -> Result<(), String> {
        self.write_to(path, true)
    }

    /// Where [`Self::autosave`] writes: the project's path with `.autosave` added.
    pub fn autosave_path(&self) -> PathBuf {
        autosave_path_of(&self.path)
    }

    /// Writes the project beside its file, as a folder or a zip like [`Self::save_to`].
    /// The project's own file, its path and its unsaved state are left alone.
    pub fn autosave(&mut self) -> Result<PathBuf, String> {
        let target = self.autosave_path();
        let err = |e: &dyn std::fmt::Display| format!("{}: {e}", target.display());
        self.sync_names();
        write_model(self.dispatcher.model(), &mut self.project).map_err(|e| err(&e))?;
        if self.path.is_dir() || self.path.extension().is_none() {
            self.project.write_dir(&target).map_err(|e| err(&e))?;
        } else {
            let bytes = self.project.write_zip().map_err(|e| err(&e))?;
            fs::write(&target, bytes).map_err(|e| err(&e))?;
        }
        Ok(target)
    }

    fn write_to(&mut self, path: &Path, folder: bool) -> Result<(), String> {
        let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        let old_autosave = self.autosave_path();
        self.sync_names();
        write_model(self.dispatcher.model(), &mut self.project).map_err(|e| err(&e))?;
        if folder {
            self.project.write_dir(path).map_err(|e| err(&e))?;
        } else {
            let bytes = self.project.write_zip().map_err(|e| err(&e))?;
            fs::write(path, bytes).map_err(|e| err(&e))?;
        }
        self.path = path.to_owned();
        self.dispatcher.mark_saved();
        self.extra_dirty = false;
        remove_autosave_at(&old_autosave);
        let new_autosave = self.autosave_path();
        if new_autosave != old_autosave {
            remove_autosave_at(&new_autosave);
        }
        Ok(())
    }
}

/// The autosave path beside `path`.
pub fn autosave_path_of(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".autosave");
    PathBuf::from(name)
}

/// Removes an autosave file or directory if it exists.
pub fn remove_autosave_at(autosave: &Path) {
    if autosave.is_dir() {
        let _ = fs::remove_dir_all(autosave);
    } else if autosave.exists() {
        let _ = fs::remove_file(autosave);
    }
}

fn latest_mtime(path: &Path) -> Option<std::time::SystemTime> {
    let meta = fs::metadata(path).ok()?;
    let mut latest = meta.modified().ok()?;
    if meta.is_dir()
        && let Ok(entries) = fs::read_dir(path)
    {
        for entry in entries.flatten() {
            if let Some(t) = latest_mtime(&entry.path())
                && t > latest
            {
                latest = t;
            }
        }
    }
    Some(latest)
}

/// Returns the autosave path beside `path` when it exists and is newer than `path`.
pub fn newer_autosave(path: &Path) -> Option<PathBuf> {
    let autosave = autosave_path_of(path);
    if !autosave.exists() {
        return None;
    }
    let auto_time = latest_mtime(&autosave)?;
    let orig_time = latest_mtime(path)?;
    (auto_time > orig_time).then_some(autosave)
}

/// Creates an empty folder project in `dir` and returns the files written
/// (relative paths). `dir` must be missing (its parent must exist) or an empty
/// folder; nothing outside `dir` is written and nothing existing is replaced.
/// On failure nothing is left behind.
pub fn create_project(dir: &Path) -> Result<Vec<String>, String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", dir.display());
    let existed = dir.exists();
    if existed {
        if !dir.is_dir() {
            return Err(err(&"not a folder"));
        }
        if fs::read_dir(dir).map_err(|e| err(&e))?.next().is_some() {
            return Err(err(&"the folder is not empty"));
        }
    }
    let mut project = Project::new(Manifest::new(None));
    write_model(&Model::new(), &mut project).map_err(|e| err(&e))?;
    let mut written: Vec<String> = vec![tsukumoe_format::MANIFEST_PATH.to_owned()];
    written.extend(project.files.keys().cloned());
    if !existed {
        fs::create_dir(dir).map_err(|e| err(&e))?;
    }
    if let Err(e) = project.write_dir(dir) {
        // `dir` was empty or ours: remove what was written.
        if existed {
            for name in &written {
                let _ = fs::remove_file(dir.join(name));
            }
        } else {
            let _ = fs::remove_dir_all(dir);
        }
        return Err(err(&e));
    }
    Ok(written)
}

/// Removes the files [`create_project`] wrote and the folder if it is empty
/// afterwards (used when a new project is abandoned). Anything else in the
/// folder is left alone.
pub fn discard_project(dir: &Path, written: &[String]) {
    for name in written {
        let _ = fs::remove_file(dir.join(name));
    }
    // Only an empty folder goes (remove_dir fails otherwise); empty
    // sub-folders such as `textures` are removed first.
    for sub in ["textures", "sources"] {
        let _ = fs::remove_dir(dir.join(sub));
    }
    let _ = fs::remove_dir(dir);
}

/// Most recently used first, no repeats, at most [`RECENT_MAX`].
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Recent(Vec<PathBuf>);

impl Recent {
    pub fn paths(&self) -> &[PathBuf] {
        &self.0
    }

    pub fn push(&mut self, path: &Path) {
        self.0.retain(|p| p != path);
        self.0.insert(0, path.to_owned());
        self.0.truncate(RECENT_MAX);
    }

    pub fn remove(&mut self, path: &Path) {
        self.0.retain(|p| p != path);
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!(
            self.0
                .iter()
                .map(|p| p.to_string_lossy())
                .collect::<Vec<_>>()
        )
    }

    /// A damaged value gives an empty list.
    pub fn from_json(value: &serde_json::Value) -> Self {
        let paths = value
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(PathBuf::from))
                    .collect()
            })
            .unwrap_or_default();
        let mut recent = Self(paths);
        recent.0.truncate(RECENT_MAX);
        recent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tsukumoe_core::command::Command;

    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../tsukumoe-format/tests/fixtures/minimal")
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tsukumoe-app-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn parameter_links_are_kept_with_the_project_and_removed_when_empty() {
        let mut doc = Document::open(&fixture()).unwrap();
        assert!(doc.view_aids().is_default());
        let aids = crate::view_aids::ViewAids {
            grid: true,
            guides_x: vec![2.5],
            ..Default::default()
        };
        doc.set_view_aids(&aids);
        assert_eq!(doc.view_aids(), aids);
        doc.set_view_aids(&Default::default());
        assert!(
            !doc.project()
                .files
                .contains_key(crate::view_aids::VIEW_PATH)
        );
        assert!(doc.reference_image().is_none());
        doc.set_reference_image(Some(vec![1, 2, 3]));
        assert_eq!(doc.reference_image(), Some(&[1u8, 2, 3][..]));
        doc.set_reference_image(None);
        assert!(doc.reference_image().is_none());
        assert!(doc.param_links().is_empty());
        let links = vec![("A".to_owned(), "B".to_owned())];
        doc.set_param_links(&links);
        assert_eq!(doc.param_links(), links);
        doc.set_param_links(&[]);
        assert!(!doc.project().files.contains_key(LINKS_PATH));
    }

    #[test]
    fn edit_save_reopen_in_both_layouts() {
        for (tag, file) in [("dir", "proj"), ("zip", "proj.tsukumoe")] {
            let out = scratch(tag);
            fs::create_dir_all(&out).unwrap();
            let target = out.join(file);
            let mut doc = Document::open(&fixture()).unwrap();
            assert!(!doc.dirty());
            doc.dispatcher
                .submit(Command::AddParameter {
                    name: "New".into(),
                    min: 0.0,
                    max: 1.0,
                    default: 0.5,
                    repeat: false,
                })
                .unwrap();
            assert!(doc.dirty());
            doc.save_to(&target).unwrap();
            assert!(!doc.dirty() && doc.path == target);
            let again = Document::open(&target).unwrap();
            assert!(
                again.dispatcher.model().parameters().find("New").is_some(),
                "{tag}"
            );
            fs::remove_dir_all(&out).unwrap();
        }
    }

    #[test]
    fn an_autosave_goes_beside_the_project_and_leaves_it_unsaved() {
        for (tag, file) in [("auto-dir", "proj"), ("auto-zip", "proj.tsukumoe")] {
            let out = scratch(tag);
            fs::create_dir_all(&out).unwrap();
            let target = out.join(file);
            let mut doc = Document::open(&fixture()).unwrap();
            doc.save_to(&target).unwrap();
            doc.dispatcher
                .submit(Command::AddParameter {
                    name: "Auto".into(),
                    min: 0.0,
                    max: 1.0,
                    default: 0.5,
                    repeat: false,
                })
                .unwrap();
            let written = doc.autosave().unwrap();
            assert_eq!(written, doc.autosave_path());
            assert!(doc.dirty() && doc.path == target, "{tag}");
            // The saved file did not get the edit; the autosave did.
            let saved = Document::open(&target).unwrap();
            assert!(saved.dispatcher.model().parameters().find("Auto").is_none());
            let auto = Document::open(&written).unwrap();
            assert!(auto.dispatcher.model().parameters().find("Auto").is_some());
            fs::remove_dir_all(&out).unwrap();
        }
    }

    #[test]
    fn a_missing_or_broken_project_is_an_error() {
        assert!(Document::open(Path::new("/no/such/project")).is_err());
        let dir = scratch("broken");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("x.zip"), b"not a zip").unwrap();
        assert!(Document::open(&dir.join("x.zip")).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn recent_is_most_recent_first_unique_and_capped() {
        let mut r = Recent::default();
        for i in 0..12 {
            r.push(Path::new(&format!("/p/{i}")));
        }
        r.push(Path::new("/p/5"));
        assert_eq!(r.paths().len(), RECENT_MAX);
        assert_eq!(r.paths()[0], Path::new("/p/5"));
        assert_eq!(
            r.paths()
                .iter()
                .filter(|p| **p == Path::new("/p/5"))
                .count(),
            1
        );
        assert_eq!(Recent::from_json(&r.to_json()), r);
        assert_eq!(Recent::from_json(&serde_json::json!(3)), Recent::default());
    }

    #[test]
    fn editor_aux_files_mark_dirty_and_save_removes_autosave() {
        let out = scratch("dirty-autosave");
        fs::create_dir_all(&out).unwrap();
        let proj = out.join("p");
        create_project(&proj).unwrap();
        let mut doc = Document::open(&proj).unwrap();
        assert!(!doc.dirty());
        doc.set_param_links(&[("A".into(), "B".into())]);
        assert!(doc.dirty());
        let auto = doc.autosave().unwrap();
        assert!(auto.exists());
        doc.save().unwrap();
        assert!(!doc.dirty());
        assert!(!auto.exists(), "explicit save removes stale autosave");
        fs::remove_dir_all(&out).unwrap();
    }

    #[test]
    fn open_from_autosave_keeps_original_path_and_marks_dirty() {
        let out = scratch("recover");
        fs::create_dir_all(&out).unwrap();
        let proj = out.join("p");
        create_project(&proj).unwrap();
        let mut doc = Document::open(&proj).unwrap();
        doc.dispatcher
            .submit(Command::AddPart {
                name: "Recovered".into(),
                parent: None,
            })
            .unwrap();
        let auto = doc.autosave().unwrap();
        let recovered = Document::open_from_autosave(&proj, &auto).unwrap();
        assert_eq!(recovered.path, proj);
        assert!(recovered.dirty());
        assert!(
            recovered
                .dispatcher
                .model()
                .parts()
                .find("Recovered")
                .is_some()
        );
        fs::remove_dir_all(&out).unwrap();
    }

    #[test]
    fn a_new_project_is_made_in_an_empty_or_new_folder_and_opens() {
        let out = scratch("new");
        fs::create_dir_all(&out).unwrap();
        // A new folder.
        let a = out.join("a");
        let written = create_project(&a).unwrap();
        assert!(written.contains(&"manifest.json".to_owned()));
        let doc = Document::open(&a).unwrap();
        assert!(doc.dispatcher.model().meshes().is_empty());
        // An existing empty folder.
        let b = out.join("b");
        fs::create_dir(&b).unwrap();
        create_project(&b).unwrap();
        Document::open(&b).unwrap();
        fs::remove_dir_all(&out).unwrap();
    }

    #[test]
    fn a_new_project_refuses_what_it_cannot_make_and_leaves_nothing() {
        let out = scratch("new-bad");
        fs::create_dir_all(&out).unwrap();
        // Not empty: untouched.
        let full = out.join("full");
        fs::create_dir(&full).unwrap();
        fs::write(full.join("keep.txt"), b"x").unwrap();
        assert!(create_project(&full).unwrap_err().contains("not empty"));
        assert_eq!(fs::read_dir(&full).unwrap().count(), 1);
        // A file, and a folder whose parent is missing: nothing is created.
        let file = out.join("f");
        fs::write(&file, b"x").unwrap();
        assert!(create_project(&file).is_err());
        let deep = out.join("no/such/dir");
        assert!(create_project(&deep).is_err());
        assert!(!out.join("no").exists());
        // Nothing but the chosen folders was written under `out`.
        let mut names: Vec<_> = fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["f", "full"]);
        fs::remove_dir_all(&out).unwrap();
    }

    #[test]
    fn discarding_a_new_project_removes_its_files_and_keeps_other_files() {
        let out = scratch("discard");
        fs::create_dir_all(&out).unwrap();
        let a = out.join("a");
        let written = create_project(&a).unwrap();
        discard_project(&a, &written);
        assert!(!a.exists());
        let b = out.join("b");
        fs::create_dir(&b).unwrap();
        let written = create_project(&b).unwrap();
        fs::write(b.join("mine.txt"), b"x").unwrap();
        discard_project(&b, &written);
        assert_eq!(fs::read_dir(&b).unwrap().count(), 1);
        fs::remove_dir_all(&out).unwrap();
    }

    #[test]
    fn save_to_folder_writes_a_folder_even_with_an_extension() {
        let out = scratch("folder-ext");
        fs::create_dir_all(&out).unwrap();
        let mut doc = Document::open(&fixture()).unwrap();
        let target = out.join("model.v1");
        doc.save_to_folder(&target).unwrap();
        assert!(target.is_dir() && target.join("manifest.json").is_file());
        fs::remove_dir_all(&out).unwrap();
    }
}
