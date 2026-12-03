// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The undo history: the applied commands in order, the ones undone and still
//! redoable dimmed, and a click on any row returns to that point.

use egui::Ui;
use tsukumoe_ui::{selectable_row, tr};

use crate::dispatcher::Dispatcher;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowState {
    Applied,
    /// The newest applied command: where the model is now.
    Current,
    Undone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Jumping here leaves this many commands applied.
    pub position: usize,
    /// `None` for the initial state, before any command.
    pub label: Option<String>,
    pub state: RowState,
}

/// Row 0 is the initial state; row `n` is the state after the n-th command.
pub fn rows(dispatcher: &Dispatcher) -> Vec<Row> {
    let cursor = dispatcher.cursor();
    let mut rows = vec![Row {
        position: 0,
        label: None,
        state: if cursor == 0 {
            RowState::Current
        } else {
            RowState::Applied
        },
    }];
    for i in 0..dispatcher.log().len() {
        let position = i + 1;
        rows.push(Row {
            position,
            label: dispatcher.name_of(i),
            state: match position.cmp(&cursor) {
                std::cmp::Ordering::Less => RowState::Applied,
                std::cmp::Ordering::Equal => RowState::Current,
                std::cmp::Ordering::Greater => RowState::Undone,
            },
        });
    }
    rows
}

/// The words that name what a command does; the rest name what it is done to.
const VERBS: &[&str] = &[
    "add",
    "remove",
    "set",
    "move",
    "create",
    "delete",
    "rename",
    "duplicate",
    "reset",
    "bind",
    "unbind",
    "import",
    "capture",
    "copy",
    "clear",
    "align",
    "bake",
    "blend",
    "connect",
    "deform",
    "fit",
    "paste",
    "reparent",
    "reposition",
    "reshape",
    "rotate",
    "synthesize",
    "weld",
];

/// A history label such as `set_mesh_opacity: Face` in the language of the UI:
/// the words of the command name are translated and put in that language's
/// order, then the detail follows.
fn humanize(ctx: &egui::Context, label: &str) -> String {
    let (head, detail) = label
        .split_once(": ")
        .map_or((label, None), |(h, d)| (h, Some(d)));
    if head.is_empty()
        || !head
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return label.to_owned();
    }
    let word = |w: &str| {
        let key = format!("history-word-{w}");
        let text = tr(ctx, &key);
        if text == key { w.to_owned() } else { text }
    };
    let words: Vec<&str> = head.split('_').collect();
    let sep = tr(ctx, "history-separator");
    let mut op = if let Some(verb_at) = words.iter().position(|w| VERBS.contains(w)) {
        let verb = word(words[verb_at]);
        let rest: String = words
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != verb_at)
            .map(|(_, w)| word(w))
            .collect::<Vec<_>>()
            .join(&sep);
        tsukumoe_ui::tr_args(
            ctx,
            "history-compose",
            &[
                ("verb", verb.as_str().into()),
                ("rest", rest.as_str().into()),
            ],
        )
    } else {
        words
            .iter()
            .map(|w| word(w))
            .collect::<Vec<_>>()
            .join(&sep)
    };
    // Without a noun the composed text can carry a dangling space.
    op = op.trim().to_owned();
    if let Some(first) = op.chars().next().filter(char::is_ascii_lowercase) {
        op.replace_range(..1, &first.to_ascii_uppercase().to_string());
    }
    match detail {
        Some(d) => tsukumoe_ui::tr_args(
            ctx,
            "history-entry",
            &[("op", op.as_str().into()), ("detail", d.into())],
        ),
        None => op,
    }
}

#[derive(Clone)]
struct LabelCache {
    language: tsukumoe_ui::Language,
    revision: u64,
    len: usize,
    labels: std::sync::Arc<Vec<String>>,
}

fn cached_labels(ctx: &egui::Context, dispatcher: &Dispatcher) -> std::sync::Arc<Vec<String>> {
    let language = tsukumoe_ui::language(ctx);
    let revision = dispatcher.revision();
    let len = dispatcher.log().len();
    let id = egui::Id::unique("tsukumoe-history-labels");
    if let Some(hit) = ctx.data(|d| d.get_temp::<LabelCache>(id))
        && hit.language == language
        && hit.revision == revision
        && hit.len == len
    {
        return hit.labels;
    }
    let mut labels = Vec::with_capacity(len + 1);
    labels.push(tr(ctx, "history-initial"));
    for i in 0..len {
        let text = dispatcher
            .name_of(i)
            .as_deref()
            .map_or_else(|| tr(ctx, "history-initial"), |l| humanize(ctx, l));
        labels.push(text);
    }
    let labels = std::sync::Arc::new(labels);
    ctx.data_mut(|d| {
        d.insert_temp(
            id,
            LabelCache {
                language,
                revision,
                len,
                labels: labels.clone(),
            },
        );
    });
    labels
}

pub fn show(ui: &mut Ui, dispatcher: &mut Dispatcher) {
    let ctx = ui.ctx().clone();
    let labels = cached_labels(&ctx, dispatcher);
    let cursor = dispatcher.cursor();
    let row_height = tsukumoe_ui::Theme::get(&ctx).metrics.control;
    let last_id = ui.make_persistent_id("history-last-cursor");
    let prev_cursor = ui.data(|d| d.get_temp::<usize>(last_id));
    let scroll_to_cursor = prev_cursor != Some(cursor);
    if scroll_to_cursor {
        ui.data_mut(|d| d.insert_temp(last_id, cursor));
    }
    let mut jump = None;
    egui::ScrollArea::vertical().auto_shrink(false).show_rows(
        ui,
        row_height,
        labels.len(),
        |ui, range| {
            if scroll_to_cursor {
                let stride = row_height + ui.spacing().item_spacing.y;
                let target = egui::Rect::from_min_size(
                    egui::pos2(
                        ui.min_rect().left(),
                        ui.min_rect().top() + cursor as f32 * stride,
                    ),
                    egui::vec2(ui.available_width(), row_height),
                );
                ui.scroll_to_rect(target, None);
            }
            for position in range {
                let text = &labels[position];
                let state = match position.cmp(&cursor) {
                    std::cmp::Ordering::Less => RowState::Applied,
                    std::cmp::Ordering::Equal => RowState::Current,
                    std::cmp::Ordering::Greater => RowState::Undone,
                };
                let response = if state == RowState::Undone {
                    ui.scope(|ui| {
                        ui.multiply_opacity(0.55);
                        selectable_row(ui, false, None, text)
                    })
                    .inner
                } else {
                    selectable_row(ui, state == RowState::Current, None, text)
                }
                .on_hover_text(text);
                if response.clicked() {
                    jump = Some(position);
                }
            }
        },
    );
    if let Some(position) = jump {
        dispatcher.jump_to(position);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tsukumoe_core::command::Command;
    use tsukumoe_core::model::Model;

    fn part(name: &str) -> Command {
        Command::AddPart {
            name: name.into(),
            parent: None,
        }
    }

    #[test]
    fn rows_mark_applied_current_and_undone() {
        let mut d = Dispatcher::new(Model::new());
        assert_eq!(rows(&d).len(), 1);
        assert_eq!(rows(&d)[0].state, RowState::Current);
        for n in ["a", "b", "c"] {
            d.submit(part(n)).unwrap();
        }
        d.jump_to(2);
        let states: Vec<_> = rows(&d).iter().map(|r| r.state).collect();
        use RowState::*;
        assert_eq!(states, [Applied, Applied, Current, Undone]);
        assert_eq!(rows(&d)[3].label.as_deref(), Some("add_part: c"));
        assert_eq!(rows(&d)[3].position, 3);
        d.submit_labeled(part("d"), Some("named".into())).unwrap();
        assert_eq!(rows(&d)[3].label.as_deref(), Some("named"));
    }

    #[test]
    fn a_label_reads_in_the_language_of_the_ui() {
        let ctx = egui::Context::default();
        tsukumoe_ui::set_language(&ctx, tsukumoe_ui::Language::En);
        assert_eq!(
            humanize(&ctx, "set_mesh_opacity: Face"),
            "Set mesh opacity: Face"
        );
        assert_eq!(humanize(&ctx, "named by hand"), "named by hand");
        tsukumoe_ui::set_language(&ctx, tsukumoe_ui::Language::Ja);
        assert_eq!(
            humanize(&ctx, "set_mesh_opacity: Face"),
            "メッシュ不透明度設定: Face"
        );
        assert_eq!(humanize(&ctx, "add_part: c"), "パーツ追加: c");
        assert_eq!(humanize(&ctx, "param_add_key: P"), "パラメータキー追加: P");
    }
}
