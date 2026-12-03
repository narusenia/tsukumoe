// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use std::time::Duration;

use egui::{Align2, Area, Context, Frame, Id, Margin, Order, Response, RichText, Stroke, Ui, vec2};

use crate::icons::Icon;
use crate::lang::tr;
use crate::theme::Theme;

use super::button::{Variant, icon_button};
use super::display::Tone;

/// How long a standard toast stays, in seconds.
const TOAST_SECONDS: f64 = 4.0;
/// Error toasts stay longer so multi-line diagnostics can be read.
const ERROR_TOAST_SECONDS: f64 = 7.0;
/// Maximum simultaneous toasts shown on screen.
const MAX_TOASTS: usize = 4;

struct Toast {
    tone: Tone,
    text: String,
    until: f64,
}

/// Short messages stacked at the bottom right. Keep one in the app, `push`
/// to it, and call `show` once per frame.
#[derive(Default)]
pub struct Toasts {
    items: Vec<Toast>,
}

impl Toasts {
    pub fn push(&mut self, ctx: &Context, tone: Tone, text: impl Into<String>) {
        let now = ctx.input(|i| i.time);
        let duration = if tone == Tone::Error {
            ERROR_TOAST_SECONDS
        } else {
            TOAST_SECONDS
        };
        if self.items.len() >= MAX_TOASTS {
            if let Some(i) = self.items.iter().position(|t| t.tone != Tone::Error) {
                self.items.remove(i);
            } else {
                self.items.remove(0);
            }
        }
        self.items.push(Toast {
            tone,
            text: text.into(),
            until: now + duration,
        });
        ctx.request_repaint();
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Drops the toasts whose time is up at `now` (seconds).
    fn expire(&mut self, now: f64) {
        self.items.retain(|t| t.until > now);
    }

    pub fn show(&mut self, ctx: &Context) {
        let now = ctx.input(|i| i.time);
        let dt = f64::from(ctx.input(|i| i.stable_dt));
        self.expire(now);
        if self.items.is_empty() {
            return;
        }
        let t = Theme::get(ctx);
        let mut dismiss = None;
        let area = Area::new(Id::unique("tsukumoe-ui-toasts"))
            .order(Order::Tooltip)
            .anchor(
                Align2::RIGHT_BOTTOM,
                vec2(-t.metrics.pad, -(t.metrics.pad + 28.0)),
            )
            .show(ctx, |ui| {
                ui.set_max_width(360.0);
                ui.spacing_mut().item_spacing.y = t.metrics.gap;
                for (idx, toast) in self.items.iter().enumerate() {
                    let color = toast.tone.color(&t);
                    Frame::new()
                        .fill(t.colors.surface_raised)
                        .stroke(Stroke::new(
                            1.0,
                            if toast.tone == Tone::Error {
                                t.colors.error
                            } else {
                                t.colors.border
                            },
                        ))
                        .corner_radius(t.metrics.radius)
                        .inner_margin(Margin::symmetric(t.metrics.pad as i8, 6))
                        .show(ui, |ui| {
                            let text_max =
                                (360.0 - t.metrics.pad * 2.0 - t.metrics.icon - t.metrics.control - t.metrics.gap * 3.0)
                                    .max(120.0);
                            ui.horizontal_top(|ui| {
                                ui.add(toast.tone.icon().image(color, t.metrics.icon));
                                ui.scope(|ui| {
                                    ui.set_max_width(text_max);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&toast.text).color(t.colors.text),
                                        )
                                        .wrap(),
                                    );
                                });
                                if icon_button(
                                    ui,
                                    Icon::Close,
                                    &tr(ctx, "dialog-close"),
                                    Variant::Ghost,
                                )
                                .clicked()
                                {
                                    dismiss = Some(idx);
                                }
                            });
                        });
                }
            });
        // Pause expiry while the pointer hovers over the toast stack.
        if area.response.hovered() {
            for toast in &mut self.items {
                toast.until += dt;
            }
        }
        if let Some(i) = dismiss {
            self.items.remove(i);
        }
        if !self.items.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }
}

/// The content width of [`dialog`], in points.
pub const DIALOG_WIDTH: f32 = 480.0;

/// A modal dialog with a title and a close button. It shows while `*open`;
/// closing it (the button, Escape, a click outside) sets `*open = false`.
pub fn dialog<R>(
    ctx: &Context,
    id: impl std::hash::Hash + std::fmt::Debug,
    title: &str,
    open: &mut bool,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> Option<R> {
    dialog_sized(ctx, id, title, DIALOG_WIDTH, open, add_contents)
}

/// [`dialog`] with a given content width. The width is fixed: an auto-sized
/// window whose fields fill the available width would otherwise grow by its
/// margins on every frame.
pub fn dialog_sized<R>(
    ctx: &Context,
    id: impl std::hash::Hash + std::fmt::Debug,
    title: &str,
    width: f32,
    open: &mut bool,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> Option<R> {
    if !*open {
        return None;
    }
    let t = Theme::get(ctx);
    let frame = Frame::new()
        .fill(t.colors.surface_raised)
        .stroke(Stroke::new(1.0, t.colors.border))
        .corner_radius(t.metrics.radius + 2.0)
        .inner_margin(Margin::same(t.metrics.pad as i8 + 4));
    let width = width.min((ctx.content_rect().width() - 48.0).max(240.0));
    let mut close = false;
    let modal = egui::Modal::new(Id::unique(id))
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_width(width);
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).heading().color(t.colors.text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if icon_button(ui, Icon::Close, &tr(ctx, "dialog-close"), Variant::Ghost)
                        .clicked()
                    {
                        close = true;
                    }
                });
            });
            ui.add_space(t.metrics.gap);
            add_contents(ui)
        });
    if close || modal.should_close() {
        *open = false;
    }
    Some(modal.inner)
}

/// Applies flat full-width menu row styling inside a local scope.
fn menu_row_scope<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.scope(|ui| {
        let v = ui.visuals_mut();
        v.widgets.inactive.weak_bg_fill = egui::Color32::TRANSPARENT;
        v.widgets.inactive.bg_fill = egui::Color32::TRANSPARENT;
        v.widgets.inactive.bg_stroke = Stroke::NONE;
        v.widgets.hovered.bg_stroke = Stroke::NONE;
        v.widgets.active.bg_stroke = Stroke::NONE;
        add(ui)
    })
    .inner
}

/// A menu entry with an optional shortcut text on the right. Use inside
/// `ui.menu_button`, a context menu or a popup.
pub fn menu_item(ui: &mut Ui, text: &str, shortcut: Option<&str>) -> Response {
    let mut button = egui::Button::new(text)
        .min_size(vec2(160.0, Theme::get(ui.ctx()).metrics.control))
        .frame_when_inactive(false);
    if let Some(shortcut) = shortcut {
        button = button.shortcut_text(shortcut);
    }
    menu_row_scope(ui, |ui| ui.add(button))
}

/// [`menu_item`] with an icon before the text, in the text color; `None` keeps the
/// room of one so the labels of a menu line up. `enabled` false greys it out and
/// it does not click.
pub fn menu_item_icon(
    ui: &mut Ui,
    icon: impl Into<Option<crate::icons::Icon>>,
    text: &str,
    shortcut: Option<&str>,
    enabled: bool,
) -> Response {
    let t = Theme::get(ui.ctx());
    let mut button = egui::Button::image_and_text(menu_icon(ui, icon.into(), enabled), text)
        .min_size(vec2(160.0, t.metrics.control))
        .frame_when_inactive(false);
    if let Some(shortcut) = shortcut {
        button = button.shortcut_text(shortcut);
    }
    menu_row_scope(ui, |ui| ui.add_enabled(enabled, button))
}

/// A sub-menu entry laid out like [`menu_item_icon`].
pub fn menu_sub_icon<R>(
    ui: &mut Ui,
    icon: impl Into<Option<crate::icons::Icon>>,
    text: &str,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<Option<R>> {
    use egui::containers::menu::SubMenuButton;
    let t = Theme::get(ui.ctx());
    let image = menu_icon(ui, icon.into(), true);
    let button = egui::Button::image_and_text(image, text)
        .right_text(SubMenuButton::arrow_atom(None))
        .min_size(vec2(160.0, t.metrics.control))
        .frame_when_inactive(false);
    let (response, inner) = menu_row_scope(ui, |ui| {
        SubMenuButton::from_button(button).ui(ui, add_contents)
    });
    egui::InnerResponse::new(inner.map(|i| i.inner), response)
}

/// A sub-menu that stays open when its own contents are clicked (a filter field, a
/// scroll bar); the entries close it themselves with `ui.close()`.
pub fn menu_sub_stay_open<R>(
    ui: &mut Ui,
    icon: impl Into<Option<crate::icons::Icon>>,
    text: &str,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> Option<R> {
    use egui::containers::menu::{MenuConfig, SubMenuButton};
    let t = Theme::get(ui.ctx());
    let image = menu_icon(ui, icon.into(), true);
    let button = egui::Button::image_and_text(image, text)
        .right_text(SubMenuButton::arrow_atom(None))
        .min_size(vec2(160.0, t.metrics.control))
        .frame_when_inactive(false);
    let config = MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    let (_, inner) = menu_row_scope(ui, |ui| {
        SubMenuButton::from_button(button)
            .config(config)
            .ui(ui, add_contents)
    });
    inner.map(|i| i.inner)
}

fn menu_icon(ui: &Ui, icon: Option<crate::icons::Icon>, enabled: bool) -> egui::Image<'static> {
    let t = Theme::get(ui.ctx());
    let color = match icon {
        None => egui::Color32::TRANSPARENT,
        Some(_) if enabled => ui.visuals().text_color(),
        Some(_) => ui.visuals().weak_text_color(),
    };
    icon.unwrap_or(crate::icons::Icon::Check)
        .image(color, t.metrics.icon)
}

/// A menu entry that is a choice: `checked` is `None` for an ordinary entry,
/// else a check mark (an empty space of the same width when false) comes first.
pub fn menu_item_checked(
    ui: &mut Ui,
    text: &str,
    shortcut: Option<&str>,
    checked: Option<bool>,
) -> Response {
    let Some(on) = checked else {
        return menu_item(ui, text, shortcut);
    };
    let t = Theme::get(ui.ctx());
    let color = if on {
        t.colors.accent
    } else {
        egui::Color32::TRANSPARENT
    };
    let image = crate::icons::Icon::Check.image(color, t.metrics.icon);
    let mut button = egui::Button::image_and_text(image, text)
        .min_size(vec2(160.0, t.metrics.control))
        .frame_when_inactive(false);
    if let Some(shortcut) = shortcut {
        button = button.shortcut_text(shortcut);
    }
    let response = menu_row_scope(ui, |ui| ui.add(button));
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::MenuItem, true, on, text));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toasts_expire_after_their_time() {
        let mut toasts = Toasts::default();
        for (text, until) in [("a", 1.0), ("b", 5.0)] {
            toasts.items.push(Toast {
                tone: Tone::Neutral,
                text: text.into(),
                until,
            });
        }
        toasts.expire(2.0);
        assert_eq!(toasts.items.len(), 1);
        assert_eq!(toasts.items[0].text, "b");
        toasts.expire(5.0);
        assert!(toasts.is_empty());
    }

    /// The content width of `frames` consecutive frames of a dialog with an
    /// input field (which fills the available width) and a header.
    fn dialog_widths(frames: usize) -> Vec<f32> {
        let ctx = Context::default();
        let mut text = String::from("path");
        let mut open = true;
        let mut widths = Vec::new();
        for _ in 0..frames {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1400.0, 900.0),
                )),
                ..Default::default()
            };
            let mut width = 0.0;
            let mut out = ctx.run_ui(input, |ui| {
                dialog(ui.ctx(), "growth", "Title", &mut open, |ui| {
                    crate::text_input(ui, &mut text, "path", "path");
                    width = ui.min_rect().width();
                });
            });
            out.textures_delta.clear();
            widths.push(width);
        }
        widths
    }

    #[test]
    fn a_dialog_does_not_grow_from_frame_to_frame() {
        let widths = dialog_widths(24);
        let settled = widths[4];
        for (i, w) in widths.iter().enumerate().skip(4) {
            assert!(
                (w - settled).abs() < 0.5,
                "frame {i}: width {w} differs from {settled} ({widths:?})"
            );
        }
        assert!(settled < 700.0, "dialog is {settled} points wide");
    }
}
