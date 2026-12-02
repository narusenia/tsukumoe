// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Opening a project (directory or archive) as a [`Model`] and saving it back
//! without leaving a half-written project behind.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use tsukumoe_core::command::Command;
use tsukumoe_core::model::Model;
use tsukumoe_format::{MANIFEST_PATH, Project, read_model, to_json, write_model};

/// Whether `path` refers to a ZIP/`.tsukumoe` archive rather than a directory
/// project. Existing non-directory files count as archives; non-existent paths
/// are treated as archives only when they end in `.zip` or `.tsukumoe`.
pub fn is_archive_path(path: &Path) -> bool {
    if path.exists() {
        !path.is_dir()
    } else {
        path.extension()
            .is_some_and(|e| e == "zip" || e == "tsukumoe")
    }
}

/// Reads the project at `path` and its model.
pub fn open(path: &str) -> Result<(Project, Model), String> {
    let p = Path::new(path);
    let project = if p.is_dir() {
        Project::read_dir(p).map_err(|e| e.to_string())?
    } else {
        let bytes = fs::read(p).map_err(|e| format!("{path}: {e}"))?;
        Project::read_zip(&bytes).map_err(|e| e.to_string())?
    };
    let model = read_model(&project).map_err(|e| e.to_string())?;
    Ok((project, model))
}

/// Writes `model` into `project` and `project` to `path`. Every file is
/// written to a unique temporary name, flushed, and then renamed, so a failure
/// while writing leaves the project as it was. Undo history is not saved: the
/// format has no place for the command list.
pub fn save(path: &str, project: &mut Project, model: &Model) -> Result<(), String> {
    write_model(model, project).map_err(|e| e.to_string())?;
    let p = Path::new(path);
    if is_archive_path(p) {
        let bytes = project.write_zip().map_err(|e| e.to_string())?;
        return replace_all(&[(p.to_path_buf(), bytes)]);
    }
    fs::create_dir_all(p).map_err(|e| format!("{path}: {e}"))?;
    let mut files = vec![(
        p.join(MANIFEST_PATH),
        to_json(&project.manifest).map_err(|e| e.to_string())?,
    )];
    files.extend(
        project
            .files
            .iter()
            .map(|(name, bytes)| (p.join(name), bytes.clone())),
    );
    // Skip files already on disk with matching contents (avoiding full reads
    // when sizes already differ, and skipping unchanged textures).
    files.retain(|(file, bytes)| {
        let Ok(meta) = fs::metadata(file) else {
            return true;
        };
        if !meta.is_file() || meta.len() != bytes.len() as u64 {
            return true;
        }
        if file
            .strip_prefix(p)
            .ok()
            .and_then(|rel| rel.to_str())
            .is_some_and(|rel| rel.starts_with("textures/"))
        {
            return false;
        }
        fs::read(file).map_or(true, |old| old != *bytes)
    });
    replace_all(&files)?;
    // Motions and expressions are renumbered on save; drop the stale ones.
    for dir in ["motions", "expressions"] {
        let Ok(entries) = fs::read_dir(p.join(dir)) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = format!("{dir}/{}", entry.file_name().to_string_lossy());
            if entry.path().extension().is_some_and(|e| e == "json")
                && !project.files.contains_key(&name)
            {
                fs::remove_file(entry.path()).map_err(|e| format!("{name}: {e}"))?;
            }
        }
    }
    Ok(())
}

fn replace_all(files: &[(std::path::PathBuf, Vec<u8>)]) -> Result<(), String> {
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    let temp = |file: &Path, i: usize| {
        let mut name = file.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".tmp.{pid}.{seq}.{i}"));
        file.with_file_name(name)
    };
    let fail = |file: &Path, e: std::io::Error| format!("{}: {e}", file.display());
    let mut temps = Vec::with_capacity(files.len());
    for (i, (file, bytes)) in files.iter().enumerate() {
        let t = temp(file, i);
        let result = file
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| {
                let mut f = fs::File::create(&t)?;
                f.write_all(bytes)?;
                f.sync_all()
            });
        temps.push(t);
        if let Err(e) = result {
            for tmp in &temps {
                let _ = fs::remove_file(tmp);
            }
            return Err(fail(file, e));
        }
    }
    for (i, (file, _)) in files.iter().enumerate() {
        if let Err(e) = fs::rename(&temps[i], file) {
            for tmp in &temps[i..] {
                let _ = fs::remove_file(tmp);
            }
            return Err(fail(file, e));
        }
    }
    Ok(())
}

/// Parses a command or an array of commands (one undo step: an array
/// becomes a `Batch`).
pub fn parse_commands(json: &[u8]) -> Result<Command, String> {
    match serde_json::from_slice::<serde_json::Value>(json).map_err(|e| e.to_string())? {
        serde_json::Value::Array(items) => {
            let commands = items
                .into_iter()
                .map(serde_json::from_value)
                .collect::<Result<Vec<Command>, _>>()
                .map_err(|e| e.to_string())?;
            Ok(Command::Batch { commands })
        }
        value => serde_json::from_value(value).map_err(|e| e.to_string()),
    }
}
