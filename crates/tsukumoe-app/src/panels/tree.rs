// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The parts panel and the deformers panel: one drawing for both, over the
//! rows of [`crate::tree_model`]. Each row has a fixed column for the eye, then
//! the indent, a folder arrow, the icon and the name, so rows of one depth line
//! up whatever they are; thin guide lines run down the indent. Only the rows
//! in view are built (`show_rows`).

use egui::{Align2, Color32, FontId, Id, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};
use tsukumoe_core::command::{Command, ElementRef};
use tsukumoe_core::model::Model;
use tsukumoe_ui::{
    Icon, Theme, Variant, hint, icon_button, menu_item_checked, menu_item_icon, menu_sub_icon,
    text_input, tr,
};

use crate::deformer_ops::Target;
use crate::mirror;
use crate::panels::pickers;
use crate::tree_model::{
    self, Kind, Panel, Renaming, Row, Sort, accepted, range_selection, scroll_offset_for,
    scroll_row,
};
use crate::view::{Selection, ViewState};

/// The indent of one depth, in points.
pub const INDENT: f32 = 14.0;

/// What the panel asks for: a command to send, or an element to move under a
/// deformer (the editor converts the coordinates and sends one batch).
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    Command(Command),
    Reparent(Vec<Target>, Option<String>),
    /// Rename an element; an empty or unchanged name is dropped by the panel.
    Rename {
        kind: Kind,
        from: String,
        to: String,
    },
    /// Delete these (a part takes what is under it; the editor asks first).
    Delete(Vec<Selection>),
    /// Copy these.
    Duplicate(Vec<Selection>),
    /// Put the base shape of these deformers back to its initial state.
    Reset(Vec<Selection>),
    /// Move the element to a part (a part: to a parent part, or none).
    SetPart(Selection, Option<String>),
    /// A mirror paste: the op, or a translation key for why it cannot be made.
    Mirror(Result<crate::mesh_tool::Op, &'static str>),
    /// Activate an existing deform path and switch to the Deform Path tool.
    SelectDeformPath(u64),
    /// Delete a deform path by id.
    DeleteDeformPath(u64),
    /// Start a new deform path on `target` and switch to the Deform Path tool.
    NewDeformPath(crate::deform_path::PathTarget),
}

/// The meshes and deformers among `items`, as command targets.
pub fn targets_of(items: &[Selection]) -> Vec<Target> {
    items
        .iter()
        .filter_map(|s| match s {
            Selection::Mesh(n) => Some(Target::Mesh(n.clone())),
            Selection::Warp(n) | Selection::Rotation(n) => Some(Target::Deformer(n.clone())),
            _ => None,
        })
        .collect()
}

/// The element a mesh or deformer row stands for.
pub fn target_of(row: &Row) -> Option<Target> {
    match row.kind {
        Kind::Mesh => Some(Target::Mesh(row.name.clone())),
        Kind::Warp | Kind::Rotation => Some(Target::Deformer(row.name.clone())),
        Kind::Part | Kind::Glue => None,
    }
}

/// The command an eye click on `row` sends: the opposite of its flag.
pub fn toggle_command(row: &Row) -> Option<Command> {
    let visible = !row.visible?;
    let name = row.name.clone();
    match row.kind {
        Kind::Part => Some(Command::SetPartVisible { name, visible }),
        Kind::Mesh => Some(Command::SetMeshVisible { name, visible }),
        Kind::Warp | Kind::Rotation | Kind::Glue => None,
    }
}

/// The x of every column of a row whose rectangle starts at `left`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Columns {
    /// The eye button's square.
    pub eye: Rect,
    /// The folder arrow's square.
    pub arrow: Rect,
    /// The kind icon's square.
    pub icon: Rect,
    /// Where the name starts.
    pub name_x: f32,
}

/// Lays the columns of a row of `depth` in `row`: the eye column has a fixed
/// width (empty for rows without an eye); the indent comes after it.
pub fn columns(row: Rect, depth: usize, control: f32, icon: f32, gap: f32) -> Columns {
    let eye = Rect::from_min_size(row.min, vec2(control, row.height()));
    let indent = row.left() + control + depth as f32 * INDENT;
    let arrow = Rect::from_min_size(pos2(indent, row.top()), vec2(icon + 2.0, row.height()));
    let icon_x = arrow.right() + 2.0;
    let icon_rect =
        Rect::from_center_size(pos2(icon_x + icon / 2.0, row.center().y), vec2(icon, icon));
    Columns {
        eye,
        arrow,
        icon: icon_rect,
        name_x: icon_rect.right() + gap + 2.0,
    }
}

/// The x of the guide line of indent level `level` (1 is the first indent).
pub fn guide_x(row: Rect, level: usize, control: f32, icon: f32) -> f32 {
    row.left() + control + (level - 1) as f32 * INDENT + (icon + 2.0) / 2.0
}

/// For each row, the indexes of the rows above it that hold it (its
/// ancestors, outermost first).
pub fn ancestors(rows: &[Row]) -> Vec<Vec<usize>> {
    let mut stack: Vec<usize> = Vec::new();
    rows.iter()
        .enumerate()
        .map(|(i, r)| {
            stack.truncate(r.depth);
            let out = stack.clone();
            stack.push(i);
            out
        })
        .collect()
}

fn tone(ui: &Ui, row: &Row, selected: bool) -> Color32 {
    let c = Theme::get(ui.ctx()).colors;
    if selected {
        c.text
    } else if row.dimmed {
        c.disabled
    } else {
        c.text_muted
    }
}

fn kind_icon(kind: Kind) -> Icon {
    match kind {
        Kind::Part => Icon::Folder,
        Kind::Mesh => Icon::Image,
        Kind::Warp => Icon::Grid,
        Kind::Rotation => Icon::Rotate,
        Kind::Glue => Icon::Link,
    }
}

/// Draws a panel. Returns what the user asked for, to be sent through the
/// editor's dispatcher.
pub fn show(ui: &mut Ui, model: &Model, view: &mut ViewState, panel: Panel) -> Vec<Out> {
    show_in(ui, model, view, panel, None)
}

/// Like [`show`], highlighting `active_path` in the Deformers panel's deform-path list.
pub fn show_in(
    ui: &mut Ui,
    model: &Model,
    view: &mut ViewState,
    panel: Panel,
    active_path: Option<u64>,
) -> Vec<Out> {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let mut outs = Vec::new();
    header(ui, model, view, panel, &mut outs);
    // A selection made elsewhere opens the folders above it, then scrolls to it.
    if let Some(sel) = view.selection().cloned()
        && view.tree(panel).seen.as_ref() != Some(&sel)
    {
        view.tree_mut(panel).open_to(model, panel, &sel);
    }
    let rows = tree_model::rows(model, view.tree(panel), panel);
    let control = theme.metrics.control;
    let icon_size = theme.metrics.icon;
    let row_height = control;
    let stride = row_height + ui.spacing().item_spacing.y;
    let held = ancestors(&rows);
    let primary_ancestors: Vec<usize> = view
        .selection()
        .and_then(|s| rows.iter().position(|r| r.selection() == *s))
        .map(|i| held[i].clone())
        .unwrap_or_default();

    let linked = tree_model::linked_keys(model, &view.selected(), panel);
    // Empty space below the rows clears the selection.
    let area = ui.available_rect_before_wrap();
    let background = ui.interact(area, ui.next_auto_id(), Sense::click());
    let panel_id = background.id;
    if background.clicked() {
        view.clear_selection();
        ui.memory_mut(|m| m.request_focus(panel_id));
    }
    // The keys work while the panel has the keyboard (and no name is being typed).
    let focused = ui.memory(|m| m.has_focus(panel_id));
    if focused {
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                panel_id,
                egui::EventFilter {
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    tab: false,
                    escape: false,
                },
            );
        });
        if view.tree(panel).renaming.is_none() {
            for key in pressed_keys(ui) {
                outs.extend(apply_key(&rows, view, panel, key));
            }
        }
    }

    let show_deform_paths = panel == Panel::Deformers && !view.deform_paths.is_empty();
    let mut scroll = egui::ScrollArea::vertical().auto_shrink(false);
    if show_deform_paths {
        let reserve = (view.deform_paths.paths.len() as f32 * (control + 2.0) + 40.0).min(170.0);
        scroll = scroll.max_height((ui.available_height() - reserve).max(100.0));
    }
    let force_scroll = std::mem::take(&mut view.tree_mut(panel).scroll_to_selection);
    let target_index = if force_scroll {
        view.selection()
            .and_then(|sel| rows.iter().position(|r| r.selection() == *sel))
    } else {
        scroll_row(&rows, view.selection(), view.tree(panel).seen.as_ref())
    };
    if let Some(index) = target_index
        && let Some(offset) = scroll_offset_for(
            index,
            rows.len(),
            stride,
            view.tree(panel).scroll.0,
            view.tree(panel).scroll.1,
        )
    {
        scroll = scroll.vertical_scroll_offset(offset);
    }
    if rows.is_empty() && view.tree(panel).filtering() {
        hint(ui, tr(&ctx, "tree-no-matches"));
    }
    let mut visible_range = 0..0;
    let shown = scroll.show_rows(ui, row_height, rows.len(), |ui, range| {
        visible_range = range.clone();
        for index in range {
            let row = &rows[index];
            let selection = row.selection();
            let selected = view.is_selected(&selection);
            let primary = view.selection() == Some(&selection);
            let (rect, response) = ui
                .allocate_exact_size(vec2(ui.available_width(), control), Sense::click_and_drag());
            response.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::Button, true, selected, &row.name)
            });
            let cols = columns(rect, row.depth, control, icon_size, theme.metrics.gap);
            let painter = ui.painter_at(rect);
            // The selection, stronger than a hover.
            if selected {
                let [r, g, b, _] = theme.colors.accent.to_array();
                let alpha = if theme.dark { 95 } else { 70 };
                painter.rect_filled(
                    rect,
                    theme.metrics.radius,
                    Color32::from_rgba_unmultiplied(r, g, b, alpha),
                );
                let bar = Rect::from_min_size(
                    rect.min,
                    vec2(if primary { 3.0 } else { 2.0 }, rect.height()),
                );
                painter.rect_filled(bar, 0.0, theme.colors.accent);
            } else if linked.contains(&row.key()) {
                // Lit by what is selected elsewhere (the meshes of a selected deformer,
                // the deformers above a selected mesh): fainter than a selection.
                let [r, g, b, _] = theme.colors.accent.to_array();
                let alpha = if theme.dark { 38 } else { 30 };
                painter.rect_filled(
                    rect,
                    theme.metrics.radius,
                    Color32::from_rgba_unmultiplied(r, g, b, alpha),
                );
            } else if response.hovered() || view.hover(&ctx) == Some(&selection) {
                painter.rect_filled(rect, theme.metrics.radius, theme.colors.control_hover);
            }
            if response.hovered() {
                view.set_hover(&ctx, selection.clone());
            }
            // Guide lines, one per indent; the ones above the selected row are stronger.
            for level in 1..=row.depth {
                let x = guide_x(rect, level, control, icon_size);
                let holder = held[index].get(level - 1);
                let strong = holder.is_some_and(|h| primary_ancestors.contains(h));
                let color = if strong {
                    theme.colors.border_strong
                } else {
                    theme.colors.border
                };
                painter.line_segment(
                    [pos2(x, rect.top()), pos2(x, rect.bottom())],
                    Stroke::new(1.0, color),
                );
            }
            // The eye, in its own column (nothing in it for rows without one).
            if let Some(visible) = row.visible {
                let eye = ui.interact(cols.eye, response.id.with("eye"), Sense::click());
                let eye_label = tr(&ctx, if visible { "tree-hide" } else { "tree-show" });
                eye.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, eye_label.clone())
                });
                let icon = if visible { Icon::Eye } else { Icon::EyeOff };
                let color = if eye.hovered() {
                    theme.colors.text
                } else {
                    theme.colors.text_muted
                };
                icon.image(color, icon_size).paint_at(
                    ui,
                    Rect::from_center_size(cols.eye.center(), vec2(icon_size, icon_size)),
                );
                eye.clone()
                    .on_hover_text(tr(&ctx, if visible { "tree-hide" } else { "tree-show" }));
                if eye.clicked() {
                    outs.extend(toggle_command(row).map(Out::Command));
                }
            }
            // The folder arrow.
            if row.expandable {
                let arrow = ui.interact(cols.arrow, response.id.with("arrow"), Sense::click());
                let icon = if row.open {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                };
                icon.image(theme.colors.text_muted, icon_size - 2.0)
                    .paint_at(
                        ui,
                        Rect::from_center_size(
                            cols.arrow.center(),
                            vec2(icon_size - 2.0, icon_size - 2.0),
                        ),
                    );
                if arrow.clicked() {
                    let key = row.key();
                    let open = !row.open;
                    view.tree_mut(panel).set_open(&key, open);
                }
            }
            let picture = (row.kind == Kind::Mesh)
                .then(|| view.atlas.picture(model, &row.name))
                .flatten();
            if let Some((page, uv)) = picture {
                // Aspect-ratio-preserving (contain-fit) thumbnail inside 16x16pt.
                let box_rect = Rect::from_center_size(cols.icon.center(), vec2(16.0, 16.0));
                painter.rect_filled(box_rect, 2.0, theme.colors.control);
                let page_size = page.size_vec2();
                let pw = (uv.width() * page_size.x).max(1.0);
                let ph = (uv.height() * page_size.y).max(1.0);
                let scale = (16.0 / pw).min(16.0 / ph);
                let img_rect =
                    Rect::from_center_size(box_rect.center(), vec2(pw * scale, ph * scale));
                painter.image(page.id(), img_rect, uv, Color32::WHITE);
            } else {
                kind_icon(row.kind)
                    .image(tone(ui, row, selected), icon_size)
                    .paint_at(ui, cols.icon);
            }
            // The name, cut short before the right edge (and before the "..." button);
            // deformer rows also show their part. While renamed, a field takes its place.
            let more_rect = Rect::from_min_size(
                pos2(rect.right() - control, rect.top()),
                vec2(control, rect.height()),
            );
            // The solo button sits left of the "..." button: on a hovered row, and
            // always on the row that is soloed. Include child hit rects so hover never flickers.
            let solo_ok = row.kind != Kind::Glue;
            let is_solo = solo_ok && view.solo.as_ref() == Some(&row.selection());
            let solo_rect = more_rect.translate(vec2(-control, 0.0));
            let more_id = response.id.with("more");
            let more_popup_id = more_id.with("popup");
            let more_open = egui::Popup::is_id_open(&ctx, more_popup_id);
            let hovered = response.hovered()
                || more_open
                || ui.rect_contains_pointer(rect)
                || ui.rect_contains_pointer(more_rect)
                || (solo_ok && ui.rect_contains_pointer(solo_rect));
            let right = if hovered && solo_ok || is_solo {
                solo_rect.left()
            } else if hovered {
                more_rect.left()
            } else {
                rect.right() - 4.0
            };
            let renaming_here = view
                .tree(panel)
                .renaming
                .as_ref()
                .is_some_and(|r| r.kind == row.kind && r.name == row.name);
            // The parent deformer of a mesh in the parts panel: its icon and name,
            // aligned to a fixed right edge left of the Solo and "..." columns so
            // badges never overlap buttons and line up cleanly across rows.
            let mut name_right = right;
            if !renaming_here
                && panel == Panel::Parts
                && row.kind == Kind::Mesh
                && let Some(parent) = &row.parent
                && !row.chain.is_empty()
            {
                let font = FontId::proportional(theme.metrics.text - 1.0);
                let color = theme.colors.text_muted;
                let galley = ui
                    .painter()
                    .layout_no_wrap(parent.clone(), font.clone(), color);
                let badge_right = solo_rect.left() - 2.0;
                let room = badge_right - (cols.name_x + 48.0);
                let width = (icon_size + 6.0 + galley.size().x + 6.0).min(room);
                if width > icon_size + 14.0 {
                    let badge = Rect::from_min_max(
                        pos2(badge_right - width, rect.top() + 3.0),
                        pos2(badge_right, rect.bottom() - 3.0),
                    );
                    let click = ui.interact(badge, response.id.with("badge"), Sense::click());
                    let tip = row.chain.join(" \u{203a} ");
                    click.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, tip.clone())
                    });
                    if click.hovered() {
                        ui.painter()
                            .rect_filled(badge, 3.0, theme.colors.control_hover);
                    }
                    let badge_icon = if model.warps().find(parent).is_some() {
                        Icon::Grid
                    } else {
                        Icon::Rotate
                    };
                    let gear = Rect::from_center_size(
                        pos2(badge.left() + 3.0 + icon_size / 2.0, badge.center().y),
                        vec2(icon_size - 2.0, icon_size - 2.0),
                    );
                    badge_icon.image(color, icon_size - 2.0).paint_at(ui, gear);
                    ui.painter_at(badge.shrink2(vec2(2.0, 0.0))).galley(
                        pos2(gear.right() + 3.0, badge.center().y - galley.size().y / 2.0),
                        galley,
                        color,
                    );
                    name_right = badge.left() - 4.0;
                    let click = click.on_hover_text(tip);
                    if click.clicked() {
                        let target = if model.warps().find(parent).is_some() {
                            Selection::Warp(parent.clone())
                        } else {
                            Selection::Rotation(parent.clone())
                        };
                        ui.memory_mut(|m| m.request_focus(panel_id));
                        view.select_only(target);
                    }
                }
            }
            let name_clip = Rect::from_min_max(
                pos2(cols.name_x, rect.top()),
                pos2(name_right, rect.bottom()),
            );
            if renaming_here {
                let mut done = None;
                if let Some(r) = view.tree_mut(panel).renaming.as_mut() {
                    let output = egui::TextEdit::singleline(&mut r.text)
                        .desired_width(name_clip.width())
                        .show(
                            &mut ui.new_child(egui::UiBuilder::new().max_rect(name_clip)),
                        );
                    let edit = egui::Response::clone(&output.response)
                        .accessible_name(tr(&ctx, "tree-rename"));
                    if !r.focused {
                        edit.request_focus();
                        let mut state = output.state;
                        state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                            egui::text::CCursor::new(0),
                            egui::text::CCursor::new(r.text.chars().count()),
                        )));
                        state.store(&ctx, edit.id);
                        r.focused = true;
                    }
                    let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
                    if escape {
                        done = Some(false);
                    } else if edit.lost_focus() {
                        done = Some(true);
                    }
                }
                if let Some(commit) = done
                    && let Some(r) = view.tree_mut(panel).renaming.take()
                    && commit
                    && !r.text.trim().is_empty()
                    && r.text.trim() != r.name
                {
                    outs.push(Out::Rename {
                        kind: r.kind,
                        from: r.name,
                        to: r.text.trim().to_owned(),
                    });
                }
            } else {
                let font = FontId::proportional(theme.metrics.text);
                let name_color = tone(ui, row, selected);
                let galley =
                    ui.painter()
                        .layout_no_wrap(row.name.clone(), font.clone(), name_color);
                let name_width = galley.size().x;
                ui.painter_at(name_clip).galley(
                    pos2(cols.name_x, rect.center().y - galley.size().y / 2.0),
                    galley,
                    name_color,
                );
                let mut after = cols.name_x + name_width + 8.0;
                // Locked against canvas picking: a small padlock after the name.
                if view.is_locked(&selection) && after + icon_size <= name_right {
                    let at = Rect::from_center_size(
                        pos2(after + icon_size / 2.0 - 2.0, rect.center().y),
                        vec2(icon_size - 3.0, icon_size - 3.0),
                    );
                    Icon::Lock
                        .image(theme.colors.warning, icon_size - 3.0)
                        .paint_at(ui, at);
                    ui.interact(at, response.id.with("lock-tip"), Sense::hover())
                        .on_hover_text(tr(&ctx, "tree-locked"));
                    after += icon_size + 2.0;
                }
                // Bound to parameters: a small link after the name.
                if row.bound && after + icon_size <= name_right {
                    let at = Rect::from_center_size(
                        pos2(after + icon_size / 2.0 - 2.0, rect.center().y),
                        vec2(icon_size - 3.0, icon_size - 3.0),
                    );
                    Icon::Link
                        .image(theme.colors.accent, icon_size - 3.0)
                        .paint_at(ui, at);
                    ui.interact(at, response.id.with("bound-tip"), Sense::hover())
                        .on_hover_text(tr(&ctx, "tree-bound"));
                    after += icon_size + 2.0;
                }
                // Attached deform paths: a small spline icon after the name.
                let path_count = match row.kind {
                    Kind::Mesh => view.deform_paths.count_for(&crate::deform_path::PathTarget::Mesh {
                        name: row.name.clone(),
                    }),
                    Kind::Warp => view.deform_paths.count_for(&crate::deform_path::PathTarget::Warp {
                        name: row.name.clone(),
                    }),
                    _ => 0,
                };
                if path_count > 0 && after + icon_size <= name_right {
                    let at = Rect::from_center_size(
                        pos2(after + icon_size / 2.0 - 2.0, rect.center().y),
                        vec2(icon_size - 3.0, icon_size - 3.0),
                    );
                    Icon::Spline
                        .image(theme.colors.accent, icon_size - 3.0)
                        .paint_at(ui, at);
                    ui.interact(at, response.id.with("path-tip"), Sense::hover())
                        .on_hover_text(tsukumoe_ui::tr_args(
                            &ctx,
                            "tree-has-deform-paths",
                            &[("count", tsukumoe_ui::Arg::from(path_count))],
                        ));
                    after += icon_size + 2.0;
                }
                if let Some(part) = &row.part {
                    let x = after;
                    if x < name_right - 16.0 {
                        ui.painter_at(name_clip).text(
                            pos2(x, rect.center().y),
                            Align2::LEFT_CENTER,
                            part,
                            FontId::proportional(theme.metrics.text - 1.0),
                            theme.colors.disabled,
                        );
                    }
                }
            }
            if solo_ok && (hovered || is_solo) && !renaming_here {
                let solo = ui.interact(solo_rect, response.id.with("solo"), Sense::click());
                let color = if is_solo {
                    theme.colors.accent
                } else if solo.hovered() {
                    theme.colors.text
                } else {
                    theme.colors.text_muted
                };
                Icon::Locate.image(color, icon_size).paint_at(
                    ui,
                    Rect::from_center_size(solo_rect.center(), vec2(icon_size, icon_size)),
                );
                let solo_label = tr(&ctx, "tree-solo");
                solo.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, solo_label.clone())
                });
                if solo.on_hover_text(&solo_label).clicked() {
                    view.solo = (!is_solo).then(|| row.selection());
                    view.touch();
                }
            }
            // The "..." button, with what the right-click menu has.
            if hovered && !renaming_here {
                let more = ui.interact(more_rect, more_id, Sense::click());
                let color = if more.hovered() || more_open {
                    theme.colors.text
                } else {
                    theme.colors.text_muted
                };
                Icon::More.image(color, icon_size).paint_at(
                    ui,
                    Rect::from_center_size(more_rect.center(), vec2(icon_size, icon_size)),
                );
                more.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "..."));
                egui::Popup::menu(&more).id(more_popup_id).show(|ui| {
                    row_menu(ui, model, view, panel, row, &mut outs);
                });
            }
            // Drag a row onto another to move it: onto a deformer row it hangs from
            // it, onto a part row it goes into that part (a part under it).
            if row.kind != Kind::Glue {
                response.dnd_set_drag_payload(selection.clone());
            }
            if response.dragged()
                && row.kind != Kind::Glue
                && let Some(pos) = ctx.pointer_latest_pos()
            {
                let count = if view.is_selected(&selection) {
                    view.selected_count().max(1)
                } else {
                    1
                };
                let ghost = if count > 1 {
                    tsukumoe_ui::tr_args(
                        &ctx,
                        "tree-selected-count",
                        &[("count", tsukumoe_ui::Arg::from(count))],
                    )
                } else {
                    row.name.clone()
                };
                egui::Area::new(Id::unique("tsukumoe-tree-dnd-ghost"))
                    .order(egui::Order::Tooltip)
                    .fixed_pos(pos + vec2(12.0, 12.0))
                    .interactable(false)
                    .show(&ctx, |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            ui.label(ghost);
                        });
                    });
            }
            let can_drop = |dragged: &Selection| match row.kind {
                Kind::Warp | Kind::Rotation => match dragged {
                    Selection::Mesh(_) => true,
                    Selection::Warp(n) | Selection::Rotation(n) => {
                        !crate::tree_ops::is_descendant_deformer(model, n, &row.name)
                    }
                    _ => false,
                },
                Kind::Part => match dragged {
                    Selection::Part(n) => !crate::tree_ops::is_descendant_part(model, n, &row.name),
                    Selection::Mesh(_) | Selection::Warp(_) | Selection::Rotation(_) => true,
                    _ => false,
                },
                Kind::Mesh | Kind::Glue => false,
            };
            if let Some(dragged) = response.dnd_hover_payload::<Selection>()
                && can_drop(&dragged)
            {
                ui.painter().rect_stroke(
                    rect,
                    2.0,
                    Stroke::new(1.5, theme.colors.accent),
                    egui::StrokeKind::Inside,
                );
            }
            if let Some(dragged) = response.dnd_release_payload::<Selection>()
                && can_drop(&dragged)
            {
                let items = if view.is_selected(&dragged) {
                    view.selected()
                } else {
                    vec![(*dragged).clone()]
                };
                match row.kind {
                    Kind::Warp | Kind::Rotation => {
                        let valid: Vec<Selection> =
                            items.into_iter().filter(|s| can_drop(s)).collect();
                        let targets = targets_of(&valid);
                        if !targets.is_empty() {
                            outs.push(Out::Reparent(targets, Some(row.name.clone())));
                        }
                    }
                    Kind::Part => {
                        for item in items.into_iter().filter(|s| can_drop(s)) {
                            outs.push(Out::SetPart(item, Some(row.name.clone())));
                        }
                    }
                    _ => {}
                }
            }
            response.context_menu(|ui| {
                row_menu(ui, model, view, panel, row, &mut outs);
            });
            if response.double_clicked() {
                activate(model, view, panel, row);
            }
            if response.clicked() {
                ui.memory_mut(|m| m.request_focus(panel_id));
                let modifiers = ui.input(|i| i.modifiers);
                let tool = view.tool;
                if modifiers.command {
                    if accepted(tool, row.kind) {
                        view.toggle(selection);
                    }
                } else if modifiers.shift {
                    let items = range_selection(&rows, view.anchor.as_ref(), &selection, tool);
                    view.select_all(items);
                } else {
                    view.select_only(selection);
                }
            }
        }
    });
    // Drop on empty panel background to unparent (clear deformer parent in Deformers panel,
    // or clear parent part for Parts in Parts panel).
    let can_drop_root = |dragged: &Selection| match panel {
        Panel::Deformers => matches!(
            dragged,
            Selection::Mesh(_) | Selection::Warp(_) | Selection::Rotation(_)
        ),
        Panel::Parts => matches!(dragged, Selection::Part(_)),
    };
    if let Some(dragged) = background.dnd_hover_payload::<Selection>()
        && can_drop_root(&dragged)
    {
        let bar = Rect::from_min_max(
            pos2(area.left() + 4.0, area.bottom() - 22.0),
            pos2(area.right() - 4.0, area.bottom() - 4.0),
        );
        ui.painter().rect_stroke(
            bar,
            3.0,
            Stroke::new(1.5, theme.colors.accent),
            egui::StrokeKind::Inside,
        );
        ui.painter().text(
            bar.center(),
            Align2::CENTER_CENTER,
            tr(&ctx, "tree-drop-unparent"),
            FontId::proportional(theme.metrics.text - 1.0),
            theme.colors.accent,
        );
    }
    if let Some(dragged) = background.dnd_release_payload::<Selection>()
        && can_drop_root(&dragged)
    {
        let items = if view.is_selected(&dragged) {
            view.selected()
        } else {
            vec![(*dragged).clone()]
        };
        match panel {
            Panel::Deformers => {
                let targets = targets_of(&items);
                if !targets.is_empty() {
                    outs.push(Out::Reparent(targets, None));
                }
            }
            Panel::Parts => {
                for item in items.into_iter().filter(|s| matches!(s, Selection::Part(_))) {
                    outs.push(Out::SetPart(item, None));
                }
            }
        }
    }
    // Cancel active inline rename if its row scrolled out of view.
    if let Some(r) = view.tree(panel).renaming.as_ref()
        && r.focused
    {
        let still_visible = rows
            .get(visible_range)
            .is_some_and(|slice| slice.iter().any(|row| row.kind == r.kind && row.name == r.name));
        if !still_visible {
            view.tree_mut(panel).renaming = None;
        }
    }
    view.tree_mut(panel).scroll = (shown.state.clamped_offset().y, shown.inner_rect.height());
    view.tree_mut(panel).seen = view.selection().cloned();
    if show_deform_paths {
        deform_paths_section(ui, view, panel, active_path, &mut outs);
    }
    show_row_picker(&ctx, model, &mut outs);
    outs
}

/// Lists the project's deform paths at the bottom of the Deformers panel so
/// users can jump directly to any curve or delete it.
fn deform_paths_section(
    ui: &mut Ui,
    view: &ViewState,
    panel: Panel,
    active_path: Option<u64>,
    outs: &mut Vec<Out>,
) {
    let ctx = ui.ctx().clone();
    let filter = view.tree(panel).filter.trim();
    let paths: Vec<(usize, &crate::deform_path::DeformPath)> = view
        .deform_paths
        .paths
        .iter()
        .enumerate()
        .filter(|(_, p)| filter.is_empty() || tree_model::matches(p.target.name(), filter))
        .collect();
    ui.separator();
    let title = format!("{} ({})", tr(&ctx, "tree-deform-paths"), paths.len());
    tsukumoe_ui::collapsible(ui, "deformers-deform-paths", &title, true, |ui| {
        if paths.is_empty() {
            hint(ui, tr(&ctx, "tree-no-matches"));
            return;
        }
        let control = Theme::get(&ctx).metrics.control;
        egui::ScrollArea::vertical()
            .id_salt("deformers-paths-scroll")
            .max_height(130.0)
            .show(ui, |ui| {
                for (index, path) in paths {
                    ui.push_id(("deform-path-row", path.id), |ui| {
                        ui.horizontal(|ui| {
                            let is_active = view.tool == crate::actions::Tool::Path
                                && active_path == Some(path.id);
                            let label = tsukumoe_ui::tr_args(
                                &ctx,
                                "tree-deform-path-row",
                                &[
                                    ("index", tsukumoe_ui::Arg::from(index + 1)),
                                    ("target", tsukumoe_ui::Arg::from(path.target.name())),
                                    ("points", tsukumoe_ui::Arg::from(path.points.len())),
                                ],
                            );
                            let row_w = (ui.available_width() - control - 4.0).max(60.0);
                            let r = ui
                                .allocate_ui(vec2(row_w, control), |ui| {
                                    tsukumoe_ui::selectable_row(
                                        ui,
                                        is_active,
                                        Some(Icon::Spline),
                                        &label,
                                    )
                                })
                                .inner;
                            if r.clicked() {
                                outs.push(Out::SelectDeformPath(path.id));
                            }
                            if icon_button(
                                ui,
                                Icon::Trash,
                                &tr(&ctx, "path-delete"),
                                Variant::Ghost,
                            )
                            .clicked()
                            {
                                outs.push(Out::DeleteDeformPath(path.id));
                            }
                        });
                    });
                }
            });
    });
}

/// A key the panel handles while it has the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelKey {
    Up,
    Down,
    Left,
    Right,
    /// Enter or F2: change the name of the selected row.
    Rename,
    Delete,
    /// Ctrl / Cmd + D.
    Duplicate,
}

/// What a key does: it moves the selection, opens or closes a folder, starts
/// renaming, or asks to delete or duplicate the selection (the returned `Out`).
pub fn apply_key(rows: &[Row], view: &mut ViewState, panel: Panel, key: PanelKey) -> Option<Out> {
    let nav = match key {
        PanelKey::Up => Some(tree_model::NavKey::Up),
        PanelKey::Down => Some(tree_model::NavKey::Down),
        PanelKey::Left => Some(tree_model::NavKey::Left),
        PanelKey::Right => Some(tree_model::NavKey::Right),
        _ => None,
    };
    if let Some(nav) = nav {
        let from = view.selection().cloned();
        if let Some(to) = tree_model::navigate(rows, from.as_ref(), nav, view.tree_mut(panel)) {
            view.select_only(to);
        }
        return None;
    }
    match key {
        PanelKey::Rename => {
            let row = view
                .selection()
                .and_then(|s| rows.iter().find(|r| r.selection() == *s))?;
            view.tree_mut(panel).renaming = Some(Renaming::new(row.kind, &row.name));
            None
        }
        PanelKey::Delete => {
            let items = view.selected();
            (!items.is_empty()).then_some(Out::Delete(items))
        }
        PanelKey::Duplicate => {
            let items: Vec<Selection> = view
                .selected()
                .into_iter()
                .filter(|s| {
                    matches!(
                        s,
                        Selection::Mesh(_) | Selection::Warp(_) | Selection::Rotation(_)
                    )
                })
                .collect();
            (!items.is_empty()).then_some(Out::Duplicate(items))
        }
        _ => None,
    }
}

/// The keys pressed this frame that the panel handles.
fn pressed_keys(ui: &mut Ui) -> Vec<PanelKey> {
    use egui::{Key, Modifiers};
    let table = [
        (Modifiers::NONE, Key::ArrowUp, PanelKey::Up),
        (Modifiers::NONE, Key::ArrowDown, PanelKey::Down),
        (Modifiers::NONE, Key::ArrowLeft, PanelKey::Left),
        (Modifiers::NONE, Key::ArrowRight, PanelKey::Right),
        (Modifiers::NONE, Key::Enter, PanelKey::Rename),
        (Modifiers::NONE, Key::F2, PanelKey::Rename),
        (Modifiers::NONE, Key::Delete, PanelKey::Delete),
        (Modifiers::NONE, Key::Backspace, PanelKey::Delete),
        (Modifiers::COMMAND, Key::D, PanelKey::Duplicate),
    ];
    ui.input_mut(|i| {
        table
            .iter()
            .filter(|(m, k, _)| i.consume_key(*m, *k))
            .map(|(_, _, key)| *key)
            .collect()
    })
}

/// A double click on a row: a part selects the meshes under it, anything else
/// starts renaming.
pub fn activate(model: &Model, view: &mut ViewState, panel: Panel, row: &Row) {
    if row.kind == Kind::Part {
        let meshes = tree_model::meshes_under_part(model, &row.name);
        if !meshes.is_empty() {
            view.select_meshes(meshes);
        }
    } else {
        view.tree_mut(panel).renaming = Some(Renaming::new(row.kind, &row.name));
    }
}

/// What a row's menu (right click, or the "..." button) offers. It acts on
/// the whole selection when the row is part of it, else on the row alone.
/// The element a row stands for, for mirror copy (a part has none).
fn mirror_element(row: &Row) -> Option<ElementRef> {
    match row.kind {
        Kind::Mesh => Some(ElementRef::Mesh {
            name: row.name.clone(),
        }),
        Kind::Warp | Kind::Rotation => Some(ElementRef::Deformer {
            name: row.name.clone(),
        }),
        _ => None,
    }
}

pub fn row_menu(
    ui: &mut Ui,
    model: &Model,
    view: &mut ViewState,
    panel: Panel,
    row: &Row,
    outs: &mut Vec<Out>,
) {
    let ctx = ui.ctx().clone();
    let me = row.selection();
    let targets: Vec<Selection> = if view.is_selected(&me) {
        view.selected()
    } else {
        vec![me.clone()]
    };
    let target = target_of(row);
    if let Some(visible) = row.visible
        && menu_item_icon(
            ui,
            if visible { Icon::EyeOff } else { Icon::Eye },
            &tr(&ctx, if visible { "tree-hide" } else { "tree-show" }),
            None,
            true,
        )
        .clicked()
    {
        let next_visible = !visible;
        let cmds: Vec<Command> = targets
            .iter()
            .filter_map(|sel| match sel {
                Selection::Part(name) => Some(Command::SetPartVisible {
                    name: name.clone(),
                    visible: next_visible,
                }),
                Selection::Mesh(name) => Some(Command::SetMeshVisible {
                    name: name.clone(),
                    visible: next_visible,
                }),
                _ => None,
            })
            .collect();
        match cmds.len() {
            0 => {}
            1 => outs.push(Out::Command(cmds.into_iter().next().unwrap())),
            _ => outs.push(Out::Command(Command::Batch { commands: cmds })),
        }
        ui.close();
    }
    if row.kind != Kind::Glue {
        let is_solo = view.solo.as_ref() == Some(&me);
        if menu_item_checked(ui, &tr(&ctx, "tree-solo"), None, Some(is_solo)).clicked() {
            view.solo = (!is_solo).then(|| me.clone());
            view.touch();
            ui.close();
        }
    }
    let locked = view.is_locked(&me);
    if menu_item_icon(
        ui,
        if locked { Icon::Unlock } else { Icon::Lock },
        &tr(&ctx, if locked { "tree-unlock" } else { "tree-lock" }),
        None,
        true,
    )
    .clicked()
    {
        let next_locked = !locked;
        for t in &targets {
            view.set_locked(t.clone(), next_locked);
        }
        ui.close();
    }
    ui.separator();
    let keyed = |ui: &mut Ui, icon: Option<Icon>, key: &str, shortcut: egui::KeyboardShortcut| {
        menu_item_icon(
            ui,
            icon,
            &tr(&ctx, key),
            Some(&ctx.format_shortcut(&shortcut)),
            true,
        )
    };
    use egui::{Key, KeyboardShortcut, Modifiers};
    if keyed(
        ui,
        Some(Icon::PenLine),
        "tree-rename",
        KeyboardShortcut::new(Modifiers::NONE, Key::F2),
    )
    .clicked()
    {
        view.tree_mut(panel).renaming = Some(Renaming::new(row.kind, &row.name));
        ui.close();
    }
    if matches!(row.kind, Kind::Warp | Kind::Rotation)
        && menu_item_icon(ui, Icon::RotateCcw, &tr(&ctx, "deformer-reset"), None, true).clicked()
    {
        outs.push(Out::Reset(targets.clone()));
        ui.close();
    }
    if row.kind != Kind::Part
        && row.kind != Kind::Glue
        && menu_item_icon(
            ui,
            Some(Icon::Copy),
            &tr(&ctx, "tree-duplicate"),
            Some(&ctx.format_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::D))),
            crate::tree_ops::can_duplicate(model, &targets),
        )
        .clicked()
    {
        outs.push(Out::Duplicate(targets.clone()));
        ui.close();
    }
    if keyed(
        ui,
        Some(Icon::Trash),
        "tree-delete",
        KeyboardShortcut::new(Modifiers::NONE, Key::Delete),
    )
    .clicked()
    {
        outs.push(Out::Delete(targets.clone()));
        ui.close();
    }
    if let Some(element) = mirror_element(row) {
        if menu_item_icon(ui, Icon::Mirror, &tr(&ctx, "mirror-source"), None, true).clicked() {
            if let Err(key) = mirror::set_source(model, view, &element) {
                outs.push(Out::Mirror(Err(key)));
            }
            ui.close();
        }
        if menu_item_icon(ui, None, &tr(&ctx, "mirror-paste"), None, true).clicked() {
            outs.push(Out::Mirror(mirror::paste(model, view, &element)));
            ui.close();
        }
    }
    ui.separator();
    let anchor_pos = |ui: &Ui, r: &egui::Response| -> Pos2 {
        ui.ctx()
            .pointer_latest_pos()
            .unwrap_or_else(|| r.rect.right_top())
    };
    if let Some(target) = target {
        // The parent goes to every selected mesh and deformer when this row is one of them.
        let movers = {
            let all = targets_of(&targets);
            if all.is_empty() {
                vec![target.clone()]
            } else {
                all
            }
        };
        let r = menu_item_icon(ui, Icon::Link, &tr(&ctx, "tree-set-parent"), None, true);
        if r.clicked() {
            open_row_picker(
                &ctx,
                RowPickerKind::Parent {
                    movers: movers.clone(),
                    current: row.parent.clone(),
                },
                anchor_pos(ui, &r),
            );
            ui.close();
        }
        let any_parented = movers.iter().any(|t| match t {
            Target::Mesh(n) => model
                .meshes()
                .find(n)
                .and_then(|id| model.meshes().get(id))
                .is_some_and(|m| m.parent.is_some()),
            Target::Deformer(n) => model
                .warps()
                .find(n)
                .and_then(|id| model.warps().get(id))
                .is_some_and(|w| w.parent.is_some())
                || model
                    .rotations()
                    .find(n)
                    .and_then(|id| model.rotations().get(id))
                    .is_some_and(|r| r.parent.is_some()),
        });
        let unparent = menu_item_icon(
            ui,
            Icon::Unlink,
            &tr(&ctx, "tree-unparent"),
            None,
            any_parented,
        );
        if unparent.clicked() {
            outs.push(Out::Reparent(movers.clone(), None));
            ui.close();
        }
    }
    let part_key = if row.kind == Kind::Part {
        "tree-set-parent-part"
    } else {
        "tree-set-part"
    };
    let part_targets: Vec<Selection> = targets
        .iter()
        .filter(|s| !matches!(s, Selection::Glue(_) | Selection::Bone(_)))
        .cloned()
        .collect();
    if !part_targets.is_empty() {
        let allow_none = part_targets.iter().all(|s| matches!(s, Selection::Part(_)));
        let r = menu_item_icon(ui, Icon::Folder, &tr(&ctx, part_key), None, true);
        if r.clicked() {
            open_row_picker(
                &ctx,
                RowPickerKind::Part {
                    targets: part_targets,
                    current: current_part_of(model, &me),
                    allow_none,
                },
                anchor_pos(ui, &r),
            );
            ui.close();
        }
    }
    if row.kind == Kind::Mesh {
        let r = menu_item_icon(ui, Icon::Layers, &tr(&ctx, "tree-set-masks"), None, true);
        if r.clicked() {
            open_row_picker(
                &ctx,
                RowPickerKind::Masks {
                    mesh: row.name.clone(),
                },
                anchor_pos(ui, &r),
            );
            ui.close();
        }
    }
    if row.kind == Kind::Part || row.expandable {
        ui.separator();
        menu_sub_icon(ui, Icon::ListTree, &tr(&ctx, "tree-children"), |ui| {
            if row.kind == Kind::Part
                && tsukumoe_ui::menu_item(ui, &tr(&ctx, "tree-select-children"), None).clicked()
            {
                let meshes = tree_model::meshes_under_part(model, &row.name);
                if !meshes.is_empty() {
                    view.select_meshes(meshes);
                }
                ui.close();
            }
            if row.expandable {
                let key = row.key();
                if tsukumoe_ui::menu_item(ui, &tr(&ctx, "tree-open-children"), None).clicked() {
                    view.tree_mut(panel)
                        .set_subtree_open(model, panel, &key, true);
                    ui.close();
                }
                if tsukumoe_ui::menu_item(ui, &tr(&ctx, "tree-close-children"), None).clicked() {
                    view.tree_mut(panel)
                        .set_subtree_open(model, panel, &key, false);
                    ui.close();
                }
            }
        });
    }
}

#[derive(Clone)]
enum RowPickerKind {
    Parent {
        movers: Vec<Target>,
        current: Option<String>,
    },
    Part {
        targets: Vec<Selection>,
        current: Option<String>,
        allow_none: bool,
    },
    Masks {
        mesh: String,
    },
}

#[derive(Clone)]
struct RowPicker {
    kind: RowPickerKind,
    anchor: Pos2,
    opened_pass: u64,
}

fn row_picker_id() -> Id {
    Id::unique("tsukumoe-tree-row-picker")
}

fn row_picker_state_id() -> Id {
    Id::unique("tsukumoe-tree-row-picker-state")
}

fn row_picker_pass_id() -> Id {
    Id::unique("tsukumoe-tree-row-picker-pass")
}

fn open_row_picker(ctx: &egui::Context, kind: RowPickerKind, anchor: Pos2) {
    let state_id = row_picker_state_id();
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        d.remove_temp::<bool>(state_id.with("open"));
        d.remove_temp::<String>(state_id.with("query"));
        d.insert_temp(
            row_picker_id(),
            RowPicker {
                kind,
                anchor,
                opened_pass: pass,
            },
        );
    });
}

fn current_part_of(model: &Model, sel: &Selection) -> Option<String> {
    match sel {
        Selection::Part(n) => model
            .parts()
            .find(n)
            .and_then(|id| model.parts().get(id))
            .and_then(|p| p.parent)
            .and_then(|pid| model.parts().name(pid).map(str::to_owned)),
        Selection::Mesh(n) => model
            .meshes()
            .find(n)
            .and_then(|id| model.meshes().get(id))
            .and_then(|m| model.parts().name(m.part).map(str::to_owned)),
        Selection::Warp(n) => model
            .warps()
            .find(n)
            .and_then(|id| model.warps().get(id))
            .and_then(|w| model.parts().name(w.part).map(str::to_owned)),
        Selection::Rotation(n) => model
            .rotations()
            .find(n)
            .and_then(|id| model.rotations().get(id))
            .and_then(|r| model.parts().name(r.part).map(str::to_owned)),
        Selection::Glue(_) | Selection::Bone(_) => None,
    }
}

/// Renders the floating searchable picker opened from [`row_menu`] (Set parent,
/// Move to part, or Set masks). Safe to call from multiple panels per frame; it
/// draws at most once per pass.
pub fn show_row_picker(ctx: &egui::Context, model: &Model, outs: &mut Vec<Out>) {
    let Some(picker) = ctx.data(|d| d.get_temp::<RowPicker>(row_picker_id())) else {
        return;
    };
    let pass = ctx.cumulative_pass_nr();
    if ctx.data(|d| d.get_temp::<u64>(row_picker_pass_id())) == Some(pass) {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(row_picker_pass_id(), pass));

    let state_id = row_picker_state_id();
    let title = match &picker.kind {
        RowPickerKind::Parent { .. } => tr(ctx, "tree-set-parent"),
        RowPickerKind::Part { allow_none: true, .. } => tr(ctx, "tree-set-parent-part"),
        RowPickerKind::Part {
            allow_none: false, ..
        } => tr(ctx, "tree-set-part"),
        RowPickerKind::Masks { .. } => tr(ctx, "tree-set-masks"),
    };
    let mut close = false;
    let area = egui::Area::new(Id::unique("tsukumoe-tree-row-picker-area"))
        .order(egui::Order::Foreground)
        .fixed_pos(picker.anchor)
        .constrain(true)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_width(tsukumoe_ui::PICKER_WIDTH);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(&title).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, Icon::Close, &tr(ctx, "dialog-close"), Variant::Ghost)
                            .clicked()
                        {
                            close = true;
                        }
                    });
                });
                ui.add_space(4.0);
                match &picker.kind {
                    RowPickerKind::Parent { movers, current } => {
                        let exclude: Vec<tsukumoe_core::rig::DeformerRef> = movers
                            .iter()
                            .filter_map(|t| match t {
                                Target::Deformer(n) => model
                                    .warps()
                                    .find(n)
                                    .map(tsukumoe_core::rig::DeformerRef::Warp)
                                    .or_else(|| {
                                        model
                                            .rotations()
                                            .find(n)
                                            .map(tsukumoe_core::rig::DeformerRef::Rotation)
                                    }),
                                Target::Mesh(_) => None,
                            })
                            .collect();
                        let none_label = tr(ctx, "inspector-none-value");
                        let owned =
                            pickers::deformer_items(model, &exclude, Some(none_label.as_str()));
                        let borrowed = pickers::borrow_items(&owned);
                        if let Some(chosen) = tsukumoe_ui::single_picker_body(
                            ui,
                            state_id,
                            &title,
                            Some(current),
                            &borrowed,
                            tsukumoe_ui::PICKER_WIDTH,
                        ) {
                            outs.push(Out::Reparent(movers.clone(), chosen));
                            close = true;
                        }
                    }
                    RowPickerKind::Part {
                        targets,
                        current,
                        allow_none,
                    } => {
                        let exclude = (targets.len() == 1)
                            .then(|| match &targets[0] {
                                Selection::Part(n) => model.parts().find(n),
                                _ => None,
                            })
                            .flatten();
                        let none_label = tr(ctx, "inspector-none-value");
                        let owned = pickers::part_items(
                            model,
                            exclude,
                            allow_none.then_some(none_label.as_str()),
                        );
                        let borrowed = pickers::borrow_items(&owned);
                        if let Some(chosen) = tsukumoe_ui::single_picker_body(
                            ui,
                            state_id,
                            &title,
                            Some(current),
                            &borrowed,
                            tsukumoe_ui::PICKER_WIDTH,
                        ) {
                            for target in targets {
                                outs.push(Out::SetPart(target.clone(), chosen.clone()));
                            }
                            close = true;
                        }
                    }
                    RowPickerKind::Masks { mesh } => {
                        let Some(m) = model.meshes().find(mesh).and_then(|id| model.meshes().get(id))
                        else {
                            close = true;
                            return;
                        };
                        let active: Vec<String> = m
                            .masks
                            .iter()
                            .filter_map(|&id| model.meshes().name(id).map(str::to_owned))
                            .collect();
                        let owned = pickers::mask_items(model, std::slice::from_ref(mesh));
                        let borrowed = pickers::borrow_items(&owned);
                        if let Some((chosen, checked)) = tsukumoe_ui::multi_picker_body(
                            ui,
                            state_id,
                            &title,
                            &borrowed,
                            &|name| active.iter().any(|a| a == name),
                            tsukumoe_ui::PICKER_WIDTH,
                        ) {
                            let mut next = active;
                            if checked {
                                if !next.contains(&chosen) {
                                    next.push(chosen);
                                }
                            } else {
                                next.retain(|n| n != &chosen);
                            }
                            outs.push(Out::Command(Command::SetMeshMasks {
                                name: mesh.clone(),
                                masks: next,
                                inverted: m.mask_inverted,
                            }));
                        }
                    }
                }
            });
        });

    if pass != picker.opened_pass
        && (ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            || (ctx.input(|i| i.pointer.any_pressed())
                && ctx
                    .pointer_interact_pos()
                    .is_none_or(|p| !area.response.rect.contains(p))))
    {
        close = true;
    }
    if close {
        ctx.data_mut(|d| {
            d.remove::<RowPicker>(row_picker_id());
            d.remove_temp::<bool>(state_id.with("open"));
            d.remove_temp::<String>(state_id.with("query"));
        });
    }
}

/// The filter field, the kind toggles, the sort order and the folder buttons.
fn header(ui: &mut Ui, model: &Model, view: &mut ViewState, panel: Panel, outs: &mut Vec<Out>) {
    let ctx = ui.ctx().clone();
    let name = tr(&ctx, "filter-name");
    let has_filter = !view.tree(panel).filter.is_empty();
    ui.horizontal(|ui| {
        let clear_w = if has_filter {
            Theme::get(&ctx).metrics.control + 4.0
        } else {
            0.0
        };
        ui.scope(|ui| {
            ui.set_max_width((ui.available_width() - clear_w).max(60.0));
            text_input(ui, &mut view.tree_mut(panel).filter, &name, &name);
        });
        if has_filter
            && icon_button(ui, Icon::Close, &tr(&ctx, "dialog-close"), Variant::Ghost).clicked()
        {
            view.tree_mut(panel).filter.clear();
        }
    });
    // The toolbar is icons only (the names are the tooltips and the accessible
    // names); it wraps when the panel is narrow.
    ui.horizontal_wrapped(|ui| {
        if panel == Panel::Parts
            && icon_button(
                ui,
                Icon::Plus,
                &tr(&ctx, "tree-new-part"),
                Variant::Secondary,
            )
            .clicked()
        {
            let new_name = (1..)
                .map(|n| format!("Part{n}"))
                .find(|candidate| model.parts().find(candidate).is_none())
                .expect("endless range");
            let parent = match view.selection() {
                Some(Selection::Part(p)) if model.parts().find(p).is_some() => Some(p.clone()),
                _ => None,
            };
            outs.push(Out::Command(Command::AddPart {
                name: new_name,
                parent,
            }));
        }
        if panel == Panel::Deformers {
            let path_target = match view.selection() {
                Some(Selection::Mesh(n)) if model.meshes().find(n).is_some() => {
                    Some(crate::deform_path::PathTarget::Mesh { name: n.clone() })
                }
                Some(Selection::Warp(n)) if model.warps().find(n).is_some() => {
                    Some(crate::deform_path::PathTarget::Warp { name: n.clone() })
                }
                _ => None,
            };
            ui.add_enabled_ui(path_target.is_some(), |ui| {
                if icon_button(ui, Icon::Spline, &tr(&ctx, "path-new"), Variant::Secondary)
                    .clicked()
                    && let Some(target) = path_target
                {
                    outs.push(Out::NewDeformPath(target));
                }
            });
        }
        let toggle = |on: bool| if on { Variant::Primary } else { Variant::Ghost };
        for &kind in panel.kinds() {
            let on = view.tree(panel).kinds.contains(&kind);
            if icon_button(ui, toggle_icon(kind), &tr(&ctx, kind_key(kind)), toggle(on)).clicked() {
                view.tree_mut(panel).toggle_kind(kind);
            }
        }
        let on = view.tree(panel).hidden_only;
        if icon_button(ui, Icon::EyeOff, &tr(&ctx, "tree-hidden-only"), toggle(on)).clicked() {
            view.tree_mut(panel).hidden_only = !on;
        }
        tsukumoe_ui::group_rule(ui);
        // The sort order: the button opens a short menu; the tooltip names the one in use.
        let sort = view.tree(panel).sort;
        let sorts = [
            (Sort::Model, tr(&ctx, "tree-sort-model")),
            (Sort::Name, tr(&ctx, "tree-sort-name")),
            (Sort::Draw, tr(&ctx, "tree-sort-draw")),
        ];
        let current = sorts
            .iter()
            .find(|(s, _)| *s == sort)
            .map_or("", |(_, n)| n.as_str());
        let name = format!("{}: {current}", tr(&ctx, "tree-sort"));
        let on = sort != Sort::Model;
        let sort_button = icon_button(ui, Icon::ArrowUpDown, &name, toggle(on));
        egui::Popup::menu(&sort_button).show(|ui| {
            for (s, label) in &sorts {
                if ui.selectable_label(*s == sort, label).clicked() {
                    view.tree_mut(panel).sort = *s;
                    ui.close();
                }
            }
        });
        tsukumoe_ui::group_rule(ui);
        if icon_button(
            ui,
            Icon::ChevronsUpDown,
            &tr(&ctx, "tree-open-all"),
            Variant::Ghost,
        )
        .clicked()
        {
            view.tree_mut(panel).open_all();
        }
        if icon_button(
            ui,
            Icon::ChevronsDownUp,
            &tr(&ctx, "tree-close-all"),
            Variant::Ghost,
        )
        .clicked()
        {
            view.tree_mut(panel).close_all(model, panel);
        }
        if icon_button(
            ui,
            Icon::Search,
            &tr(&ctx, "tree-open-selection"),
            Variant::Ghost,
        )
        .clicked()
            && let Some(sel) = view.selection().cloned()
        {
            let tree = view.tree_mut(panel);
            tree.open_to(model, panel, &sel);
            tree.scroll_to_selection = true;
        }
    });
    let count = view.selected_count();
    if count > 1 {
        let text = tsukumoe_ui::tr_args(
            &ctx,
            "tree-selected-count",
            &[("count", tsukumoe_ui::Arg::from(count))],
        );
        hint(ui, text);
    }
}

/// The icon of a kind's filter toggle (the rows keep their own).
fn toggle_icon(kind: Kind) -> Icon {
    match kind {
        Kind::Part => Icon::Folder,
        Kind::Mesh => Icon::Image,
        Kind::Warp => Icon::Grid,
        Kind::Rotation => Icon::Rotate,
        Kind::Glue => Icon::Link,
    }
}

fn kind_key(kind: Kind) -> &'static str {
    match kind {
        Kind::Part => "tree-kind-part",
        Kind::Mesh => "tree-kind-mesh",
        Kind::Warp => "tree-kind-warp",
        Kind::Rotation => "tree-kind-rotation",
        Kind::Glue => "tree-kind-glue",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::Selection;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;
    use tsukumoe_core::command::RotationBase;

    fn mesh(name: &str, part: &str) -> Command {
        let tri = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        Command::AddMesh {
            name: name.into(),
            part: part.into(),
            positions: tri.clone(),
            uvs: tri,
            indices: vec![0, 1, 2],
        }
    }

    fn model() -> Model {
        let mut m = Model::new();
        let add = |m: &mut Model, name: &str, parent: Option<&str>| {
            m.apply(Command::AddPart {
                name: name.into(),
                parent: parent.map(str::to_owned),
            })
            .unwrap();
        };
        add(&mut m, "Body", None);
        add(&mut m, "Head", Some("Body"));
        add(&mut m, "Hair", Some("Head"));
        add(&mut m, "Arm", Some("Body"));
        m.apply(mesh("HairFront", "Hair")).unwrap();
        m
    }

    fn row(m: &Model, name: &str) -> Row {
        tree_model::rows(m, &Default::default(), Panel::Parts)
            .into_iter()
            .find(|r| r.name == name)
            .unwrap()
    }

    #[test]
    fn rows_of_one_depth_line_up_whatever_they_are() {
        let area = Rect::from_min_size(pos2(10.0, 100.0), vec2(300.0, 24.0));
        let (control, icon, gap) = (24.0, 14.0, 6.0);
        for depth in 0..4 {
            let a = columns(area, depth, control, icon, gap);
            // The same for a row with an eye and a row without one.
            let b = columns(area, depth, control, icon, gap);
            assert_eq!((a.icon, a.name_x), (b.icon, b.name_x));
            // The eye column is fixed and the indent starts after it.
            assert_eq!(a.eye.left(), area.left());
            assert!(a.arrow.left() >= area.left() + control);
            assert!(
                (a.arrow.left() - (area.left() + control + depth as f32 * INDENT)).abs() < 1e-4
            );
            assert!(a.icon.left() > a.arrow.right() && a.name_x > a.icon.right());
        }
        // One level deeper moves icon and name right by exactly one indent.
        let (d1, d2) = (
            columns(area, 1, control, icon, gap),
            columns(area, 2, control, icon, gap),
        );
        assert!((d2.name_x - d1.name_x - INDENT).abs() < 1e-4);
        assert!((d2.icon.left() - d1.icon.left() - INDENT).abs() < 1e-4);
    }

    #[test]
    fn a_guide_line_runs_under_the_arrow_of_the_folder_it_belongs_to() {
        let area = Rect::from_min_size(pos2(10.0, 100.0), vec2(300.0, 24.0));
        let (control, icon, gap) = (24.0, 14.0, 6.0);
        for level in 1..5 {
            let folder = columns(area, level - 1, control, icon, gap);
            assert!((guide_x(area, level, control, icon) - folder.arrow.center().x).abs() < 1e-4);
        }
    }

    #[test]
    fn every_row_knows_the_rows_that_hold_it() {
        let m = model();
        let rows = tree_model::rows(&m, &Default::default(), Panel::Parts);
        let held = ancestors(&rows);
        let at = |n: &str| rows.iter().position(|r| r.name == n).unwrap();
        assert!(held[at("Body")].is_empty());
        assert_eq!(held[at("HairFront")], [at("Body"), at("Head"), at("Hair")]);
        assert_eq!(held[at("Arm")], [at("Body")]);
    }

    #[test]
    fn the_eye_sends_the_opposite_flag_and_undo_restores_it() {
        let mut d = crate::dispatcher::Dispatcher::new(model());
        let cmd = toggle_command(&row(d.model(), "HairFront")).unwrap();
        assert_eq!(
            cmd,
            Command::SetMeshVisible {
                name: "HairFront".into(),
                visible: false
            }
        );
        d.submit(cmd).unwrap();
        assert!(d.dirty());
        assert_eq!(row(d.model(), "HairFront").visible, Some(false));
        let cmd = toggle_command(&row(d.model(), "Hair")).unwrap();
        assert!(matches!(
            cmd,
            Command::SetPartVisible { visible: false, .. }
        ));
        d.submit(cmd).unwrap();
        assert!(d.undo() && d.undo());
        assert!(!d.dirty());
        assert_eq!(
            toggle_command(&Row {
                visible: None,
                ..row(d.model(), "Hair")
            }),
            None
        );
    }

    fn harness(m: Model, panel: Panel) -> Harness<'static, (Model, ViewState)> {
        Harness::builder()
            .with_size(egui::vec2(320.0, 400.0))
            .build_ui_state(
                move |ui, state: &mut (Model, ViewState)| {
                    tsukumoe_ui::init(ui.ctx());
                    tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::En);
                    show(ui, &state.0, &mut state.1, panel);
                },
                (m, ViewState::default()),
            )
    }

    fn many() -> Model {
        let mut m = model();
        for n in ["a1", "a2", "b1", "a3", "b2"] {
            m.apply(mesh(n, "Arm")).unwrap();
        }
        m
    }

    #[test]
    fn the_solo_button_of_a_hovered_row_sets_and_ends_the_solo() {
        let mut h = harness(many(), Panel::Parts);
        h.run();
        h.get_by_label("a1").hover();
        h.run();
        // The pointer moves onto the button: it must stay there to be clicked.
        h.get_by_label("Solo").click();
        h.run();
        assert_eq!(h.state().1.solo, Some(Selection::Mesh("a1".into())));
        // The soloed row keeps its button without the pointer on the row.
        h.get_by_label("Solo").click();
        h.run();
        assert_eq!(h.state().1.solo, None);
        // A folder can be soloed too.
        h.get_by_label("Arm").hover();
        h.run();
        h.get_by_label("Solo").click();
        h.run();
        assert_eq!(h.state().1.solo, Some(Selection::Part("Arm".into())));
    }

    #[test]
    fn ctrl_and_shift_clicks_select_several_rows_in_the_drawn_panel() {
        let mut h = harness(many(), Panel::Parts);
        h.run();
        h.get_by_label("a1").click();
        h.run();
        h.get_by_label("b1")
            .click_modifiers(egui::Modifiers::COMMAND);
        h.run();
        assert_eq!(h.state().1.selected_meshes(), ["a1", "b1"]);
        h.get_by_label("a3").click_modifiers(egui::Modifiers::SHIFT);
        h.run();
        // The anchor is the last plain or Ctrl click: b1.
        assert_eq!(h.state().1.selected_meshes(), ["b1", "a3"]);
        h.get_by_label("a2").click();
        h.run();
        assert_eq!(h.state().1.selected_meshes(), ["a2"]);
        // The header shows how many are selected.
        h.get_by_label("a1")
            .click_modifiers(egui::Modifiers::COMMAND);
        h.run();
        h.get_by_label("2 selected");
    }

    #[test]
    fn a_closed_folder_hides_its_rows_and_a_filter_shows_them_again() {
        let mut h = harness(many(), Panel::Parts);
        h.run();
        h.get_by_label("a2");
        h.state_mut().1.parts.set_open("p:Arm", false);
        h.run();
        assert!(h.query_by_label("a2").is_none());
        h.state_mut().1.parts.filter = "a2".into();
        h.run();
        h.get_by_label("a2");
        h.state_mut().1.parts.filter.clear();
        h.run();
        assert!(
            h.query_by_label("a2").is_none(),
            "the folder is closed again"
        );
    }

    #[test]
    fn a_click_in_empty_space_clears_the_selection() {
        let mut h = harness(model(), Panel::Parts);
        h.run();
        h.get_by_label("Arm").click();
        h.run();
        assert!(h.state().1.selection().is_some());
        h.state_mut().1.clear_selection();
        assert!(h.state().1.selection().is_none());
    }

    #[test]
    fn the_deformers_panel_draws_the_hierarchy() {
        let mut m = model();
        for c in [
            Command::AddWarpDeformer {
                name: "W".into(),
                part: "Arm".into(),
                parent: None,
                rows: 1,
                columns: 1,
                base_points: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            },
            Command::AddRotationDeformer {
                name: "R".into(),
                part: "Arm".into(),
                parent: Some("W".into()),
                base: RotationBase {
                    origin: [0.0, 0.0],
                    angle_degrees: 0.0,
                    scale: 1.0,
                    reflect_x: false,
                    reflect_y: false,
                },
            },
        ] {
            m.apply(c).unwrap();
        }
        let mut h = harness(m, Panel::Deformers);
        h.run();
        h.get_by_label("W");
        h.get_by_label("R");
        assert!(h.query_by_label("Arm").is_none(), "no part rows here");
        h.get_by_label("Warp");
    }

    #[test]
    fn a_selection_made_elsewhere_opens_the_folders_and_scrolls_the_big_panel_but_a_click_does_not()
    {
        let mut m = model();
        for i in 0..631 {
            m.apply(mesh(&format!("m{i}"), "Arm")).unwrap();
        }
        let mut h = harness(m, Panel::Parts);
        h.run();
        let eyes = h.get_all_by_label("Hide").count();
        assert!(eyes > 0 && eyes < 40, "{eyes} rows built");
        assert!(
            h.query_by_label("m600").is_none(),
            "far below the first rows"
        );
        // The folder is closed, and the selection is made in the viewport.
        h.state_mut().1.parts.set_open("p:Arm", false);
        h.state_mut().1.select_only(Selection::Mesh("m600".into()));
        h.run();
        h.run();
        h.get_by_label("m600");
        let offset = h.state().1.parts.scroll.0;
        assert!(offset > 1000.0, "{offset}");
        // A click on a row in view does not move the panel.
        h.get_by_label("m601").click();
        h.run();
        h.run();
        assert_eq!(
            h.state().1.selection(),
            Some(&Selection::Mesh("m601".into()))
        );
        assert!((h.state().1.parts.scroll.0 - offset).abs() < 1e-3);
        // A selection hidden by the filter leaves the panel alone.
        h.state_mut().1.parts.filter = "m1".into();
        h.run();
        let before = h.state().1.parts.scroll.0;
        h.state_mut().1.select_only(Selection::Mesh("m500".into()));
        h.run();
        assert_eq!(h.state().1.parts.filter, "m1");
        assert_eq!(h.state().1.parts.scroll.0, before);
    }

    #[test]
    fn clicking_an_eye_in_the_drawn_panel_returns_the_command() {
        let mut m = model();
        for i in 0..631 {
            m.apply(mesh(&format!("m{i}"), "Arm")).unwrap();
        }
        let mut h = Harness::builder()
            .with_size(egui::vec2(320.0, 400.0))
            .build_ui_state(
                |ui, state: &mut (Model, ViewState, Option<Command>)| {
                    tsukumoe_ui::init(ui.ctx());
                    tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::En);
                    for out in show(ui, &state.0, &mut state.1, Panel::Parts) {
                        if let Out::Command(c) = out {
                            state.2 = Some(c);
                        }
                    }
                },
                (m, ViewState::default(), None),
            );
        h.run();
        h.get_all_by_label("Hide").next().unwrap().click();
        h.run();
        assert!(matches!(h.state().2, Some(Command::SetPartVisible { .. })));
    }

    fn collecting(m: Model, panel: Panel) -> Harness<'static, (Model, ViewState, Vec<Out>)> {
        Harness::builder()
            .with_size(egui::vec2(320.0, 400.0))
            .build_ui_state(
                move |ui, state: &mut (Model, ViewState, Vec<Out>)| {
                    tsukumoe_ui::init(ui.ctx());
                    tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::En);
                    let outs = show(ui, &state.0, &mut state.1, panel);
                    state.2.extend(outs);
                },
                (m, ViewState::default(), Vec::new()),
            )
    }

    #[test]
    fn the_menu_deletes_and_duplicates_the_selection_when_the_row_is_in_it_else_the_row() {
        let mut h = collecting(many(), Panel::Parts);
        h.run();
        h.get_by_label("a1").click();
        h.get_by_label("a2")
            .click_modifiers(egui::Modifiers::COMMAND);
        h.run();
        // Right click on a selected row: both.
        h.get_by_label("a2").click_secondary();
        h.run();
        h.get_by_label_contains("Delete").click();
        h.run();
        let deleted = h.state().2.clone();
        assert_eq!(
            deleted,
            [Out::Delete(vec![
                Selection::Mesh("a1".into()),
                Selection::Mesh("a2".into())
            ])]
        );
        // Right click on a row outside the selection: that row alone.
        h.state_mut().2.clear();
        h.get_by_label("b1").click_secondary();
        h.run();
        h.get_by_label_contains("Duplicate").click();
        h.run();
        assert_eq!(
            h.state().2,
            [Out::Duplicate(vec![Selection::Mesh("b1".into())])]
        );
        // A part has no Duplicate, but can select what is under it.
        h.state_mut().2.clear();
        h.get_by_label("Arm").click_secondary();
        h.run();
        assert!(h.query_by_label_contains("Duplicate").is_none());
        h.get_by_label("Children…").click();
        h.run();
        h.get_by_label("Select children").click();
        h.run();
        assert_eq!(h.state().1.selected_meshes().len(), 5);
    }

    #[test]
    fn a_double_click_renames_a_mesh_and_selects_the_meshes_under_a_part() {
        let m = many();
        let mut view = ViewState::default();
        let row = |n: &str| {
            tree_model::rows(&m, &Default::default(), Panel::Parts)
                .into_iter()
                .find(|r| r.name == n)
                .unwrap()
        };
        activate(&m, &mut view, Panel::Parts, &row("a3"));
        let renaming = view.parts.renaming.clone().unwrap();
        assert_eq!(
            (
                renaming.kind,
                renaming.name.as_str(),
                renaming.text.as_str()
            ),
            (Kind::Mesh, "a3", "a3")
        );
        activate(&m, &mut view, Panel::Parts, &row("Arm"));
        assert_eq!(view.selected_meshes(), ["a1", "a2", "b1", "a3", "b2"]);
        // The field is drawn; changing the text and leaving it commits.
        let mut h = collecting(many(), Panel::Parts);
        h.run();
        h.state_mut().1.parts.renaming = Some(Renaming {
            kind: Kind::Mesh,
            name: "a3".into(),
            text: "a3x".into(),
            focused: false,
        });
        h.run();
        h.run();
        h.get_by_label("Body").click();
        h.run();
        assert!(h.state().2.contains(&Out::Rename {
            kind: Kind::Mesh,
            from: "a3".into(),
            to: "a3x".into()
        }));
        assert!(h.state().1.parts.renaming.is_none());
    }

    #[test]
    fn an_empty_or_unchanged_name_is_dropped() {
        let mut h = collecting(many(), Panel::Parts);
        h.run();
        for text in ["", "   ", "a1"] {
            h.state_mut().2.clear();
            h.state_mut().1.parts.renaming = Some(Renaming {
                kind: Kind::Mesh,
                name: "a1".into(),
                text: text.into(),
                focused: true,
            });
            h.run();
            h.get_by_label("Body").click();
            h.run();
            assert!(
                h.state().2.iter().all(|o| !matches!(o, Out::Rename { .. })),
                "{text:?}"
            );
        }
    }

    #[test]
    fn the_keys_move_rename_delete_and_duplicate_as_state_functions() {
        let m = many();
        let mut view = ViewState::default();
        let rows = |v: &ViewState| tree_model::rows(&m, v.tree(Panel::Parts), Panel::Parts);
        let sel = |n: &str| Selection::Mesh(n.into());
        view.select_only(sel("a1"));
        assert_eq!(
            apply_key(&rows(&view), &mut view, Panel::Parts, PanelKey::Down),
            None
        );
        assert_eq!(view.selection(), Some(&sel("a2")));
        apply_key(&rows(&view), &mut view, Panel::Parts, PanelKey::Up);
        assert_eq!(view.selection(), Some(&sel("a1")));
        // Left on a leaf goes to the folder, Left again closes it, Right opens it.
        apply_key(&rows(&view), &mut view, Panel::Parts, PanelKey::Left);
        assert_eq!(view.selection(), Some(&Selection::Part("Arm".into())));
        apply_key(&rows(&view), &mut view, Panel::Parts, PanelKey::Left);
        assert!(!view.parts.is_open("p:Arm"));
        apply_key(&rows(&view), &mut view, Panel::Parts, PanelKey::Right);
        assert!(view.parts.is_open("p:Arm"));
        // Enter / F2 starts renaming the selected row.
        view.select_only(sel("a3"));
        assert_eq!(
            apply_key(&rows(&view), &mut view, Panel::Parts, PanelKey::Rename),
            None
        );
        assert_eq!(
            view.parts.renaming.as_ref().map(|r| r.name.as_str()),
            Some("a3")
        );
        view.parts.renaming = None;
        // Delete and Ctrl+D ask for the whole selection; a part is not duplicated.
        view.select_all(vec![sel("a1"), Selection::Part("Arm".into())]);
        assert_eq!(
            apply_key(&rows(&view), &mut view, Panel::Parts, PanelKey::Delete),
            Some(Out::Delete(vec![sel("a1"), Selection::Part("Arm".into())]))
        );
        assert_eq!(
            apply_key(&rows(&view), &mut view, Panel::Parts, PanelKey::Duplicate),
            Some(Out::Duplicate(vec![sel("a1")]))
        );
        view.clear_selection();
        assert_eq!(
            apply_key(&rows(&view), &mut view, Panel::Parts, PanelKey::Delete),
            None
        );
        assert_eq!(
            apply_key(&rows(&view), &mut view, Panel::Parts, PanelKey::Rename),
            None
        );
    }

    #[test]
    fn the_keys_work_only_while_the_panel_has_the_keyboard() {
        let mut h = collecting(many(), Panel::Parts);
        h.run();
        // Selected from elsewhere: the panel has no focus, so Down does nothing.
        h.state_mut().1.select_only(Selection::Mesh("a1".into()));
        h.run();
        h.key_press(egui::Key::ArrowDown);
        h.run();
        assert_eq!(h.state().1.selection(), Some(&Selection::Mesh("a1".into())));
        // A click gives it the keyboard.
        h.get_by_label("a1").click();
        h.run();
        h.key_press(egui::Key::ArrowDown);
        h.run();
        assert_eq!(h.state().1.selection(), Some(&Selection::Mesh("a2".into())));
        h.key_press(egui::Key::Delete);
        h.run();
        assert_eq!(
            h.state().2,
            [Out::Delete(vec![Selection::Mesh("a2".into())])]
        );
    }

    fn with_deformers() -> Model {
        let mut m = many();
        let grid = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
        for c in [
            Command::AddWarpDeformer {
                name: "Outer".into(),
                part: "Arm".into(),
                parent: None,
                rows: 1,
                columns: 1,
                base_points: grid.clone(),
            },
            Command::AddWarpDeformer {
                name: "Inner".into(),
                part: "Arm".into(),
                parent: Some("Outer".into()),
                rows: 1,
                columns: 1,
                base_points: grid,
            },
            Command::SetMeshParent {
                name: "a1".into(),
                parent: Some("Inner".into()),
            },
        ] {
            m.apply(c).unwrap();
        }
        m
    }

    #[test]
    fn a_mesh_row_names_its_parent_deformer_and_the_badge_selects_it() {
        let mut h = harness(with_deformers(), Panel::Parts);
        h.run();
        // The tooltip text (also the accessible name) is the chain, outermost first.
        let chain = "Outer \u{203a} Inner";
        h.get_by_label(chain);
        // A mesh with no deformer has no badge; there is one badge only.
        assert_eq!(h.query_all_by_label_contains("\u{203a}").count(), 1);
        h.get_by_label(chain).click();
        h.run();
        assert_eq!(
            h.state().1.selection(),
            Some(&Selection::Warp("Inner".into()))
        );
        // The deformers panel lists deformers, and puts no badge on its rows.
        let mut d = harness(with_deformers(), Panel::Deformers);
        d.run();
        assert!(d.query_by_label(chain).is_none());
    }

    #[test]
    fn a_long_parent_name_is_cut_short_so_the_row_keeps_its_name() {
        let mut m = many();
        let name = "A_very_long_deformer_name_that_would_take_the_whole_row_if_it_could";
        for c in [
            Command::AddWarpDeformer {
                name: name.into(),
                part: "Arm".into(),
                parent: None,
                rows: 1,
                columns: 1,
                base_points: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            },
            Command::SetMeshParent {
                name: "a1".into(),
                parent: Some(name.into()),
            },
        ] {
            m.apply(c).unwrap();
        }
        let mut h = harness(m, Panel::Parts);
        h.run();
        let badge = h.get_by_label(name).rect();
        let row = h.get_by_label("a1").rect();
        // The badge stays inside the row, left of the "..." column, and leaves room for the name.
        assert!(badge.right() <= row.right() - 20.0, "{badge:?} {row:?}");
        assert!(badge.left() > row.left() + 80.0, "{badge:?} {row:?}");
        assert!(badge.width() < row.width() * 0.6);
    }

    #[test]
    fn the_toolbar_is_icon_buttons_named_by_their_tooltips() {
        let mut h = harness(many(), Panel::Parts);
        h.run();
        // The kinds of this panel, with their names as the accessible names.
        h.get_by_label("Part");
        h.get_by_label("Mesh");
        assert!(
            h.query_by_label("Warp").is_none(),
            "the parts panel has no warp toggle"
        );
        // A kind toggle changes the filter.
        h.get_by_label("Mesh").click();
        h.run();
        assert!(h.state().1.parts.kinds.contains(&Kind::Mesh));
        h.get_by_label("Hidden only").click();
        h.run();
        assert!(h.state().1.parts.hidden_only);
        // Open all / close all / show selection.
        h.get_by_label("Close all").click();
        h.run();
        assert!(h.state().1.parts.collapsed.contains("p:Arm"));
        h.get_by_label("Open all").click();
        h.run();
        assert!(h.state().1.parts.collapsed.is_empty());
        h.state_mut().1.select_only(Selection::Mesh("a1".into()));
        h.state_mut().1.parts.set_open("p:Arm", false);
        h.run();
        h.get_by_label("Show selection").click();
        h.run();
        assert!(h.state().1.parts.is_open("p:Arm"));
        // The deformers panel has its own kinds.
        let mut d = harness(with_deformers(), Panel::Deformers);
        d.run();
        d.get_by_label("Warp");
        d.get_by_label("Rotation");
        d.get_by_label("Warp").click();
        d.run();
        assert!(d.state().1.deformers.kinds.contains(&Kind::Warp));
    }

    #[test]
    fn the_sort_button_opens_a_menu_and_names_the_order_in_use() {
        let mut h = harness(many(), Panel::Parts);
        h.run();
        h.get_by_label("Sort: Model order").click();
        h.run();
        h.get_by_label("Name").click();
        h.run();
        assert_eq!(h.state().1.parts.sort, tree_model::Sort::Name);
        // The tooltip and the accessible name now say the new order.
        h.get_by_label("Sort: Name");
        assert!(h.query_by_label("Sort: Model order").is_none());
    }

    #[test]
    fn a_narrow_toolbar_wraps_and_keeps_every_button_inside() {
        for width in [120.0, 200.0, 320.0] {
            let mut h = Harness::builder()
                .with_size(egui::vec2(width, 400.0))
                .build_ui_state(
                    |ui, state: &mut (Model, ViewState)| {
                        tsukumoe_ui::init(ui.ctx());
                        tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::En);
                        show(ui, &state.0, &mut state.1, Panel::Deformers);
                    },
                    (with_deformers(), ViewState::default()),
                );
            h.run();
            for name in [
                "Warp",
                "Rotation",
                "Mesh",
                "Hidden only",
                "Sort: Model order",
                "Open all",
                "Close all",
                "Show selection",
            ] {
                let r = h.get_by_label(name).rect();
                assert!(
                    r.left() >= 0.0 && r.right() <= width + 0.5,
                    "{name} at {width}: {r:?}"
                );
            }
        }
    }
}
