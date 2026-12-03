// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Key bindings: actions named by the app, bound to shortcuts, optionally only
//! inside a context (a panel or a tool). The user can change the bindings and
//! save them as JSON.
//!
//! ```text
//! {"bindings": [{"action": "edit.undo", "keys": "Mod+Z"},
//!               {"action": "tool.pan", "context": "viewport", "keys": "Space"}]}
//! ```
//!
//! `Mod` is Command on macOS and Ctrl elsewhere. A binding with a context wins
//! over one without when both match.

use egui::{Context, Key, KeyboardShortcut, Modifiers};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BindingFile {
    action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context: Option<String>,
    keys: String,
}

/// The keymap file.
#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeymapFile {
    bindings: Vec<BindingFile>,
}

#[derive(Clone, Debug, PartialEq)]
struct Binding {
    action: String,
    context: Option<String>,
    shortcut: KeyboardShortcut,
}

#[derive(Clone, Debug, Default)]
pub struct Keymap {
    bindings: Vec<Binding>,
}

/// Reads `Mod+Shift+Z`: modifiers (`Mod`, `Ctrl`, `Cmd`, `Alt`, `Shift`) and
/// a key name, joined by `+`.
pub fn parse_shortcut(text: &str) -> Result<KeyboardShortcut, String> {
    let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
    let key_name = parts.pop().filter(|k| !k.is_empty()).ok_or("no key")?;
    let mut modifiers = Modifiers::NONE;
    for part in parts {
        modifiers |= match part.to_ascii_lowercase().as_str() {
            "mod" => Modifiers::COMMAND,
            "ctrl" | "control" => Modifiers::CTRL,
            "cmd" | "command" => Modifiers::MAC_CMD,
            "alt" | "option" => Modifiers::ALT,
            "shift" => Modifiers::SHIFT,
            other => return Err(format!("unknown modifier {other:?}")),
        };
    }
    let key = Key::from_name(key_name).ok_or_else(|| format!("unknown key {key_name:?}"))?;
    Ok(KeyboardShortcut::new(modifiers, key))
}

fn modifier_count(m: Modifiers) -> usize {
    [m.alt, m.ctrl, m.shift, m.mac_cmd, m.command]
        .into_iter()
        .filter(|on| *on)
        .count()
}

impl Keymap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds `action` (in `context`, or everywhere) to `keys`, replacing any
    /// earlier binding of the same action in the same context.
    pub fn bind(&mut self, action: &str, context: Option<&str>, keys: &str) -> Result<(), String> {
        let shortcut = parse_shortcut(keys).map_err(|e| format!("{action}: {e}"))?;
        self.bindings
            .retain(|b| !(b.action == action && b.context.as_deref() == context));
        self.bindings.push(Binding {
            action: action.to_owned(),
            context: context.map(str::to_owned),
            shortcut,
        });
        Ok(())
    }

    /// Adds a binding for `action` in `context` without removing other bindings
    /// for the same action (so e.g. both `Delete` and `Backspace` can trigger it).
    pub fn add_binding(
        &mut self,
        action: &str,
        context: Option<&str>,
        keys: &str,
    ) -> Result<(), String> {
        let shortcut = parse_shortcut(keys).map_err(|e| format!("{action}: {e}"))?;
        let exists = self.bindings.iter().any(|b| {
            b.action == action && b.context.as_deref() == context && b.shortcut == shortcut
        });
        if !exists {
            self.bindings.push(Binding {
                action: action.to_owned(),
                context: context.map(str::to_owned),
                shortcut,
            });
        }
        Ok(())
    }

    /// Removes the binding of `action` in `context`; false if there was none.
    pub fn unbind(&mut self, action: &str, context: Option<&str>) -> bool {
        let before = self.bindings.len();
        self.bindings
            .retain(|b| !(b.action == action && b.context.as_deref() == context));
        self.bindings.len() != before
    }

    /// The shortcut of `action` (the global binding first), if any.
    pub fn shortcut(&self, action: &str) -> Option<KeyboardShortcut> {
        self.bindings
            .iter()
            .filter(|b| b.action == action)
            .min_by_key(|b| b.context.is_some())
            .map(|b| b.shortcut)
    }

    /// The text [`parse_shortcut`] reads back (`Mod+Shift+Z`) for the binding
    /// of `action` in `context`.
    pub fn keys_text(&self, action: &str, context: Option<&str>) -> Option<String> {
        let b = self
            .bindings
            .iter()
            .find(|b| b.action == action && b.context.as_deref() == context)?;
        Some(shortcut_keys(&b.shortcut))
    }

    pub fn from_json(json: &str) -> Result<Self, String> {
        let file: KeymapFile = serde_json::from_str(json).map_err(|e| e.to_string())?;
        let mut map = Self::new();
        for b in file.bindings {
            map.add_binding(&b.action, b.context.as_deref(), &b.keys)?;
        }
        Ok(map)
    }

    /// The keymap as JSON text, in binding order.
    pub fn to_json(&self, _ctx: &Context) -> String {
        let bindings = self
            .bindings
            .iter()
            .map(|b| BindingFile {
                action: b.action.clone(),
                context: b.context.clone(),
                keys: shortcut_keys(&b.shortcut),
            })
            .collect();
        serde_json::to_string_pretty(&KeymapFile { bindings }).expect("keymap serializes")
    }

    /// Pairs of distinct actions bound to the same shortcut in overlapping contexts
    /// (same context, or one global and one scoped).
    pub fn conflicts(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (i, a) in self.bindings.iter().enumerate() {
            for b in &self.bindings[i + 1..] {
                if a.action != b.action
                    && a.shortcut == b.shortcut
                    && (a.context == b.context || a.context.is_none() || b.context.is_none())
                {
                    out.push((a.action.clone(), b.action.clone()));
                }
            }
        }
        out
    }

    /// The shortcut of `action` as the menu should show it ("⌘Z", "Ctrl+Z").
    pub fn shortcut_text(&self, ctx: &Context, action: &str) -> Option<String> {
        let binding = self
            .bindings
            .iter()
            .filter(|b| b.action == action)
            .min_by_key(|b| b.context.is_some())?;
        Some(ctx.format_shortcut(&binding.shortcut))
    }

    /// The actions whose shortcut was pressed this frame, consuming the keys.
    /// `active` lists the contexts that are active now. A binding in an active
    /// context is tried before a global one, and one with more modifiers before
    /// one with fewer. While a text field has the keyboard, only bindings with
    /// a Ctrl, Alt or Command modifier can fire.
    pub fn triggered(&self, ctx: &Context, active: &[&str]) -> Vec<String> {
        // A panel may hold the keyboard for its own keys (the tree does); only a
        // text field being typed into blocks plain keys such as Q.
        let typing = ctx.text_edit_focused();
        let mut candidates: Vec<&Binding> = self
            .bindings
            .iter()
            .filter(|b| match &b.context {
                None => true,
                Some(c) => active.contains(&c.as_str()),
            })
            .filter(|b| {
                let m = b.shortcut.modifiers;
                if !typing {
                    return true;
                }
                if !(m.ctrl || m.alt || m.command || m.mac_cmd) {
                    return false;
                }
                !is_text_edit_shortcut(&b.shortcut)
            })
            .collect();
        candidates.sort_by_key(|b| {
            (
                b.context.is_none(),
                std::cmp::Reverse(modifier_count(b.shortcut.modifiers)),
            )
        });
        candidates
            .into_iter()
            .filter(|b| ctx.input_mut(|i| i.consume_shortcut(&b.shortcut)))
            .map(|b| b.action.clone())
            .collect()
    }
}

/// Standard text-editing shortcuts that must stay with a focused `TextEdit`
/// instead of triggering editor-wide actions (e.g. `Mod+Z` undoing the model
/// while the user is typing a parameter name).
fn is_text_edit_shortcut(s: &KeyboardShortcut) -> bool {
    let m = s.modifiers;
    let primary = m.command || m.ctrl || m.mac_cmd;
    if !primary || m.alt {
        return false;
    }
    matches!(
        s.logical_key,
        Key::Z
            | Key::Y
            | Key::X
            | Key::C
            | Key::V
            | Key::A
            | Key::Backspace
            | Key::Delete
            | Key::ArrowLeft
            | Key::ArrowRight
            | Key::Home
            | Key::End
    )
}

/// The text form of a shortcut that [`parse_shortcut`] reads back.
pub fn shortcut_keys(s: &KeyboardShortcut) -> String {
    let m = s.modifiers;
    let mut parts = Vec::new();
    if m.command {
        parts.push("Mod");
    } else {
        if m.ctrl {
            parts.push("Ctrl");
        }
        if m.mac_cmd {
            parts.push("Cmd");
        }
    }
    if m.alt {
        parts.push("Alt");
    }
    if m.shift {
        parts.push("Shift");
    }
    parts.push(s.logical_key.name());
    parts.join("+")
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, RawInput};

    fn press(keymap: &Keymap, active: &[&str], key: Key, modifiers: Modifiers) -> Vec<String> {
        let ctx = Context::default();
        let mut input = RawInput::default();
        input.events.push(Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        });
        let mut fired = Vec::new();
        let mut output = ctx.run_ui(input, |ui| fired = keymap.triggered(ui.ctx(), active));
        output.textures_delta.clear();
        fired
    }

    fn sample() -> Keymap {
        let mut k = Keymap::new();
        k.bind("edit.undo", None, "Mod+Z").unwrap();
        k.bind("edit.redo", None, "Mod+Shift+Z").unwrap();
        k.bind("tool.pan", Some("viewport"), "Space").unwrap();
        k.bind("list.select-all", Some("list"), "Mod+Z").unwrap();
        k
    }

    /// Runs two frames: the first gives the keyboard to a widget (`text` makes it a
    /// text field), the second presses `key` and returns what fired.
    fn press_with_focus(keymap: &Keymap, key: Key, text: bool) -> Vec<String> {
        let ctx = Context::default();
        let mut value = String::new();
        let mut frame = |input: RawInput| {
            let mut fired = Vec::new();
            let mut output = ctx.run_ui(input, |ui| {
                if text {
                    let r = ui.text_edit_singleline(&mut value);
                    ui.memory_mut(|m| m.request_focus(r.id));
                } else {
                    let r = ui.allocate_response(egui::vec2(20.0, 20.0), egui::Sense::click());
                    ui.memory_mut(|m| m.request_focus(r.id));
                }
                fired = keymap.triggered(ui.ctx(), &[]);
            });
            output.textures_delta.clear();
            fired
        };
        frame(RawInput::default());
        let mut input = RawInput::default();
        input.events.push(Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
        frame(input)
    }

    #[test]
    fn a_focused_panel_does_not_block_plain_keys_but_a_text_field_does() {
        let mut k = Keymap::new();
        k.bind("view.pie-menu", None, "Q").unwrap();
        assert_eq!(press_with_focus(&k, Key::Q, false), ["view.pie-menu"]);
        assert!(press_with_focus(&k, Key::Q, true).is_empty());
    }

    #[test]
    fn shortcuts_parse_and_reject_nonsense() {
        let s = parse_shortcut("Mod+Shift+Z").unwrap();
        assert_eq!(s.logical_key, Key::Z);
        assert!(s.modifiers.command && s.modifiers.shift);
        for bad in ["", "Mod+", "Hyper+Z", "Mod+Nope"] {
            assert!(parse_shortcut(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn more_modifiers_are_tried_first() {
        let k = sample();
        let m = Modifiers::COMMAND | Modifiers::SHIFT;
        assert_eq!(press(&k, &[], Key::Z, m), ["edit.redo"]);
        assert_eq!(press(&k, &[], Key::Z, Modifiers::COMMAND), ["edit.undo"]);
    }

    #[test]
    fn a_context_binding_wins_over_a_global_one_and_only_when_active() {
        let k = sample();
        assert_eq!(
            press(&k, &["list"], Key::Z, Modifiers::COMMAND),
            ["list.select-all"]
        );
        assert_eq!(
            press(&k, &["viewport"], Key::Z, Modifiers::COMMAND),
            ["edit.undo"]
        );
        assert_eq!(
            press(&k, &["viewport"], Key::Space, Modifiers::NONE),
            ["tool.pan"]
        );
        assert!(press(&k, &[], Key::Space, Modifiers::NONE).is_empty());
    }

    #[test]
    fn rebinding_replaces_and_conflicts_are_reported() {
        let mut k = sample();
        k.bind("edit.undo", None, "Mod+Y").unwrap();
        assert_eq!(
            press(&k, &[], Key::Z, Modifiers::COMMAND),
            Vec::<String>::new()
        );
        assert_eq!(press(&k, &[], Key::Y, Modifiers::COMMAND), ["edit.undo"]);
        assert!(k.conflicts().is_empty());
        k.bind("edit.redo", None, "Mod+Y").unwrap();
        assert_eq!(
            k.conflicts(),
            [("edit.undo".to_owned(), "edit.redo".to_owned())]
        );
    }

    #[test]
    fn json_round_trips_and_rejects_bad_files() {
        let ctx = Context::default();
        ctx.run_ui(RawInput::default(), |_| {})
            .textures_delta
            .clear();
        let k = sample();
        let again = Keymap::from_json(&k.to_json(&ctx)).unwrap();
        assert_eq!(again.bindings, k.bindings);
        for bad in [
            "not json",
            r#"{"bindings":[{"action":"a","keys":"Hyper+Z"}]}"#,
            r#"{"bindings":[{"action":"a","keys":"Z","extra":1}]}"#,
        ] {
            assert!(Keymap::from_json(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn unbind_and_lookup() {
        let mut k = sample();
        assert_eq!(k.keys_text("edit.undo", None).as_deref(), Some("Mod+Z"));
        assert!(k.shortcut("edit.undo").is_some());
        assert!(k.unbind("edit.undo", None));
        assert!(!k.unbind("edit.undo", None));
        assert!(k.shortcut("edit.undo").is_none());
        assert_eq!(
            k.keys_text("tool.pan", Some("viewport")).as_deref(),
            Some("Space")
        );
    }

    #[test]
    fn shortcut_text_prefers_the_global_binding() {
        let ctx = Context::default();
        // Formatting needs fonts, which exist after the first frame.
        ctx.run_ui(RawInput::default(), |_| {})
            .textures_delta
            .clear();
        let t = sample().shortcut_text(&ctx, "edit.undo").unwrap();
        assert!(t.contains('Z'));
        assert!(sample().shortcut_text(&ctx, "nope").is_none());
    }

    #[test]
    fn json_keeps_multiple_bindings_for_the_same_action_and_context() {
        let json = r#"{"bindings":[
            {"action":"mesh.delete-vertices","context":"viewport:mesh","keys":"Delete"},
            {"action":"mesh.delete-vertices","context":"viewport:mesh","keys":"Backspace"}
        ]}"#;
        let k = Keymap::from_json(json).unwrap();
        assert_eq!(
            press(&k, &["viewport:mesh"], Key::Delete, Modifiers::NONE),
            ["mesh.delete-vertices"]
        );
        assert_eq!(
            press(&k, &["viewport:mesh"], Key::Backspace, Modifiers::NONE),
            ["mesh.delete-vertices"]
        );
    }

    #[test]
    fn text_edit_focus_keeps_standard_editing_shortcuts_from_firing() {
        let mut k = Keymap::new();
        k.bind("edit.undo", None, "Mod+Z").unwrap();
        k.bind("edit.redo", None, "Mod+Shift+Z").unwrap();
        k.bind("file.save", None, "Mod+S").unwrap();

        let run = |key: Key, modifiers: Modifiers| {
            let ctx = Context::default();
            let mut value = String::new();
            let mut frame = |input: RawInput| {
                let mut fired = Vec::new();
                let mut output = ctx.run_ui(input, |ui| {
                    let r = ui.text_edit_singleline(&mut value);
                    ui.memory_mut(|m| m.request_focus(r.id));
                    fired = k.triggered(ui.ctx(), &[]);
                });
                output.textures_delta.clear();
                fired
            };
            frame(RawInput::default());
            let mut input = RawInput::default();
            input.events.push(Event::Key {
                key,
                physical_key: Some(key),
                pressed: true,
                repeat: false,
                modifiers,
            });
            frame(input)
        };

        assert!(run(Key::Z, Modifiers::COMMAND).is_empty());
        assert!(run(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT).is_empty());
        assert_eq!(run(Key::S, Modifiers::COMMAND), ["file.save"]);
    }
}
