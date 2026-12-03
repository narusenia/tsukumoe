// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The editor's menu as data. [`MENU`] lists the items by action name and label
//! key; [`resolve`] turns it, with the editor's state, into the [`Entry`] tree
//! that both the egui menu bar and the macOS native menu draw. Nothing here
//! touches a window, so it is tested on every OS.

use tsukumoe_ui::dock::TabStyle;

use crate::workspace::PANELS;

/// One item of the menu definition.
pub enum Def {
    Item {
        action: &'static str,
        label: &'static str,
    },
    Separator,
    Sub {
        label: &'static str,
        items: &'static [Def],
    },
    /// The recent projects, one item each (a disabled note when there are none).
    Recent,
    /// The saved layouts of the current workspace, likewise.
    SavedLayouts,
    /// Every standard panel, with a check where it is showing.
    Panels,
}

const fn item(action: &'static str, label: &'static str) -> Def {
    Def::Item { action, label }
}

/// The menu bar: each top-level entry is a menu.
pub const MENU: &[Def] = &[
    Def::Sub {
        label: "menu-file",
        items: &[
            item("file.new", "menu-new"),
            item("file.new-from-psd", "menu-new-from-psd"),
            Def::Separator,
            item("file.open", "menu-open"),
            item("file.open-folder", "menu-open-folder"),
            item("file.save", "menu-save"),
            item("file.save-as", "menu-save-as"),
            item("file.save-as-folder", "menu-save-as-folder"),
            item("file.import-psd", "menu-import-psd"),
            item("file.export", "menu-export"),
            item("file.export-frames", "menu-export-frames"),
            Def::Sub {
                label: "menu-recent",
                items: &[Def::Recent],
            },
        ],
    },
    Def::Sub {
        label: "menu-edit",
        items: &[
            item("edit.undo", "menu-undo"),
            item("edit.redo", "menu-redo"),
            item("edit.repeat", "action-edit-repeat"),
            Def::Separator,
            item("edit.select-none", "action-edit-select-none"),
        ],
    },
    Def::Sub {
        label: "menu-view",
        items: &[
            item("viewport.zoom-in", "action-viewport-zoom-in"),
            item("viewport.zoom-out", "action-viewport-zoom-out"),
            item("viewport.reset-camera", "action-viewport-reset-camera"),
            item(
                "viewport.flip-horizontal",
                "action-viewport-flip-horizontal",
            ),
            item("viewport.solo", "action-viewport-solo"),
            Def::Separator,
            item("view.toggle-grid", "action-view-toggle-grid"),
            item("view.toggle-rulers", "action-view-toggle-rulers"),
            item("view.toggle-snap", "action-view-toggle-snap"),
            item("view.toggle-stats", "action-view-toggle-stats"),
            item("view.clear-guides", "action-view-clear-guides"),
            Def::Separator,
            item("view.palette", "menu-palette"),
            Def::Sub {
                label: "menu-panels",
                items: &[Def::Panels],
            },
            Def::Sub {
                label: "menu-tab-style",
                items: &[
                    item("view.tab-style.compact", "tab-style-compact"),
                    item("view.tab-style.full", "tab-style-full"),
                ],
            },
            item("view.settings", "menu-settings"),
        ],
    },
    Def::Sub {
        label: "menu-layout",
        items: &[
            item("layout.preset.tsukumoe", "layout-preset-tsukumoe"),
            item("layout.preset.cubism", "layout-preset-cubism"),
            item("layout.save", "layout-save-named"),
            Def::Sub {
                label: "layout-load-named",
                items: &[Def::SavedLayouts],
            },
        ],
    },
];

/// What decides which items are enabled and what the dynamic lists hold.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub has_doc: bool,
    pub can_undo: bool,
    pub can_redo: bool,
    pub recent: Vec<String>,
    pub saved_layouts: Vec<String>,
    /// The panels showing in the current workspace.
    pub visible_panels: Vec<String>,
    pub tab_style: TabStyle,
    pub solo: bool,
    pub flip_x: bool,
    pub grid: bool,
    pub rulers: bool,
    pub snap: bool,
    pub stats: bool,
}

impl State {
    pub fn enabled(&self, action: &str) -> bool {
        match action {
            "file.save"
            | "file.save-as"
            | "file.save-as-folder"
            | "file.import-psd"
            | "file.export"
            | "file.export-frames"
            | "edit.repeat"
            | "edit.select-none"
            | "viewport.zoom-in"
            | "viewport.zoom-out"
            | "viewport.reset-camera"
            | "viewport.flip-horizontal"
            | "viewport.solo"
            | "view.toggle-grid"
            | "view.toggle-rulers"
            | "view.toggle-snap"
            | "view.toggle-stats"
            | "view.clear-guides" => self.has_doc,
            "edit.undo" => self.can_undo,
            "edit.redo" => self.can_redo,
            _ => true,
        }
    }
}

impl State {
    /// A check for the items that are choices: a panel showing, the tab style in use.
    pub fn checked(&self, action: &str) -> Option<bool> {
        if let Some(id) = action.strip_prefix("panel.show.") {
            return Some(self.visible_panels.iter().any(|p| p == id));
        }
        if let Some(key) = action.strip_prefix("view.tab-style.") {
            return Some(key == self.tab_style.key());
        }
        match action {
            "viewport.solo" => Some(self.solo),
            "viewport.flip-horizontal" => Some(self.flip_x),
            "view.toggle-grid" => Some(self.grid),
            "view.toggle-rulers" => Some(self.rulers),
            "view.toggle-snap" => Some(self.snap),
            "view.toggle-stats" => Some(self.stats),
            _ => None,
        }
    }
}

/// A menu item as it is shown now. Equal trees draw equal menus, so the native
/// menu is rebuilt only when this changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Item {
        action: String,
        label: String,
        enabled: bool,
        /// Display only ("⌘Z"); the keymap is what fires it.
        shortcut: Option<String>,
        /// `Some` for a choice: drawn with a check when true.
        checked: Option<bool>,
    },
    Separator,
    Sub {
        label: String,
        entries: Vec<Entry>,
    },
}

/// Builds the entry tree. `label` translates a key; `shortcut` gives an action's
/// key text.
pub fn resolve(
    defs: &[Def],
    state: &State,
    label: &dyn Fn(&str) -> String,
    shortcut: &dyn Fn(&str) -> Option<String>,
) -> Vec<Entry> {
    let mut out = Vec::new();
    let plain = |action: String, label: String, enabled: bool| Entry::Item {
        action,
        label,
        enabled,
        shortcut: None,
        checked: None,
    };
    for def in defs {
        match def {
            Def::Item { action, label: key } => out.push(Entry::Item {
                action: (*action).into(),
                label: label(key),
                enabled: state.enabled(action),
                shortcut: shortcut(action),
                checked: state.checked(action),
            }),
            Def::Separator => out.push(Entry::Separator),
            Def::Sub { label: key, items } => out.push(Entry::Sub {
                label: label(key),
                entries: resolve(items, state, label, shortcut),
            }),
            Def::Recent if state.recent.is_empty() => {
                out.push(plain(String::new(), label("menu-no-recent"), false));
            }
            Def::Recent => {
                for p in &state.recent {
                    let path = std::path::Path::new(p);
                    let display = match (
                        path.file_name().and_then(|n| n.to_str()),
                        path.parent()
                            .and_then(|d| d.file_name())
                            .and_then(|n| n.to_str()),
                    ) {
                        (Some(name), Some(parent)) => format!("{name} ({parent})"),
                        (Some(name), None) => name.to_owned(),
                        _ => p.clone(),
                    };
                    out.push(plain(format!("file.open-recent:{p}"), display, true));
                }
                out.push(Entry::Separator);
                out.push(plain(
                    "file.clear-recent".to_owned(),
                    label("menu-clear-recent"),
                    true,
                ));
            }
            Def::Panels => out.extend(PANELS.iter().map(|id| {
                let action = format!("panel.show.{id}");
                Entry::Item {
                    label: label(&format!("panel-{id}")),
                    enabled: true,
                    shortcut: shortcut(&action),
                    checked: state.checked(&action),
                    action,
                }
            })),
            Def::SavedLayouts if state.saved_layouts.is_empty() => {
                out.push(plain(String::new(), label("layout-none-saved"), false));
            }
            Def::SavedLayouts => out.extend(
                state
                    .saved_layouts
                    .iter()
                    .map(|n| plain(format!("layout.load:{n}"), n.clone(), true)),
            ),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions;
    use crate::editor::Editor;
    use tsukumoe_i18n::{I18n, Language};

    fn keys(defs: &[Def], out: &mut Vec<(&'static str, Option<&'static str>)>) {
        for d in defs {
            match d {
                Def::Item { action, label } => out.push((label, Some(action))),
                Def::Sub { label, items } => {
                    out.push((label, None));
                    keys(items, out);
                }
                _ => {}
            }
        }
    }

    #[test]
    fn every_item_is_handled_and_every_label_exists_in_both_languages() {
        let mut all = Vec::new();
        keys(MENU, &mut all);
        let ctx = egui::Context::default();
        let mut editor = Editor::new(None);
        for (label, action) in all {
            for lang in Language::ALL {
                let t = I18n::new(lang);
                assert_ne!(t.tr(label), label, "{lang:?} {label}");
            }
            if let Some(action) = action {
                assert!(editor.run_action(&ctx, action), "{action} is not handled");
            }
        }
    }

    #[test]
    fn keymap_actions_in_the_menu_are_known_to_the_keymap() {
        let mut all = Vec::new();
        keys(MENU, &mut all);
        for (_, action) in all {
            let action = action.unwrap_or("");
            if action.starts_with("edit.") || action == "file.open" || action == "file.save" {
                assert!(actions::ACTIONS.contains(&action), "{action}");
            }
        }
    }

    fn tree(state: &State, key: &dyn Fn(&str) -> Option<String>) -> Vec<Entry> {
        resolve(MENU, state, &|k| k.to_string(), key)
    }

    fn find<'a>(entries: &'a [Entry], action: &str) -> Option<&'a Entry> {
        entries.iter().find_map(|e| match e {
            Entry::Item { action: a, .. } if a == action => Some(e),
            Entry::Sub { entries, .. } => find(entries, action),
            _ => None,
        })
    }

    fn is_enabled(entries: &[Entry], action: &str) -> bool {
        matches!(
            find(entries, action),
            Some(Entry::Item { enabled: true, .. })
        )
    }

    #[test]
    fn items_follow_the_document_and_the_history() {
        let none = tree(&State::default(), &|_| None);
        for a in [
            "file.save",
            "file.save-as",
            "file.save-as-folder",
            "file.import-psd",
            "file.export",
            "file.export-frames",
            "edit.undo",
            "edit.redo",
        ] {
            assert!(!is_enabled(&none, a), "{a}");
        }
        for a in [
            "file.new",
            "file.new-from-psd",
            "file.open",
            "file.open-folder",
        ] {
            assert!(is_enabled(&none, a), "{a}");
        }
        let state = State {
            has_doc: true,
            can_undo: true,
            ..State::default()
        };
        let t = tree(&state, &|_| None);
        assert!(is_enabled(&t, "file.save") && is_enabled(&t, "edit.undo"));
        assert!(!is_enabled(&t, "edit.redo"));
    }

    #[test]
    fn recent_projects_and_saved_layouts_fill_their_submenus() {
        let empty = tree(&State::default(), &|_| None);
        assert!(find(&empty, "").is_some(), "the empty note is shown");
        let state = State {
            recent: vec!["/a".into(), "/b".into()],
            saved_layouts: vec!["mine".into()],
            ..State::default()
        };
        let t = tree(&state, &|_| None);
        assert!(is_enabled(&t, "file.open-recent:/b"));
        assert!(is_enabled(&t, "layout.load:mine"));
        assert!(find(&t, "").is_none());
        assert_ne!(t, empty);
    }

    #[test]
    fn a_changed_key_assignment_changes_the_shown_shortcut() {
        let shown = |keys: &str| {
            let t = tree(&State::default(), &|a| {
                (a == "edit.undo").then(|| keys.to_string())
            });
            find(&t, "edit.undo").cloned()
        };
        assert_ne!(shown("Ctrl+Z"), shown("Ctrl+Y"));
    }

    #[test]
    fn the_panel_menu_lists_every_standard_panel_with_a_check_where_it_shows() {
        use crate::workspace::PANELS;
        let state = State {
            visible_panels: vec!["viewport".into(), "deformers".into()],
            ..State::default()
        };
        let t = tree(&state, &|_| None);
        for id in PANELS {
            let action = format!("panel.show.{id}");
            let Some(Entry::Item {
                checked, enabled, ..
            }) = find(&t, &action)
            else {
                panic!("{action} is not in the menu");
            };
            assert!(enabled);
            assert_eq!(
                *checked,
                Some(id == "viewport" || id == "deformers"),
                "{id}"
            );
            // The action is one the editor and the keymap's list know.
            assert!(actions::ACTIONS.contains(&action.as_str()), "{action}");
            for lang in Language::ALL {
                let tr = I18n::new(lang);
                assert_ne!(tr.tr(&format!("panel-{id}")), format!("panel-{id}"));
            }
        }
        // Other items carry no check, and the tab style has exactly one.
        assert!(matches!(
            find(&t, "file.new"),
            Some(Entry::Item { checked: None, .. })
        ));
        let on: Vec<_> = ["compact", "full"]
            .iter()
            .filter(|k| {
                matches!(
                    find(&t, &format!("view.tab-style.{k}")),
                    Some(Entry::Item {
                        checked: Some(true),
                        ..
                    })
                )
            })
            .collect();
        assert_eq!(on.len(), 1);
    }

    #[test]
    fn a_different_set_of_visible_panels_changes_the_menu() {
        let a = tree(&State::default(), &|_| None);
        let b = tree(
            &State {
                visible_panels: vec!["tree".into()],
                ..State::default()
            },
            &|_| None,
        );
        assert_ne!(a, b);
    }
}
