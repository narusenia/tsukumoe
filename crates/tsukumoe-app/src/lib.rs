// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The Tsukumoe editor. Panels and state live here (and are tested without a
//! window); `main.rs` only starts the window.

pub mod actions;
pub mod app;
pub mod atlas;
pub mod bone_tool;
pub mod commands;
pub mod confirm;
pub mod deform_path;
pub mod deformer_ops;
pub mod deformer_tool;
pub mod dispatcher;
pub mod drag;
pub mod draw_style;
pub mod editor;
pub mod frames_export;
pub mod glue;
pub mod keyed;
pub mod menu;
pub mod mesh_tool;
pub mod mirror;
pub mod motion_import;
#[cfg(target_os = "macos")]
mod native;
pub mod options;
pub mod panels;
pub mod param_ops;
pub mod physics_preset;
pub mod picker;
pub mod pie;
pub mod project;
pub mod proportional;
pub mod psd_import;
pub mod scene;
pub mod settings;
pub mod tree_model;
pub mod tree_ops;
pub mod view;
pub mod view_aids;
pub mod workspace;

#[cfg(test)]
mod i18n_tests {
    use std::path::{Path, PathBuf};
    use tsukumoe_i18n::{I18n, Language};

    fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_rs(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    fn extract_tr_keys(source: &str) -> Vec<String> {
        let mut keys = Vec::new();
        // Match `tr(expr, "key")` and `tr_args(expr, "key", ...)` calls.
        let bytes = source.as_bytes();
        for (i, _) in source.char_indices() {
            let is_tr = source[i..].starts_with("tr(")
                && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_');
            let is_tr_args = source[i..].starts_with("tr_args(")
                && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_');
            if is_tr || is_tr_args {
                let start = i + if is_tr_args { 8 } else { 3 };
                // Find the comma separating the context argument from the key argument.
                if let Some(comma) = source[start..].find(',') {
                    let after_comma = source[start + comma + 1..].trim_start();
                    if let Some(rest) = after_comma.strip_prefix('"')
                        && let Some(end) = rest.find('"')
                    {
                        let key = &rest[..end];
                        if !key.is_empty()
                            && key
                                .chars()
                                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                        {
                            keys.push(key.to_owned());
                        }
                    }
                }
            }
        }
        keys
    }

    #[test]
    fn every_tr_literal_key_exists_in_all_languages() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        collect_rs(&manifest.join("src"), &mut files);
        collect_rs(&manifest.join("../tsukumoe-host/src"), &mut files);
        let bundles: Vec<(Language, I18n)> = Language::ALL
            .into_iter()
            .map(|l| (l, I18n::new(l)))
            .collect();
        let mut missing = Vec::new();
        for file in files {
            let src = std::fs::read_to_string(&file).unwrap();
            // Skip `#[cfg(test)]` sections to avoid synthetic test keys.
            let body = src.split("#[cfg(test)]").next().unwrap_or(&src);
            for key in extract_tr_keys(body) {
                for (lang, bundle) in &bundles {
                    if bundle.tr(&key) == key {
                        missing.push(format!("{}: {lang:?} missing {key:?}", file.display()));
                    }
                }
            }
        }
        assert!(
            missing.is_empty(),
            "missing i18n keys:\n{}",
            missing.join("\n")
        );
    }
}
