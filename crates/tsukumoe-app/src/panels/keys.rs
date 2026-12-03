// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The keys panel: the keys of the selected element on the focused parameter
//! (previous, next, add, remove, bind), and for an element with two or more
//! axes a pad that shows the key combinations of two axes as diamonds, where
//! a drag moves both sliders (like Live2D's two-dimensional parameter).
//! Mirror copy lives here too. All of it is view state or goes through `Out`.

use egui::{Pos2, Sense, Shape, Stroke, Ui, Vec2, pos2};
use tsukumoe_core::command::{Command, ElementRef};
use tsukumoe_core::model::Model;
use tsukumoe_ui::{Icon, Variant, button, hint, icon_button, text_input, tr};

use super::parameters::Out;
use crate::confirm::Kind;
use crate::mirror;
use crate::param_ops;
use crate::view::ViewState;

/// A drag snaps to a key diamond within this many points.
const PAD_SNAP: f32 = 9.0;
const PAD_INSET: f32 = 24.0;

/// Formats a pad axis tick cleanly without redundant trailing decimals.
fn format_tick(v: f32) -> String {
    if (v - v.round()).abs() < 1e-3 {
        let r = v.round();
        // Avoid "-0".
        if r == 0.0 {
            "0".to_owned()
        } else {
            format!("{r:.0}")
        }
    } else {
        let s = format!("{v:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

pub fn show(ui: &mut Ui, model: &Model, view: &mut ViewState) -> Vec<Out> {
    let mut outs = Vec::new();
    let selection = view.selected();
    let selection = selection.as_slice();
    let focus = view
        .param_focus
        .clone()
        .filter(|f| model.parameters().find(f).is_some());
    let Some(name) = focus else {
        hint(ui, tr(ui.ctx(), "keys-pick"));
        return outs;
    };
    let id = model.parameters().find(&name).expect("filtered above");
    let p = model.parameters().get(id).expect("found");
    let name = name.as_str();
    let ctx = ui.ctx().clone();
    let t = |k: &str| tr(&ctx, k);
    egui::ScrollArea::vertical()
        .id_salt("keys-scroll")
        .auto_shrink(false)
        .show(ui, |ui| {
            show_inner(ui, model, view, name, p, selection, &mut outs, &t);
        });
    outs
}

#[allow(clippy::too_many_arguments)]
fn show_inner(
    ui: &mut Ui,
    model: &Model,
    view: &mut ViewState,
    name: &str,
    p: &tsukumoe_core::elements::Parameter,
    selection: &[crate::view::Selection],
    outs: &mut Vec<Out>,
    t: &dyn Fn(&str) -> String,
) {
    tsukumoe_ui::section_header(ui, name);
    // Rename, range, repeat and delete of the parameter, where its keys are.
    tsukumoe_ui::collapsible(
        ui,
        ("keys-settings", name),
        &t("param-settings"),
        false,
        |ui| {
            super::parameters::settings_section(ui, model, name, p, outs);
        },
    );
    // The keys of the selected element.
    let value = view.param(name, p);
    let primary = param_ops::primary(model, name, selection);
    let primary_element = primary.as_ref().map(|(e, _)| e.clone());
    let keys = primary.map(|(_, k)| k);
    let range = p.max - p.min;
    let on_key = keys
        .as_deref()
        .is_some_and(|k| param_ops::on_key(k, value, range).is_some());
    let has_keys = keys.is_some();
    ui.horizontal(|ui| {
        if button(ui, &t("param-bind"), Variant::Secondary).clicked() {
            outs.push(match param_ops::bind(model, name, selection) {
                Ok(op) => Out::Op(op),
                Err(e) => Out::Error(e.key()),
            });
        }
        ui.add_enabled_ui(has_keys, |ui| {
            if button(ui, &t("param-unbind"), Variant::Secondary).clicked() {
                outs.push(match param_ops::unbind(model, name, selection) {
                    Ok(op) => Out::Confirm(Kind::Unbind, name.to_owned(), op),
                    Err(e) => Out::Error(e.key()),
                });
            }
        });
    });
    ui.horizontal(|ui| {
        let step = |dir: i32, view: &mut ViewState| {
            if let Some(k) = keys
                .as_deref()
                .and_then(|k| param_ops::neighbour(k, value, range, dir))
            {
                view.set_param(name, p, k);
            }
        };
        ui.add_enabled_ui(has_keys, |ui| {
            if icon_button(ui, Icon::ChevronLeft, &t("param-key-prev"), Variant::Ghost).clicked() {
                step(-1, view);
            }
            if icon_button(ui, Icon::ChevronRight, &t("param-key-next"), Variant::Ghost).clicked() {
                step(1, view);
            }
        });
        tsukumoe_ui::group_rule(ui);
        ui.add_enabled_ui(has_keys && !on_key, |ui| {
            if icon_button(ui, Icon::Plus, &t("param-key-add"), Variant::Secondary).clicked() {
                outs.push(match param_ops::add_key(model, name, value, selection) {
                    Ok(op) => Out::Op(op),
                    Err(e) => Out::Error(e.key()),
                });
            }
        });
        ui.add_enabled_ui(on_key, |ui| {
            if icon_button(ui, Icon::Minus, &t("param-key-remove"), Variant::Ghost).clicked() {
                outs.push(match param_ops::remove_key(model, name, value, selection) {
                    Ok(op) => Out::Confirm(Kind::Key, name.to_owned(), op),
                    Err(e) => Out::Error(e.key()),
                });
            }
        });
    });
    if let Some(keys) = &keys {
        let on = param_ops::on_key(keys, value, range).is_some();
        let text = keys
            .iter()
            .map(|k| format!("{k:.2}"))
            .collect::<Vec<_>>()
            .join("  ");
        hint(ui, format!("{}{}", if on { "\u{25c6} " } else { "" }, text));
        if let Some(element) = primary_element.as_ref() {
            ui.horizontal(|ui| {
                let mut set_keys = |list: Vec<f32>| {
                    outs.push(Out::Op((
                        Command::SetParameterKeys {
                            parameter: name.to_owned(),
                            element: element.clone(),
                            keys: list,
                        },
                        format!("set_parameter_keys: {name}"),
                    )));
                };
                if button(ui, &t("keys-preset-2"), Variant::Ghost).clicked() {
                    set_keys(vec![p.min, p.max]);
                }
                if button(ui, &t("keys-preset-3"), Variant::Ghost).clicked() {
                    let mut list = vec![p.min, p.default, p.max];
                    list.sort_by(f32::total_cmp);
                    list.dedup_by(|a, b| (*a - *b).abs() <= 1e-6);
                    set_keys(list);
                }
            });
            // Direct comma-separated key list editor (detaches from shared bindings if changed).
            let elem_tag = match element {
                ElementRef::Mesh { name } => ("m", name.as_str()),
                ElementRef::Deformer { name } => ("d", name.as_str()),
                ElementRef::Glue { name } => ("g", name.as_str()),
                ElementRef::Bone { name } => ("b", name.as_str()),
            };
            let draft_id = ui.make_persistent_id(("keys-direct", name, elem_tag));
            let formatted = keys
                .iter()
                .map(|k| format!("{k}"))
                .collect::<Vec<_>>()
                .join(", ");
            let mut draft = ui
                .data(|d| d.get_temp::<String>(draft_id))
                .unwrap_or_else(|| formatted.clone());
            let r = text_input(ui, &mut draft, &t("keys-direct-edit"), &formatted);
            if r.changed() {
                ui.data_mut(|d| d.insert_temp(draft_id, draft.clone()));
            }
            if r.lost_focus() {
                ui.data_mut(|d| d.remove::<String>(draft_id));
                let escaped = ui.input(|i| i.key_pressed(egui::Key::Escape));
                let trimmed = draft.trim();
                if !escaped && trimmed != formatted {
                    let parsed: Option<Vec<f32>> = trimmed
                        .split([',', ' '])
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.parse::<f32>().ok())
                        .collect();
                    if let Some(mut parsed) = parsed
                        && !parsed.is_empty()
                        && parsed
                            .iter()
                            .all(|v| v.is_finite() && *v >= p.min && *v <= p.max)
                    {
                        parsed.sort_by(f32::total_cmp);
                        parsed.dedup_by(|a, b| (*a - *b).abs() <= 1e-6);
                        outs.push(Out::Op((
                            Command::SetParameterKeys {
                                parameter: name.to_owned(),
                                element: element.clone(),
                                keys: parsed,
                            },
                            format!("set_parameter_keys: {name}"),
                        )));
                    } else {
                        outs.push(Out::Error("keys-direct-invalid"));
                    }
                }
            }
        }
    }
    if let Some(element) = primary_element.or_else(|| param_ops::elements(selection).pop())
        && let Some(binding) = param_ops::binding_of(model, &element)
    {
        // With several axes: the pad (which also names the combination).
        if binding.axes().len() > 1 {
            pad_section(ui, model, view, &element, outs);
        }
        mirror_row(ui, model, view, &element, outs);
    }
}

/// The pad of an element with two or more axes: the key combinations of two
/// axes as diamonds, the sliders as a dot. A click or drag moves both sliders
/// (snapping to a diamond, Shift for none); a right click on a diamond mirror
/// copies from or onto it.
fn pad_section(
    ui: &mut Ui,
    model: &Model,
    view: &mut ViewState,
    element: &ElementRef,
    outs: &mut Vec<Out>,
) {
    let ctx = ui.ctx().clone();
    let t = |k: &str| tr(&ctx, k);
    let Some(binding) = param_ops::binding_of(model, element) else {
        return;
    };
    let n = binding.axes().len();
    let (mut r, mut c) = view.grid_axes;
    if r >= n || c >= n || r == c {
        // Axis 0 (e.g. X) is horizontal (column), axis 1 (e.g. Y) is vertical (row).
        (r, c) = (1, 0);
    }
    let name_of = |i: usize| {
        model
            .parameters()
            .name(binding.axes()[i].parameter)
            .unwrap_or("?")
            .to_owned()
    };
    let next = |from: usize, other: usize| {
        (1..=n)
            .map(|d| (from + d) % n)
            .find(|&i| i != other)
            .unwrap_or(from)
    };
    ui.horizontal_wrapped(|ui| {
        if button(
            ui,
            &format!("{}: {}", t("keys-axis-row"), name_of(r)),
            Variant::Ghost,
        )
        .clicked()
        {
            r = next(r, c);
        }
        if button(
            ui,
            &format!("{}: {}", t("keys-axis-column"), name_of(c)),
            Variant::Ghost,
        )
        .clicked()
        {
            c = next(c, r);
        }
        if icon_button(ui, Icon::ArrowUpDown, &t("param-axes-swap"), Variant::Ghost).clicked() {
            let mut order: Vec<String> = (0..n).map(name_of).collect();
            order.swap(r, c);
            outs.push(Out::Op((
                Command::SetAxisOrder {
                    element: element.clone(),
                    parameters: order,
                },
                "param_axis_order".to_owned(),
            )));
        }
    });
    view.grid_axes = (r, c);
    let at = crate::keyed::values(model, view);
    let here = param_ops::nearest_key(binding, &at);
    let on = matches!(
        crate::keyed::element_place(model, element, &at),
        Some(crate::keyed::Place::Key { .. })
    );
    let edited = param_ops::edited(model, element).unwrap_or_default();
    let range = |i: usize| {
        model
            .parameters()
            .get(binding.axes()[i].parameter)
            .map_or((0.0, 1.0), |p| (p.min, p.max))
    };
    let (cmin, cmax) = range(c);
    let (rmin, rmax) = range(r);
    let side = ui.available_width().clamp(120.0, 260.0);
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), Sense::click_and_drag());
    let inner = rect.shrink(PAD_INSET);
    let to_screen = |vc: f32, vr: f32| -> Pos2 {
        pos2(
            inner.left() + (vc - cmin) / (cmax - cmin).max(1e-6) * inner.width(),
            inner.bottom() - (vr - rmin) / (rmax - rmin).max(1e-6) * inner.height(),
        )
    };
    let from_screen = |p: Pos2| -> (f32, f32) {
        (
            cmin + ((p.x - inner.left()) / inner.width()).clamp(0.0, 1.0) * (cmax - cmin),
            rmin + ((inner.bottom() - p.y) / inner.height()).clamp(0.0, 1.0) * (rmax - rmin),
        )
    };
    let cell_key = |ri: usize, ci: usize| {
        let mut key = here.clone();
        key[r] = ri;
        key[c] = ci;
        key
    };
    let (rkeys, ckeys) = (&binding.axes()[r].keys, &binding.axes()[c].keys);
    let diamonds: Vec<(Pos2, Vec<usize>)> = (0..rkeys.len())
        .flat_map(|ri| (0..ckeys.len()).map(move |ci| (ri, ci)))
        .map(|(ri, ci)| (to_screen(ckeys[ci], rkeys[ri]), cell_key(ri, ci)))
        .collect();
    let nearest = |p: Pos2| {
        diamonds
            .iter()
            .min_by(|a, b| a.0.distance(p).total_cmp(&b.0.distance(p)))
    };
    // Moving: set both sliders; snap to a diamond unless Shift is held.
    let shift = ui.input(|i| i.modifiers.shift);
    if (response.clicked() || response.dragged())
        && let Some(pointer) = response.interact_pointer_pos()
    {
        let (mut vc, mut vr) = from_screen(pointer);
        if !shift
            && let Some((pos, key)) = nearest(pointer)
            && pos.distance(pointer) <= PAD_SNAP
        {
            vc = binding.axes()[c].keys[key[c]];
            vr = binding.axes()[r].keys[key[r]];
        }
        for (i, v) in [(c, vc), (r, vr)] {
            let pid = binding.axes()[i].parameter;
            if let Some(p) = model.parameters().get(pid)
                && let Some(name) = model.parameters().name(pid)
            {
                view.set_param(name, p, v);
            }
        }
    }
    // Which diamond a right click is on: remembered while the pointer is over the pad.
    let target_id = ui.make_persistent_id("pad-target");
    if response.hovered()
        && let Some(hover) = response.hover_pos()
        && let Some((_, key)) = nearest(hover)
    {
        ui.data_mut(|d| d.insert_temp(target_id, key.clone()));
    }
    response.context_menu(|ui| {
        let Some(key) = ui.data(|d| d.get_temp::<Vec<usize>>(target_id)) else {
            return;
        };
        if tsukumoe_ui::menu_item(ui, &t("mirror-source"), None).clicked() {
            view.mirror_source = Some((element.clone(), key.clone()));
            ui.close();
        }
        if tsukumoe_ui::menu_item(ui, &t("form-paste"), None).clicked() {
            outs.push(paste_direct_at(model, view, element, &key, 1.0));
            ui.close();
        }
        if tsukumoe_ui::menu_item(ui, &t("form-blend"), None).clicked() {
            outs.push(paste_direct_at(model, view, element, &key, 0.5));
            ui.close();
        }
        if tsukumoe_ui::menu_item(ui, &t("mirror-paste"), None).clicked() {
            outs.push(paste_at(model, view, element, &key));
            ui.close();
        }
    });
    // Drawing.
    let theme = tsukumoe_ui::Theme::get(&ctx);
    let painter = ui.painter_at(rect);
    painter.rect(
        rect,
        4.0,
        theme.colors.surface,
        Stroke::new(1.0, theme.colors.border_strong),
        egui::StrokeKind::Inside,
    );
    let grid_stroke = Stroke::new(1.0, theme.colors.border_strong.gamma_multiply(0.55));
    let tick_font = egui::FontId::monospace(9.0);
    for &vc in ckeys {
        let x = to_screen(vc, rmin).x;
        painter.line_segment([pos2(x, inner.top()), pos2(x, inner.bottom())], grid_stroke);
        painter.text(
            pos2(x, rect.bottom() - 2.0),
            egui::Align2::CENTER_BOTTOM,
            format_tick(vc),
            tick_font.clone(),
            theme.colors.text_muted,
        );
    }
    for &vr in rkeys {
        let y = to_screen(cmin, vr).y;
        painter.line_segment([pos2(inner.left(), y), pos2(inner.right(), y)], grid_stroke);
        painter.text(
            pos2(rect.left() + 3.0, y),
            egui::Align2::LEFT_CENTER,
            format_tick(vr),
            tick_font.clone(),
            theme.colors.text_muted,
        );
    }
    let source = view
        .mirror_source
        .as_ref()
        .filter(|(e, _)| e == element)
        .map(|(_, k)| k.clone());
    for (pos, key) in &diamonds {
        let flat = binding.index(key).unwrap_or(0);
        let done = edited.get(flat).copied().unwrap_or(false);
        let current = on && *key == here;
        let radius = if current { 7.0 } else { 5.5 };
        let points = vec![
            *pos + Vec2::new(0.0, -radius),
            *pos + Vec2::new(radius, 0.0),
            *pos + Vec2::new(0.0, radius),
            *pos + Vec2::new(-radius, 0.0),
        ];
        let (fill, stroke) = (
            if done {
                theme.colors.text_muted
            } else {
                theme.colors.surface
            },
            Stroke::new(
                if current { 2.0 } else { 1.0 },
                if current {
                    theme.colors.accent
                } else if source.as_ref() == Some(key) {
                    theme.colors.warning
                } else {
                    theme.colors.text_muted
                },
            ),
        );
        painter.add(Shape::convex_polygon(points, fill, stroke));
    }
    let dot = to_screen(
        at(binding.axes()[c].parameter).clamp(cmin, cmax),
        at(binding.axes()[r].parameter).clamp(rmin, rmax),
    );
    painter.circle_filled(dot, 4.0, theme.colors.accent);
    // Not in a `horizontal`: a long parameter name wraps only in a vertical layout.
    let at_label = match crate::keyed::element_place(model, element, &at) {
        Some(crate::keyed::Place::Key { label, .. }) => format!("\u{25c6} {label}"),
        Some(crate::keyed::Place::Off { label }) => label,
        None => String::new(),
    };
    hint(ui, at_label);
    if rkeys.len() >= 2
        && ckeys.len() >= 2
        && button(ui, &t("keys-synthesize-corners"), Variant::Secondary).clicked()
    {
        outs.push(
            match mirror::synthesize_corners(model, element, r, c, &here) {
                Ok(op) => Out::Op(op),
                Err(e) => Out::Error(e.key()),
            },
        );
    }
}

/// A non-mirrored copy or blend onto the keyform `key` of `element`.
fn paste_direct_at(
    model: &Model,
    view: &ViewState,
    element: &ElementRef,
    key: &[usize],
    weight: f32,
) -> Out {
    let Some((source, from)) = &view.mirror_source else {
        return Out::Error("mirror-err-no-source");
    };
    match mirror::copy_form(model, source, from, element, key, weight) {
        Ok(op) => Out::Op(op),
        Err(e) => Out::Error(e.key()),
    }
}

/// A mirror paste onto the keyform `key` of `element` (a cell of the grid).
fn paste_at(model: &Model, view: &ViewState, element: &ElementRef, key: &[usize]) -> Out {
    let Some((source, from)) = &view.mirror_source else {
        return Out::Error("mirror-err-no-source");
    };
    let center = mirror::center(model, &view.mirror_center);
    match mirror::mirror_copy_with_tolerance(
        model,
        source,
        from,
        element,
        key,
        center,
        view.tuning.mirror_tolerance,
    ) {
        Ok(op) => Out::Op(op),
        Err(e) => Out::Error(e.key()),
    }
}

/// Mirror copy: pick the keyform under the sliders as the source, then paste
/// it, mirrored, onto the keyform of the selected element under the sliders.
fn mirror_row(
    ui: &mut Ui,
    model: &Model,
    view: &mut ViewState,
    element: &ElementRef,
    outs: &mut Vec<Out>,
) {
    let ctx = ui.ctx().clone();
    let t = |k: &str| tr(&ctx, k);
    tsukumoe_ui::collapsible(ui, "keys-mirror", &t("mirror-title"), false, |ui| {
        ui.horizontal_wrapped(|ui| {
            if button(ui, &t("mirror-source"), Variant::Secondary).clicked()
                && let Err(key) = mirror::set_source(model, view, element)
            {
                outs.push(Out::Error(key));
            }
            if button(ui, &t("form-paste"), Variant::Secondary).clicked() {
                outs.push(match mirror::paste_form(model, view, element, 1.0) {
                    Ok(op) => Out::Op(op),
                    Err(key) => Out::Error(key),
                });
            }
            if button(ui, &t("form-blend"), Variant::Secondary).clicked() {
                outs.push(match mirror::paste_form(model, view, element, 0.5) {
                    Ok(op) => Out::Op(op),
                    Err(key) => Out::Error(key),
                });
            }
            if button(ui, &t("mirror-paste"), Variant::Secondary).clicked() {
                outs.push(match mirror::paste(model, view, element) {
                    Ok(op) => Out::Op(op),
                    Err(key) => Out::Error(key),
                });
            }
        });
        tsukumoe_ui::form_row(ui, &t("mirror-center"), |ui| {
            let hint_text = t("mirror-center-empty");
            text_input(ui, &mut view.mirror_center, &t("mirror-center"), &hint_text);
        });
        if let Some((source, key)) = &view.mirror_source {
            let (ElementRef::Mesh { name }
            | ElementRef::Deformer { name }
            | ElementRef::Glue { name }
            | ElementRef::Bone { name }) = source;
            let key: Vec<String> = key.iter().map(|k| (k + 1).to_string()).collect();
            hint(
                ui,
                format!("{}: {name} ({})", t("mirror-source"), key.join(", ")),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::Selection;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;
    use tsukumoe_core::command::Command;

    fn model() -> Model {
        let mut m = Model::new();
        for n in ["ParamAngleX", "ParamAngleY", "ParamEyeOpen"] {
            m.apply(Command::AddParameter {
                name: n.into(),
                min: -1.0,
                max: 1.0,
                default: 0.0,
                repeat: false,
            })
            .unwrap();
        }
        m
    }

    struct Panel {
        model: Model,
        view: ViewState,
        outs: Vec<Out>,
    }

    fn panel() -> Panel {
        let mut model = model();
        model
            .apply(Command::AddPart {
                name: "Part".into(),
                parent: None,
            })
            .unwrap();
        let pts = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        model
            .apply(Command::AddMesh {
                name: "Skin".into(),
                part: "Part".into(),
                positions: pts.clone(),
                uvs: pts,
                indices: vec![0, 1, 2],
            })
            .unwrap();
        let mut view = ViewState::default();
        view.select_only(Selection::Mesh("Skin".into()));
        view.param_focus = Some("ParamAngleX".into());
        Panel {
            model,
            view,
            outs: Vec::new(),
        }
    }

    fn harness(p: Panel) -> Harness<'static, Panel> {
        Harness::builder()
            .with_size(egui::vec2(420.0, 420.0))
            .build_ui_state(
                |ui, p: &mut Panel| {
                    tsukumoe_ui::init(ui.ctx());
                    tsukumoe_ui::set_language(ui.ctx(), tsukumoe_ui::Language::En);
                    let outs = show(ui, &p.model, &mut p.view);
                    p.outs.extend(outs);
                },
                p,
            )
    }

    #[test]
    fn the_buttons_send_bind_keys_and_a_new_parameter_through_the_param_ops() {
        let mut h = harness(panel());
        h.run();
        // Unbound: bind it.
        h.get_by_label("Bind").click();
        h.run();
        let Out::Op((command, label)) = h.state().outs.last().unwrap().clone() else {
            panic!("an op");
        };
        assert_eq!(label, "param_bind: ParamAngleX");
        h.state_mut().model.apply(command).unwrap();
        h.state_mut().outs.clear();
        h.run();
        // Bound: the slider is on a key (the default 0), so adding one here is off.
        h.get_by_label("Add a key here").click();
        h.run();
        assert_eq!(h.state().outs.last(), None);
        // Move off the keys and add.
        let p = h
            .state()
            .model
            .parameters()
            .get(h.state().model.parameters().find("ParamAngleX").unwrap())
            .unwrap()
            .clone();
        h.state_mut().view.set_param("ParamAngleX", &p, 0.5);
        h.run();
        h.get_by_label("Add a key here").click();
        h.run();
        assert!(matches!(
            h.state().outs.last(),
            Some(Out::Op((Command::AddParameterKey { value, .. }, _))) if (*value - 0.5).abs() < 1e-6
        ));
    }

    #[test]
    fn previous_and_next_key_move_the_slider_to_the_neighbouring_key() {
        let mut h = harness(panel());
        h.run();
        h.get_by_label("Bind").click();
        h.run();
        let Out::Op((command, _)) = h.state().outs.last().unwrap().clone() else {
            panic!("an op");
        };
        h.state_mut().model.apply(command).unwrap();
        h.run();
        let value = |h: &Harness<Panel>| {
            let m = &h.state().model;
            let p = m
                .parameters()
                .get(m.parameters().find("ParamAngleX").unwrap())
                .unwrap();
            h.state().view.param("ParamAngleX", p)
        };
        h.get_by_label("Next key").click();
        h.run();
        assert_eq!(value(&h), 1.0);
        h.get_by_label("Previous key").click();
        h.run();
        assert_eq!(value(&h), 0.0);
    }

    #[test]
    fn two_axes_show_a_grid_and_the_swap_button_reorders_them() {
        let mut p = panel();
        for name in ["ParamAngleX", "ParamAngleY"] {
            let command = param_ops::bind(&p.model, name, &p.view.selected())
                .unwrap()
                .0;
            p.model.apply(command).unwrap();
        }
        let mut h = harness(p);
        h.run();
        h.get_by_label("Swap the two axes").click();
        h.run();
        let Some(Out::Op((Command::SetAxisOrder { parameters, .. }, _))) = h.state().outs.last()
        else {
            panic!("an axis order");
        };
        assert_eq!(parameters, &["ParamAngleY", "ParamAngleX"]);
    }
}
