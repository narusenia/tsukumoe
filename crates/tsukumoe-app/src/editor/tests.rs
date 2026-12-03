// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use super::*;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

fn scratch(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("tsukumoe-app-editor-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn harness(editor: Editor) -> Harness<'static, Editor> {
    Harness::builder()
        .with_size(egui::vec2(1200.0, 700.0))
        .build_ui_state(
            |ui, editor: &mut Editor| {
                tsukumoe_ui::init(ui.ctx());
                editor.ui(ui, None);
            },
            editor,
        )
}

#[test]
fn switching_workspaces_keeps_the_document_and_separate_layouts() {
    let dir = scratch("ws");
    let mut editor = Editor::new(Some(dir.clone()));
    editor
        .open(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tsukumoe-format/tests/fixtures/minimal"),
        )
        .unwrap();
    editor
        .doc
        .as_mut()
        .unwrap()
        .dispatcher
        .submit(tsukumoe_core::command::Command::AddPart {
            name: "P".into(),
            parent: None,
        })
        .unwrap();
    let mut h = harness(editor);
    h.run();
    assert!(h.query_by_label("Animation").is_some());
    h.state_mut().switch_workspace(Workspace::Animation);
    h.run();
    let e = h.state();
    assert_eq!(e.workspace, Workspace::Animation);
    let d = e.doc.as_ref().unwrap();
    assert!(
        d.dirty() && d.dispatcher.can_undo(),
        "model and history survive"
    );
    assert_ne!(
        e.layouts.current(Workspace::Modeling),
        e.layouts.current(Workspace::Animation)
    );
    assert_eq!(
        Editor::new(Some(dir.clone())).workspace,
        Workspace::Animation
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_preset_change_is_saved_and_restored() {
    let dir = scratch("preset");
    let mut editor = Editor::new(Some(dir.clone()));
    editor.apply_preset(Preset::Cubism);
    let mut h = harness(editor);
    h.run();
    let again = Editor::new(Some(dir.clone()));
    assert_eq!(
        again.layouts.current(Workspace::Modeling),
        &crate::workspace::builtin_layout(Preset::Cubism, Workspace::Modeling)
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_solo_action_isolates_the_selection_and_a_second_press_ends_it() {
    use crate::view::Selection;
    let mut editor = Editor::new(None);
    let ctx = Context::default();
    // Nothing selected: nothing to solo.
    assert!(editor.run_action(&ctx, "viewport.solo"));
    assert!(editor.view.solo.is_none());
    editor
        .view
        .set_selection(Some(Selection::Part("Head".into())));
    assert!(editor.run_action(&ctx, "viewport.solo"));
    assert_eq!(editor.view.solo, Some(Selection::Part("Head".into())));
    // The same selection again ends it; another one replaces it.
    assert!(editor.run_action(&ctx, "viewport.solo"));
    assert!(editor.view.solo.is_none());
    editor
        .view
        .set_selection(Some(Selection::Mesh("Eye".into())));
    assert!(editor.run_action(&ctx, "viewport.solo"));
    editor
        .view
        .set_selection(Some(Selection::Part("Head".into())));
    assert!(editor.run_action(&ctx, "viewport.solo"));
    assert_eq!(editor.view.solo, Some(Selection::Part("Head".into())));
    assert!(editor.keymap.shortcut("viewport.solo").is_some());
}

#[test]
fn the_proportional_action_flips_the_option_and_the_key_is_o() {
    let mut editor = Editor::new(None);
    let ctx = Context::default();
    assert!(!editor.view.proportional.on);
    assert!(editor.run_action(&ctx, "proportional.toggle"));
    assert!(editor.view.proportional.on);
    assert!(editor.run_action(&ctx, "proportional.toggle"));
    assert!(!editor.view.proportional.on);
    assert_eq!(
        editor.keymap.shortcut("proportional.toggle"),
        Some(egui::KeyboardShortcut::new(
            egui::Modifiers::NONE,
            egui::Key::O
        ))
    );
}

#[test]
fn the_parameter_panel_renames_binds_and_deletes_through_the_one_door() {
    let mut editor = open_minimal();
    let ctx = Context::default();
    let p = {
        let m = editor.doc.as_ref().unwrap().dispatcher.model();
        m.parameters()
            .get(m.parameters().find("ParamAngle").unwrap())
            .unwrap()
            .clone()
    };
    editor.view.set_param("ParamAngle", &p, 0.5);
    editor.view.param_focus = Some("ParamAngle".into());
    // Rename: the model, the slider value and the focus follow.
    editor.apply_parameter_out(
        &ctx,
        parameters::Out::Rename {
            from: "ParamAngle".into(),
            to: "Angle".into(),
        },
    );
    let m = editor.doc.as_ref().unwrap().dispatcher.model();
    assert!(m.parameters().find("Angle").is_some() && m.parameters().find("ParamAngle").is_none());
    assert_eq!(editor.view.param("Angle", &p), 0.5);
    assert_eq!(editor.view.param_focus.as_deref(), Some("Angle"));
    // An error becomes a toast and no step.
    let steps = editor.doc.as_ref().unwrap().dispatcher.log().len();
    editor.apply_parameter_out(&ctx, parameters::Out::Error("param-err-no-element"));
    assert_eq!(editor.doc.as_ref().unwrap().dispatcher.log().len(), steps);
    // A parameter a motion still names cannot be deleted: nothing changes.
    let delete = |e: &Editor, name: &str| {
        let m = e.doc.as_ref().unwrap().dispatcher.model();
        crate::param_ops::delete_parameter(m, name).unwrap()
    };
    let op = delete(&editor, "Angle");
    editor.apply_parameter_out(&ctx, parameters::Out::Op(op));
    assert_eq!(editor.doc.as_ref().unwrap().dispatcher.log().len(), steps);
    assert!(
        editor
            .doc
            .as_ref()
            .unwrap()
            .dispatcher
            .model()
            .parameters()
            .find("Angle")
            .is_some()
    );
    assert_eq!(editor.view.param_focus.as_deref(), Some("Angle"));
    // A fresh one can: one step, and the view forgets it.
    let op = crate::param_ops::create_parameter(editor.doc.as_ref().unwrap().dispatcher.model());
    editor.apply_parameter_out(&ctx, parameters::Out::Op(op));
    editor.view.param_focus = Some("Param".into());
    let op = delete(&editor, "Param");
    editor.apply_parameter_out(&ctx, parameters::Out::Op(op));
    assert_eq!(
        editor.doc.as_ref().unwrap().dispatcher.log().len(),
        steps + 2
    );
    assert!(editor.view.param_focus.is_none());
}

#[test]
fn edits_go_through_one_door_and_failures_surface() {
    use tsukumoe_core::command::Command;
    let mut editor = Editor::new(None);
    let ctx = Context::default();
    assert!(!editor.submit(
        &ctx,
        Command::AddPart {
            name: "x".into(),
            parent: None
        }
    ));
    editor
        .open(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tsukumoe-format/tests/fixtures/minimal"),
        )
        .unwrap();
    let add = || Command::AddPart {
        name: "P".into(),
        parent: None,
    };
    assert!(editor.submit(&ctx, add()));
    let parts = |e: &Editor| e.doc.as_ref().unwrap().dispatcher.model().parts().len();
    let n = parts(&editor);
    assert!(!editor.submit(&ctx, add()), "duplicate name fails");
    assert_eq!(parts(&editor), n);
    assert!(!editor.toasts.is_empty());
    assert!(editor.doc.as_ref().unwrap().dispatcher.error().is_some());
    assert!(editor.undo() && parts(&editor) == n - 1);
    assert!(editor.redo() && parts(&editor) == n);
}

/// An editor that opens its own path-input dialogs on every OS.
fn plain() -> Editor {
    let mut editor = Editor::new(None);
    editor.picker = Box::new(crate::picker::PathInputPicker);
    editor
}

fn open_minimal() -> Editor {
    let mut editor = plain();
    editor
        .open(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tsukumoe-format/tests/fixtures/minimal"),
        )
        .unwrap();
    editor
}

#[test]
fn a_reference_image_is_kept_in_the_project_and_the_aids_are_written_on_a_change() {
    let dir = scratch("reference");
    std::fs::create_dir_all(&dir).unwrap();
    let png = tsukumoe_psd::Image {
        width: 4,
        height: 2,
        rgba: vec![200; 4 * 2 * 4],
    }
    .to_png()
    .unwrap();
    let file = dir.join("ref.png");
    std::fs::write(&file, &png).unwrap();
    let bad = dir.join("bad.png");
    std::fs::write(&bad, b"not a png").unwrap();

    let ctx = Context::default();
    let mut editor = open_minimal();
    editor.load_reference(&ctx, &bad);
    assert!(editor.view.reference.is_none() && !editor.toasts.is_empty());
    assert!(editor.doc.as_ref().unwrap().reference_image().is_none());

    editor.load_reference(&ctx, &file);
    assert!(editor.view.reference.is_some());
    let doc = editor.doc.as_ref().unwrap();
    assert_eq!(doc.reference_image(), Some(&png[..]));
    assert!(
        doc.view_aids().reference.is_some(),
        "written with the project"
    );

    editor.view.aids.grid = true;
    editor.view.aids.guides_x.push(3.0);
    editor.sync_aids();
    let aids = editor.doc.as_ref().unwrap().view_aids();
    assert!(aids.grid && aids.guides_x == [3.0]);

    editor.remove_reference();
    let doc = editor.doc.as_ref().unwrap();
    assert!(doc.reference_image().is_none() && doc.view_aids().reference.is_none());
    assert!(editor.view.reference.is_none());
}

#[test]
fn importing_a_psd_through_the_dialog_changes_the_document_in_one_step() {
    use tsukumoe_psd::writer::{LayerSpec, Node, PsdSpec, write};
    let dir = scratch("psd");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a.psd");
    let layer = Node::Layer(LayerSpec::solid("bg", 0, 0, 8, 8, [1, 2, 3, 255]));
    std::fs::write(&file, write(&PsdSpec::new(8, 8, vec![layer]))).unwrap();

    let ctx = Context::default();
    let mut none = plain();
    assert!(none.run_action(&ctx, "file.import-psd"));
    assert!(none.dialog.is_none(), "needs a project");

    let mut editor = open_minimal();
    assert!(editor.run_action(&ctx, "file.import-psd"));
    let Some(Dialog::PsdImport(mut state)) = editor.dialog.take() else {
        panic!("the dialog did not open");
    };
    state.path = file.display().to_string();
    state.load_blocking(editor.doc.as_ref().unwrap());
    assert!(state.can_confirm());
    editor.dialog = Some(Dialog::PsdImport(state));
    // The dialog draws in the review stage.
    let mut harness = harness(editor);
    harness.run();
    let mut editor = harness.into_state();
    let Some(Dialog::PsdImport(mut state)) = editor.dialog.take() else {
        panic!("the dialog closed");
    };
    let doc = editor.doc.as_mut().unwrap();
    let before = doc.dispatcher.model().meshes().len();
    state.confirm(doc).unwrap();
    assert_eq!(doc.dispatcher.model().meshes().len(), before + 1);
    assert!(doc.dispatcher.undo());
    assert_eq!(doc.dispatcher.model().meshes().len(), before);
}

#[test]
fn menu_actions_open_their_dialogs_and_unknown_names_are_refused() {
    let ctx = Context::default();
    let mut editor = plain();
    assert!(editor.run_action(&ctx, "file.save-as"));
    assert!(editor.dialog.is_none(), "nothing to save without a project");
    let mut editor = open_minimal();
    assert!(editor.run_action(&ctx, "file.save-as"));
    assert!(matches!(editor.dialog, Some(Dialog::SaveAs(_))));
    assert!(editor.run_action(&ctx, "layout.preset.cubism"));
    assert!(matches!(
        editor.dialog,
        Some(Dialog::ConfirmPreset(Preset::Cubism))
    ));
    assert!(editor.run_action(&ctx, "view.keymap-settings"));
    assert!(matches!(editor.dialog, Some(Dialog::Settings(_))));
    for (action, tab) in [
        ("view.settings", SettingsTab::General),
        ("view.drag-settings", SettingsTab::Controls),
        ("view.pie-settings", SettingsTab::Pie),
        ("view.confirm-settings", SettingsTab::Controls),
        ("view.keymap-settings", SettingsTab::Shortcuts),
    ] {
        assert!(editor.run_action(&ctx, action));
        assert!(
            matches!(&editor.dialog, Some(Dialog::Settings(s)) if s.tab == tab),
            "{action}"
        );
    }
    assert!(editor.run_action(&ctx, "layout.save"));
    assert!(matches!(editor.dialog, Some(Dialog::SaveLayout(_))));
    assert!(!editor.run_action(&ctx, "layout.preset.nope"));
    assert!(!editor.run_action(&ctx, "nonsense.action"));
}

#[test]
fn a_live_inspector_edit_is_one_undo_step() {
    use tsukumoe_core::command::Command;
    let ctx = Context::default();
    let mut editor = open_minimal();
    let tri = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
    assert!(editor.submit(
        &ctx,
        Command::AddMesh {
            name: "A".into(),
            part: "Face".into(),
            positions: tri.clone(),
            uvs: tri,
            indices: vec![0, 1, 2],
        }
    ));
    let steps = |e: &Editor| e.doc.as_ref().unwrap().dispatcher.log().len();
    let opacity = |e: &Editor| {
        let m = e.doc.as_ref().unwrap().dispatcher.model();
        m.meshes()
            .get(m.meshes().find("A").unwrap())
            .unwrap()
            .opacity
    };
    let before = steps(&editor);
    for (value, ended) in [(0.9, false), (0.6, false), (0.3, true)] {
        editor.submit_live(
            &ctx,
            Some(Command::SetMeshOpacity {
                name: "A".into(),
                opacity: value,
            }),
            "A/mesh-opacity".into(),
            ended,
        );
    }
    assert_eq!(steps(&editor), before + 1);
    assert_eq!(opacity(&editor), 0.3);
    assert!(editor.undo());
    assert_eq!(opacity(&editor), 1.0);
    // Another edit in between ends the merging: the next change is a new step.
    editor.submit_live(
        &ctx,
        Some(Command::SetMeshOpacity {
            name: "A".into(),
            opacity: 0.5,
        }),
        "A/mesh-opacity".into(),
        false,
    );
    assert!(editor.submit(
        &ctx,
        Command::SetMeshDrawOrder {
            name: "A".into(),
            draw_order: 700.0
        }
    ));
    let count = steps(&editor);
    editor.submit_live(
        &ctx,
        Some(Command::SetMeshOpacity {
            name: "A".into(),
            opacity: 0.4,
        }),
        "A/mesh-opacity".into(),
        true,
    );
    assert_eq!(steps(&editor), count + 1);
}

#[test]
fn mesh_keys_send_one_named_command_and_show_why_they_fail() {
    use crate::mesh_tool::Mapper;
    use tsukumoe_core::command::Command;
    let mut editor = open_minimal();
    let ctx = Context::default();
    // A 3 x 3 grid, so an inner vertex can be removed.
    let (mut positions, mut indices) = (Vec::new(), Vec::new());
    for y in 0..3 {
        for x in 0..3 {
            positions.push([x as f32, y as f32]);
        }
    }
    for y in 0..2u32 {
        for x in 0..2u32 {
            let a = y * 3 + x;
            indices.extend([a, a + 1, a + 4, a, a + 4, a + 3]);
        }
    }
    for command in [
        Command::AddPart {
            name: "MeshEditPart".into(),
            parent: None,
        },
        Command::AddMesh {
            name: "MeshEditGrid".into(),
            part: "MeshEditPart".into(),
            positions: positions.clone(),
            uvs: positions.clone(),
            indices,
        },
    ] {
        assert!(editor.submit(&ctx, command));
    }
    editor.view.tool = Tool::Mesh;
    editor.mesh_tool.set_mesh(Some("MeshEditGrid"));
    let steps = editor.doc.as_ref().unwrap().dispatcher.log().len();
    // Nothing selected: refused with a message, no command.
    assert!(editor.run_action(&ctx, "mesh.delete-vertices"));
    assert_eq!(editor.doc.as_ref().unwrap().dispatcher.log().len(), steps);
    // Select the middle vertex and delete it.
    let m = Mapper {
        origin: [0.0, 0.0],
        size: [200.0, 200.0],
        view: [0.0, 0.0, 2.0, 2.0],
    };
    let indices = {
        let d = &editor.doc.as_ref().unwrap().dispatcher;
        d.model()
            .meshes()
            .get(d.model().meshes().find("MeshEditGrid").unwrap())
            .unwrap()
            .indices
            .clone()
    };
    editor
        .mesh_tool
        .click(&positions, &indices, &m, [100.0, 100.0], false);
    assert!(editor.run_action(&ctx, "mesh.delete-vertices"));
    // It asks first, and nothing changes (the selection stays) until the yes.
    assert!(matches!(
        &editor.dialog,
        Some(Dialog::Confirm(p)) if p.kind == crate::confirm::Kind::Vertices && p.count.is_none()
    ));
    assert_eq!(editor.doc.as_ref().unwrap().dispatcher.log().len(), steps);
    assert_eq!(editor.mesh_tool.vertices().len(), 1);
    let Some(Dialog::Confirm(pending)) = editor.dialog.take() else {
        panic!("a pending deletion");
    };
    editor.run_then(&ctx, pending.then);
    assert!(editor.mesh_tool.vertices().is_empty());
    let d = &mut editor.doc.as_mut().unwrap().dispatcher;
    assert_eq!(d.log().len(), steps + 1);
    assert_eq!(
        d.name_of(steps).as_deref(),
        Some("mesh_remove_vertices: MeshEditGrid")
    );
    let count = |d: &crate::dispatcher::Dispatcher| {
        let model = d.model();
        model
            .meshes()
            .get(model.meshes().find("MeshEditGrid").unwrap())
            .unwrap()
            .positions
            .len()
    };
    assert_eq!(count(d), 8);
    assert!(d.undo());
    assert_eq!(count(d), 9);
    // C needs the texture of the mesh; the test project has none, so it
    // says so and sends nothing.
    let before = editor.doc.as_ref().unwrap().dispatcher.log().len();
    assert!(editor.run_action(&ctx, "mesh.contour"));
    assert_eq!(editor.doc.as_ref().unwrap().dispatcher.log().len(), before);
    // G fills a grid: one more step, named, and one undo returns.
    assert!(editor.run_action(&ctx, "mesh.fill-grid"));
    let d = &mut editor.doc.as_mut().unwrap().dispatcher;
    assert_eq!(d.log().len(), steps + 1);
    assert_eq!(
        d.name_of(steps).as_deref(),
        Some("mesh_fill_grid: MeshEditGrid")
    );
    assert!(count(d) > 9);
    let laid = count(d);
    // + and - re-lay the grid as that same one step.
    assert!(editor.run_action(&ctx, "viewport.zoom-in"));
    let d = &editor.doc.as_ref().unwrap().dispatcher;
    assert_eq!(d.log().len(), steps + 1);
    assert!(count(d) > laid);
    assert!(editor.run_action(&ctx, "viewport.zoom-out"));
    let d = &mut editor.doc.as_mut().unwrap().dispatcher;
    assert_eq!(d.log().len(), steps + 1);
    assert_eq!(count(d), laid);
    assert!(d.undo());
    assert_eq!(count(d), 9);
    // Repeat runs the last mesh action again (here the grid fill, as one more step).
    assert!(editor.run_action(&ctx, "edit.repeat"));
    let d = &mut editor.doc.as_mut().unwrap().dispatcher;
    assert_eq!(d.log().len(), steps + 1);
    assert_eq!(
        d.name_of(steps).as_deref(),
        Some("mesh_fill_grid: MeshEditGrid")
    );
    assert!(d.undo());
    // Other tools ignore the keys.
    editor.view.tool = Tool::Select;
    editor
        .mesh_tool
        .click(&positions, &indices, &m, [100.0, 100.0], false);
    assert!(editor.run_action(&ctx, "mesh.delete-vertices"));
    assert_eq!(count(&editor.doc.as_ref().unwrap().dispatcher), 9);
    // Outside the mesh tool, mesh.retriangulate does not hijack the active tool,
    // and the keymap resolves D to tool.deformer instead of mesh.retriangulate.
    assert!(editor.run_action(&ctx, "mesh.retriangulate"));
    assert_eq!(editor.view.tool, Tool::Select);
    assert_eq!(
        crate::actions::context_of("mesh.retriangulate"),
        Some("viewport:mesh")
    );
    assert_eq!(crate::actions::context_of("tool.deformer"), None);
}

#[test]
fn several_selected_meshes_get_a_parent_in_one_step_and_a_deformer_with_children_can_go() {
    use crate::deformer_ops::Target;
    use crate::view::Selection;
    use tsukumoe_core::command::Command;
    let mut editor = open_minimal();
    let ctx = Context::default();
    let tri = vec![[0.0, 0.0], [2.0, 0.0], [2.0, 3.0]];
    let mut commands = vec![Command::AddPart {
        name: "MP".into(),
        parent: None,
    }];
    for name in ["MA", "MB"] {
        commands.push(Command::AddMesh {
            name: name.into(),
            part: "MP".into(),
            positions: tri.clone(),
            uvs: vec![[0.0, 0.0]; 3],
            indices: vec![0, 1, 2],
        });
    }
    for command in commands {
        assert!(editor.submit(&ctx, command));
    }
    // A warp around MA, then both meshes are put under it with one click.
    editor
        .view
        .set_selection(Some(Selection::Mesh("MA".into())));
    assert!(editor.run_action(&ctx, "deformer.create-warp"));
    let steps = |e: &Editor| e.doc.as_ref().unwrap().dispatcher.log().len();
    let base = steps(&editor);
    editor.apply_tree_out(
        &ctx,
        tree::Out::Reparent(
            vec![Target::Mesh("MA".into()), Target::Mesh("MB".into())],
            Some("Warp".into()),
        ),
    );
    assert_eq!(steps(&editor), base + 1, "one undo step for both");
    let parent_of = |e: &Editor, n: &str| {
        let m = e.doc.as_ref().unwrap().dispatcher.model();
        m.meshes().get(m.meshes().find(n).unwrap()).unwrap().parent
    };
    assert!(parent_of(&editor, "MA").is_some() && parent_of(&editor, "MB").is_some());
    // Deleting the warp frees the meshes instead of being refused.
    let before = steps(&editor);
    editor.delete_items(&ctx, &[Selection::Warp("Warp".into())]);
    assert_eq!(steps(&editor), before + 1);
    assert!(parent_of(&editor, "MA").is_none() && parent_of(&editor, "MB").is_none());
    let model = editor.doc.as_ref().unwrap().dispatcher.model();
    assert!(model.warps().find("Warp").is_none() && model.validate().is_empty());
}

#[test]
fn the_deformer_keys_wrap_the_selection_and_undo_in_one_step() {
    use crate::view::Selection;
    use tsukumoe_core::command::Command;
    let mut editor = open_minimal();
    let ctx = Context::default();
    for command in [
        Command::AddPart {
            name: "DefPart".into(),
            parent: None,
        },
        Command::AddMesh {
            name: "DefMesh".into(),
            part: "DefPart".into(),
            positions: vec![[0.0, 0.0], [2.0, 0.0], [2.0, 3.0]],
            uvs: vec![[0.0, 0.0]; 3],
            indices: vec![0, 1, 2],
        },
    ] {
        assert!(editor.submit(&ctx, command));
    }
    let steps = |e: &Editor| e.doc.as_ref().unwrap().dispatcher.log().len();
    let base = steps(&editor);
    // Nothing selected: a message and no command.
    assert!(editor.run_action(&ctx, "deformer.create-warp"));
    assert_eq!(steps(&editor), base);
    // A mesh selected: one command, the warp is selected and the tool switches.
    editor
        .view
        .set_selection(Some(Selection::Mesh("DefMesh".into())));
    editor.deformer_tool.grid = (2, 3);
    editor.deformer_tool.grid_auto = false;
    assert!(editor.run_action(&ctx, "deformer.create-warp"));
    assert_eq!(steps(&editor), base + 1);
    assert_eq!(
        editor.view.selection(),
        Some(&Selection::Warp("Warp".into()))
    );
    assert_eq!(editor.view.tool, Tool::Deformer);
    let d = &mut editor.doc.as_mut().unwrap().dispatcher;
    assert_eq!(
        d.name_of(base).as_deref(),
        Some("deformer_create_warp: Warp")
    );
    let warp = d.model().warps().find("Warp").unwrap();
    assert_eq!(d.model().warps().get(warp).unwrap().base_points.len(), 12);
    assert!(d.undo());
    assert!(d.model().warps().find("Warp").is_none());
    // Several meshes selected: one warp around all of them, one undo step.
    assert!(editor.submit(
        &ctx,
        Command::AddMesh {
            name: "DefMesh2".into(),
            part: "DefPart".into(),
            positions: vec![[8.0, 0.0], [10.0, 0.0], [10.0, 3.0]],
            uvs: vec![[0.0, 0.0]; 3],
            indices: vec![0, 1, 2],
        }
    ));
    editor
        .view
        .select_meshes(vec!["DefMesh".into(), "DefMesh2".into()]);
    let before = steps(&editor);
    assert!(editor.run_action(&ctx, "deformer.create-warp"));
    assert_eq!(steps(&editor), before + 1);
    let d = &mut editor.doc.as_mut().unwrap().dispatcher;
    let warp = d.model().warps().find("Warp").unwrap();
    let mesh_parent = |d: &crate::dispatcher::Dispatcher, n: &str| {
        let id = d.model().meshes().find(n).unwrap();
        d.model().meshes().get(id).unwrap().parent
    };
    use tsukumoe_core::rig::DeformerRef;
    assert_eq!(mesh_parent(d, "DefMesh"), Some(DeformerRef::Warp(warp)));
    assert_eq!(mesh_parent(d, "DefMesh2"), Some(DeformerRef::Warp(warp)));
    let grid = &d.model().warps().get(warp).unwrap().base_points;
    assert!(grid[0][0] < 0.0 && grid.last().unwrap()[0] > 10.0);
    assert!(d.undo());
    assert_eq!(mesh_parent(d, "DefMesh"), None);
    assert_eq!(mesh_parent(d, "DefMesh2"), None);
    // A part selected: the rotation deformer wraps the meshes under it.
    editor
        .view
        .set_selection(Some(Selection::Part("DefPart".into())));
    assert!(editor.run_action(&ctx, "deformer.create-rotation"));
    assert_eq!(
        editor.view.selection(),
        Some(&Selection::Rotation("Rotation".into()))
    );
    let d = &editor.doc.as_ref().unwrap().dispatcher;
    let mesh = d.model().meshes().find("DefMesh").unwrap();
    assert!(d.model().meshes().get(mesh).unwrap().parent.is_some());
}

#[test]
fn the_tree_renames_deletes_duplicates_and_moves_through_the_one_door() {
    use crate::tree_model::Kind;
    use tsukumoe_core::command::Command;
    let mut editor = open_minimal();
    let ctx = Context::default();
    for command in [
        Command::AddPart {
            name: "TreeA".into(),
            parent: None,
        },
        Command::AddPart {
            name: "TreeB".into(),
            parent: Some("TreeA".into()),
        },
        Command::AddMesh {
            name: "TreeMesh".into(),
            part: "TreeB".into(),
            positions: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            uvs: vec![[0.0, 0.0]; 3],
            indices: vec![0, 1, 2],
        },
    ] {
        assert!(editor.submit(&ctx, command));
    }
    let steps = |e: &Editor| e.doc.as_ref().unwrap().dispatcher.log().len();
    let model = |e: &Editor| {
        let d = &e.doc.as_ref().unwrap().dispatcher;
        (
            d.model().meshes().find("TreeMesh").is_some(),
            d.model().parts().find("TreeB").is_some(),
        )
    };
    let base = steps(&editor);
    // Rename: one step, named, and the selection follows.
    editor.view.select_only(Selection::Mesh("TreeMesh".into()));
    editor.apply_tree_out(
        &ctx,
        tree::Out::Rename {
            kind: Kind::Mesh,
            from: "TreeMesh".into(),
            to: "Renamed".into(),
        },
    );
    assert_eq!(steps(&editor), base + 1);
    assert_eq!(
        editor.view.selection(),
        Some(&Selection::Mesh("Renamed".into()))
    );
    let d = &editor.doc.as_ref().unwrap().dispatcher;
    assert_eq!(
        d.name_of(base).as_deref(),
        Some("tree_rename: TreeMesh -> Renamed")
    );
    // A rename says once that outside users of the old name are not updated.
    assert!(!editor.toasts.is_empty());
    // A taken name is refused and the model stays.
    editor.apply_tree_out(
        &ctx,
        tree::Out::Rename {
            kind: Kind::Part,
            from: "TreeB".into(),
            to: "TreeA".into(),
        },
    );
    assert_eq!(steps(&editor), base + 1);
    // Duplicate: the copy is selected, one step.
    editor.apply_tree_out(
        &ctx,
        tree::Out::Duplicate(vec![Selection::Mesh("Renamed".into())]),
    );
    assert_eq!(steps(&editor), base + 2);
    assert_eq!(
        editor.view.selection(),
        Some(&Selection::Mesh("Renamed.copy".into()))
    );
    // Move to another part.
    editor.apply_tree_out(
        &ctx,
        tree::Out::SetPart(Selection::Mesh("Renamed.copy".into()), Some("TreeA".into())),
    );
    assert_eq!(steps(&editor), base + 3);
    // A part with something under it asks first; nothing goes until it is confirmed.
    editor.apply_tree_out(
        &ctx,
        tree::Out::Delete(vec![Selection::Part("TreeB".into())]),
    );
    assert!(matches!(
        &editor.dialog,
        Some(Dialog::Confirm(p)) if p.kind == crate::confirm::Kind::Tree && p.count == Some(2)
    ));
    assert_eq!(steps(&editor), base + 3);
    assert_eq!(model(&editor), (false, true));
    editor.delete_items(&ctx, &[Selection::Part("TreeB".into())]);
    assert_eq!(steps(&editor), base + 4);
    assert!(editor.view.selection().is_none());
    let d = &mut editor.doc.as_mut().unwrap().dispatcher;
    assert_eq!(d.name_of(base + 3).as_deref(), Some("tree_delete: TreeB"));
    // One undo brings the part and its mesh back.
    assert!(d.undo());
    assert!(
        d.model().parts().find("TreeB").is_some() && d.model().meshes().find("Renamed").is_some()
    );
    assert!(d.model().validate().is_empty());
    // A mesh asks too, and goes with the yes; switched off, it goes at once.
    editor.dialog = None;
    editor.apply_tree_out(
        &ctx,
        tree::Out::Delete(vec![Selection::Mesh("Renamed.copy".into())]),
    );
    assert!(matches!(editor.dialog, Some(Dialog::Confirm(_))));
    editor.dialog = None;
    editor.confirm.set(crate::confirm::Kind::Tree, false);
    editor.apply_tree_out(
        &ctx,
        tree::Out::Delete(vec![Selection::Mesh("Renamed.copy".into())]),
    );
    assert!(editor.dialog.is_none());
    // The undone step is replaced by the new one.
    let d = &editor.doc.as_ref().unwrap().dispatcher;
    assert_eq!(
        d.name_of(d.log().len() - 1).as_deref(),
        Some("tree_delete: Renamed.copy")
    );
}

#[test]
fn a_deletion_asks_until_its_kind_is_switched_off_and_that_is_saved() {
    let dir = std::env::temp_dir().join(format!("tsukumoe-app-confirm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut editor = open_minimal();
    editor.settings_dir = Some(dir.clone());
    let ctx = Context::default();
    let create = |e: &mut Editor| {
        let op = crate::param_ops::create_parameter(e.doc.as_ref().unwrap().dispatcher.model());
        e.apply_parameter_out(&ctx, parameters::Out::Op(op));
    };
    let delete = |e: &mut Editor| {
        let op =
            crate::param_ops::delete_parameter(e.doc.as_ref().unwrap().dispatcher.model(), "Param")
                .unwrap();
        e.apply_parameter_out(
            &ctx,
            parameters::Out::Confirm(crate::confirm::Kind::Parameter, "Param".into(), op),
        );
    };
    let steps = |e: &Editor| e.doc.as_ref().unwrap().dispatcher.log().len();
    create(&mut editor);
    let base = steps(&editor);
    delete(&mut editor);
    assert!(matches!(
        &editor.dialog,
        Some(Dialog::Confirm(p)) if p.kind == crate::confirm::Kind::Parameter
    ));
    assert_eq!(steps(&editor), base);
    // Switched off: it goes at once, and the choice survives a restart.
    editor.dialog = None;
    editor.confirm.set(crate::confirm::Kind::Parameter, false);
    editor.save_confirm(&ctx);
    delete(&mut editor);
    assert!(editor.dialog.is_none());
    assert_eq!(steps(&editor), base + 1);
    let again = Editor::new(Some(dir.clone()));
    assert!(
        !again.confirm.asks(crate::confirm::Kind::Parameter)
            && again.confirm.asks(crate::confirm::Kind::Tree)
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_panel_actions_bring_a_panel_to_the_front_in_this_workspace_only() {
    use crate::workspace::PANELS;
    let ctx = Context::default();
    let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
    out.textures_delta.clear();
    let mut editor = Editor::new(None);
    for id in PANELS {
        assert!(editor.run_action(&ctx, &format!("panel.show.{id}")), "{id}");
        let layout = editor.layouts.current(editor.workspace);
        assert!(layout.is_visible(id), "{id} shows after its action");
    }
    // A tab group shows one tab at a time: selecting one hides the other.
    editor.run_action(&ctx, "panel.show.parameters");
    editor.run_action(&ctx, "panel.show.keys");
    let layout = editor.layouts.current(editor.workspace);
    assert!(layout.is_visible("keys") && !layout.is_visible("parameters"));
    // The menu says so too.
    let entries = editor.menu_entries(&ctx);
    let checked = |action: &str| {
        fn find(entries: &[menu::Entry], action: &str) -> Option<Option<bool>> {
            entries.iter().find_map(|e| match e {
                menu::Entry::Item {
                    action: a, checked, ..
                } if a == action => Some(*checked),
                menu::Entry::Sub { entries, .. } => find(entries, action),
                _ => None,
            })
        }
        find(&entries, action).flatten()
    };
    assert_eq!(checked("panel.show.keys"), Some(true));
    assert_eq!(checked("panel.show.parameters"), Some(false));
    // Re-triggering an open strip panel toggles it closed.
    editor.run_action(&ctx, "panel.show.history");
    assert!(editor.layouts.current(editor.workspace).is_visible("history"));
    editor.run_action(&ctx, "panel.show.history");
    assert!(!editor.layouts.current(editor.workspace).is_visible("history"));
    // The other workspace keeps its own layout.
    let other = Workspace::ALL
        .iter()
        .copied()
        .find(|w| *w != editor.workspace)
        .unwrap();
    let before = editor.layouts.current(other).clone();
    editor.run_action(&ctx, "panel.show.history");
    assert_eq!(*editor.layouts.current(other), before);
    // A layout that lacks the panel gets it in the right strip.
    let layout = editor.layouts.current_mut(editor.workspace);
    layout.remove("bones");
    assert!(!layout.contains("bones"));
    editor.run_action(&ctx, "panel.show.bones");
    let layout = editor.layouts.current(editor.workspace);
    assert!(layout.right.panels.contains(&"bones".to_owned()) && layout.is_visible("bones"));
    // An unknown panel is not an action.
    assert!(!editor.run_action(&ctx, "panel.show.nope"));
}

#[test]
fn the_tab_style_is_chosen_from_the_menu_and_kept_in_the_settings() {
    let dir = scratch("tab-style");
    let ctx = Context::default();
    let mut editor = Editor::new(Some(dir.clone()));
    assert_eq!(editor.tab_style, TabStyle::Full);
    assert!(editor.run_action(&ctx, "view.tab-style.compact"));
    assert_eq!(editor.tab_style, TabStyle::Compact);
    // A new editor reads it back.
    assert_eq!(Editor::new(Some(dir.clone())).tab_style, TabStyle::Compact);
    assert!(editor.run_action(&ctx, "view.tab-style.full"));
    assert_eq!(Editor::new(Some(dir.clone())).tab_style, TabStyle::Full);
    // A damaged setting gives the default.
    crate::settings::write(&dir, STATE_FILE, r#"{"tab_style":"wide"}"#).unwrap();
    assert_eq!(Editor::new(Some(dir.clone())).tab_style, TabStyle::Full);
    assert!(!editor.run_action(&ctx, "view.tab-style.wide"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_tree_state_is_saved_per_workspace_and_comes_back() {
    use crate::tree_model::{Kind, Sort};
    let dir = scratch("tree-state");
    let ctx = Context::default();
    let mut editor = Editor::new(Some(dir.clone()));
    editor.view.parts.filter = "eye".into();
    editor.view.parts.sort = Sort::Name;
    editor.view.deformers.toggle_kind(Kind::Rotation);
    editor.save_trees(&ctx);
    // The other workspace has its own state, starting from the default.
    let other = Workspace::ALL
        .iter()
        .copied()
        .find(|w| *w != editor.workspace)
        .unwrap();
    let first = editor.workspace;
    editor.switch_workspace(other);
    assert_eq!(editor.view.parts.filter, "");
    editor.view.parts.hidden_only = true;
    editor.save_trees(&ctx);
    editor.switch_workspace(first);
    assert_eq!(editor.view.parts.filter, "eye");
    assert!(!editor.view.parts.hidden_only);
    // A new editor reads both back.
    let mut again = Editor::new(Some(dir.clone()));
    assert_eq!(again.workspace, first);
    assert_eq!(again.view.parts.filter, "eye");
    assert_eq!(again.view.parts.sort, Sort::Name);
    assert!(again.view.deformers.kinds.contains(&Kind::Rotation));
    again.switch_workspace(other);
    assert!(again.view.parts.hidden_only && again.view.parts.filter.is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn closed_folders_survive_opening_a_project_and_forget_names_that_are_gone() {
    let dir = scratch("tree-folders");
    let ctx = Context::default();
    let mut editor = open_minimal();
    editor.settings_dir = Some(dir.clone());
    // `Fold` is a part with a part in it; `Gone` does not exist.
    for (name, parent) in [("Fold", None), ("Inside", Some("Fold"))] {
        assert!(editor.submit(
            &ctx,
            tsukumoe_core::command::Command::AddPart {
                name: name.into(),
                parent: parent.map(Into::into),
            }
        ));
    }
    editor.view.parts.set_open("p:Fold", false);
    editor.view.parts.set_open("p:Gone", false);
    editor.save_trees(&ctx);
    assert!(editor.view.parts.collapsed.contains("p:Fold"));
    assert!(!editor.view.parts.collapsed.contains("p:Gone"));
    // Reopening the project keeps what was closed.
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tsukumoe-format/tests/fixtures/minimal");
    // (The reopened project has no `Fold`, so the closed state goes with it.)
    editor.view.parts.set_open("p:Face", false);
    editor.open(&path).unwrap();
    assert!(editor.view.parts.collapsed.contains("p:Face"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_damaged_tree_file_gives_the_defaults_without_failing() {
    let dir = scratch("tree-damaged");
    for text in [
        "",
        "not json",
        "[1,2]",
        r#"{"modeling":7,"animation":{"parts":{"sort":"x"}}}"#,
    ] {
        crate::settings::write(&dir, TREE_FILE, text).unwrap();
        let editor = Editor::new(Some(dir.clone()));
        assert!(editor.view.parts.collapsed.is_empty() && editor.view.parts.filter.is_empty());
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn reset_puts_the_selected_deformers_back_in_one_step_and_says_when_there_is_nothing_to_do() {
    use tsukumoe_core::command::{Command, RotationBase};
    let mut editor = open_minimal();
    let ctx = Context::default();
    for command in [
        Command::AddPart {
            name: "ResetPart".into(),
            parent: None,
        },
        Command::AddWarpDeformer {
            name: "ResetWarp".into(),
            part: "ResetPart".into(),
            parent: None,
            rows: 1,
            columns: 1,
            base_points: vec![[0.0, 0.0], [2.0, 0.0], [0.0, 2.0], [2.0, 2.0]],
        },
        // Bent after it was made: a reset goes back to the made grid.
        Command::SetWarpBasePoints {
            name: "ResetWarp".into(),
            points: vec![[0.0, 0.0], [2.0, 0.3], [0.0, 2.0], [2.0, 2.0]],
        },
        Command::AddRotationDeformer {
            name: "ResetTurn".into(),
            part: "ResetPart".into(),
            parent: None,
            base: RotationBase {
                origin: [1.0, 1.0],
                angle_degrees: 25.0,
                scale: 1.0,
                reflect_x: false,
                reflect_y: false,
            },
        },
    ] {
        assert!(editor.submit(&ctx, command));
    }
    let steps = |e: &Editor| e.doc.as_ref().unwrap().dispatcher.log().len();
    let base = steps(&editor);
    // Nothing selected: a message, no step.
    assert!(editor.run_action(&ctx, "deformer.reset"));
    assert_eq!(steps(&editor), base);
    // Both selected: one step.
    editor.view.select_all(vec![
        Selection::Warp("ResetWarp".into()),
        Selection::Rotation("ResetTurn".into()),
    ]);
    assert!(editor.run_action(&ctx, "deformer.reset"));
    assert_eq!(steps(&editor), base + 1);
    let d = &mut editor.doc.as_mut().unwrap().dispatcher;
    assert_eq!(d.name_of(base).as_deref(), Some("deformer_reset: 2 items"));
    let turn = d
        .model()
        .rotations()
        .get(d.model().rotations().find("ResetTurn").unwrap())
        .unwrap();
    assert_eq!(
        (turn.base.angle_degrees, turn.base.origin),
        (0.0, [1.0, 1.0])
    );
    let warp = d
        .model()
        .warps()
        .get(d.model().warps().find("ResetWarp").unwrap())
        .unwrap();
    assert_eq!(warp.base_points[1], [2.0, 0.0]);
    // Reset again: already initial, so nothing happens.
    assert!(editor.run_action(&ctx, "deformer.reset"));
    assert_eq!(steps(&editor), base + 1);
    // The tree's menu asks the same way.
    let d = &mut editor.doc.as_mut().unwrap().dispatcher;
    assert!(d.undo());
    editor.apply_tree_out(
        &ctx,
        tree::Out::Reset(vec![Selection::Warp("ResetWarp".into())]),
    );
    assert_eq!(steps(&editor), base + 1);
    let d = &editor.doc.as_ref().unwrap().dispatcher;
    assert_eq!(
        d.name_of(base).as_deref(),
        Some("deformer_reset: ResetWarp")
    );
}

#[test]
fn moving_an_axis_is_one_named_step_that_keeps_the_children_and_a_failure_says_why() {
    use tsukumoe_core::command::{Command, RotationBase};
    let mut editor = open_minimal();
    let ctx = Context::default();
    for command in [
        Command::AddPart {
            name: "AxisPart".into(),
            parent: None,
        },
        Command::AddRotationDeformer {
            name: "AxisRot".into(),
            part: "AxisPart".into(),
            parent: None,
            base: RotationBase {
                origin: [1.0, 1.0],
                angle_degrees: 30.0,
                scale: 1.0,
                reflect_x: false,
                reflect_y: false,
            },
        },
        Command::AddMesh {
            name: "AxisMesh".into(),
            part: "AxisPart".into(),
            positions: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            uvs: vec![[0.0, 0.0]; 3],
            indices: vec![0, 1, 2],
        },
        Command::SetMeshParent {
            name: "AxisMesh".into(),
            parent: Some("AxisRot".into()),
        },
    ] {
        assert!(editor.submit(&ctx, command));
    }
    let steps = |e: &Editor| e.doc.as_ref().unwrap().dispatcher.log().len();
    let base = steps(&editor);
    let drawn = |e: &Editor| {
        let m = e.doc.as_ref().unwrap().dispatcher.model();
        let mesh = m
            .meshes()
            .get(m.meshes().find("AxisMesh").unwrap())
            .unwrap();
        let space = tsukumoe_core::deformer_space::Space::of(m, mesh.parent).unwrap();
        mesh.positions
            .iter()
            .map(|&p| space.point_to_world(p))
            .collect::<Vec<_>>()
    };
    let before = drawn(&editor);
    editor.move_axis(&ctx, "AxisRot", [3.0, 0.5]);
    assert_eq!(steps(&editor), base + 1);
    let d = &editor.doc.as_ref().unwrap().dispatcher;
    assert_eq!(
        d.name_of(base).as_deref(),
        Some("deformer_move_axis: AxisRot")
    );
    for (a, b) in before.iter().zip(drawn(&editor)) {
        assert!((a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3);
    }
    // An unknown rotation: a message, no step.
    editor.move_axis(&ctx, "Nope", [0.0, 0.0]);
    assert_eq!(steps(&editor), base + 1);
}

#[test]
fn every_menu_action_is_a_known_action() {
    let ctx = Context::default();
    let mut editor = open_minimal();
    for action in crate::mesh_tool::MENU_ACTIONS {
        assert!(editor.run_action(&ctx, action), "{action}");
    }
    for action in crate::deformer_tool::MENU_ACTIONS {
        assert!(actions::ACTIONS.contains(&action), "{action}");
        assert!(editor.run_action(&ctx, action), "{action}");
    }
}

#[test]
fn a_shortcut_runs_its_action_and_tools_switch() {
    use tsukumoe_core::command::Command;
    let mut editor = open_minimal();
    let ctx = Context::default();
    assert!(editor.submit(
        &ctx,
        Command::AddPart {
            name: "P".into(),
            parent: None
        }
    ));
    let mut h = harness(editor);
    h.run();
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
    h.run();
    assert!(
        !h.state().doc.as_ref().unwrap().dispatcher.can_undo(),
        "Mod+Z undid it"
    );
    h.key_press(egui::Key::M);
    h.run();
    assert_eq!(h.state().view.tool, Tool::Mesh);
    h.state_mut().run_action(&ctx, "nonsense.action");
}

fn frame(ctx: &Context, events: Vec<egui::Event>, mut f: impl FnMut(&Context)) {
    let input = egui::RawInput {
        events,
        ..Default::default()
    };
    let mut out = ctx.run_ui(input, |ui| f(ui.ctx()));
    out.textures_delta.clear();
}

#[test]
fn the_pie_menu_opens_on_its_key_and_releasing_toward_an_item_runs_it() {
    let ctx = Context::default();
    let mut editor = Editor::new(None);
    editor.pie_config = PieConfig::from_json(
        r#"{"items":[{"action":"tool.mesh-edit"},{"action":"tool.deformer"},{"action":"tool.select"},{"action":"edit.redo"}]}"#,
    );
    let at = egui::pos2(400.0, 400.0);
    frame(&ctx, vec![egui::Event::PointerMoved(at)], |ctx| {
        editor.run_action(ctx, "view.pie-menu");
        editor.pie_frame(ctx);
    });
    assert!(editor.pie.is_some(), "open while the key is held");
    // release straight up: the first item
    let key = |pressed| egui::Event::Key {
        key: egui::Key::Q,
        physical_key: Some(egui::Key::Q),
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    frame(
        &ctx,
        vec![
            egui::Event::PointerMoved(at + egui::vec2(0.0, -60.0)),
            key(false),
        ],
        |ctx| {
            editor.pie_frame(ctx);
        },
    );
    assert!(editor.pie.is_none());
    assert_eq!(editor.view.tool, Tool::Mesh);
    // releasing at the center cancels without running anything
    editor.view.tool = Tool::Select;
    frame(&ctx, vec![egui::Event::PointerMoved(at)], |ctx| {
        editor.run_action(ctx, "view.pie-menu");
        editor.pie_frame(ctx);
    });
    frame(&ctx, vec![key(false)], |ctx| editor.pie_frame(ctx));
    assert!(editor.pie.is_none());
    assert_eq!(editor.view.tool, Tool::Select);
}

#[test]
fn a_repeated_key_press_does_not_move_the_open_pie_menu() {
    let ctx = Context::default();
    let mut editor = Editor::new(None);
    editor.pie_config = PieConfig::from_json(
        r#"{"items":[{"action":"tool.mesh-edit"},{"action":"tool.deformer"},{"action":"tool.select"},{"action":"edit.redo"}]}"#,
    );
    let at = egui::pos2(400.0, 400.0);
    frame(&ctx, vec![egui::Event::PointerMoved(at)], |ctx| {
        editor.run_action(ctx, "view.pie-menu");
        editor.pie_frame(ctx);
    });
    // the key repeats while the pointer is elsewhere
    let away = at + egui::vec2(300.0, 0.0);
    frame(&ctx, vec![egui::Event::PointerMoved(away)], |ctx| {
        editor.run_action(ctx, "view.pie-menu");
        editor.pie_frame(ctx);
    });
    // straight up from where it first opened still picks the first item
    let release = egui::Event::Key {
        key: egui::Key::Q,
        physical_key: Some(egui::Key::Q),
        pressed: false,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    frame(
        &ctx,
        vec![
            egui::Event::PointerMoved(at + egui::vec2(0.0, -60.0)),
            release,
        ],
        |ctx| editor.pie_frame(ctx),
    );
    assert_eq!(editor.view.tool, Tool::Mesh);
}

#[test]
fn user_key_assignments_are_saved_and_restored() {
    let dir = scratch("keymap");
    let ctx = Context::default();
    let mut editor = Editor::new(Some(dir.clone()));
    editor.keymap.bind("edit.undo", None, "Mod+Y").unwrap();
    editor.save_keymap(&ctx);
    let again = Editor::new(Some(dir.clone()));
    assert_eq!(
        again.keymap.keys_text("edit.undo", None).as_deref(),
        Some("Mod+Y")
    );
    // a damaged file falls back to the preset
    settings::write(&dir, KEYMAP_FILE, "{").unwrap();
    let broken = Editor::new(Some(dir.clone()));
    assert_eq!(
        broken.keymap.keys_text("edit.undo", None).as_deref(),
        Some("Mod+Z")
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn opening_a_missing_project_reports_and_keeps_going() {
    let mut editor = Editor::new(None);
    assert!(editor.open(Path::new("/no/such")).is_err());
    assert!(editor.doc.is_none() && editor.recent.paths().is_empty());
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../tsukumoe-format/tests/fixtures/minimal")
}

fn with_fake(settings: Option<PathBuf>) -> (Editor, crate::picker::Fake, Context) {
    let mut editor = Editor::new(settings);
    let fake = crate::picker::Fake::default();
    editor.picker = Box::new(fake.clone());
    (editor, fake, Context::default())
}

fn run(editor: &mut Editor, ctx: &Context, action: &str) {
    assert!(editor.run_action(ctx, action));
    editor.process_pending(ctx, None);
}

#[test]
fn a_cancelled_dialog_does_nothing() {
    let (mut editor, fake, ctx) = with_fake(None);
    for action in [
        "file.new",
        "file.new-from-psd",
        "file.open",
        "file.open-folder",
    ] {
        run(&mut editor, &ctx, action);
    }
    assert!(editor.doc.is_none() && editor.dialog.is_none());
    assert!(editor.last_dir.is_none());
    assert_eq!(
        fake.0.borrow().requests.len(),
        4,
        "new-from-psd stops after the PSD"
    );
}

#[test]
fn new_project_creates_opens_and_remembers_the_folder() {
    let dir = scratch("newproj");
    std::fs::create_dir_all(&dir).unwrap();
    let (mut editor, fake, ctx) = with_fake(Some(dir.join("settings")));
    fake.answer(dir.join("p"));
    run(&mut editor, &ctx, "file.new");
    let doc = editor.doc.as_ref().unwrap();
    assert!(doc.dispatcher.model().meshes().is_empty());
    assert!(dir.join("p/manifest.json").is_file());
    assert_eq!(
        fake.0.borrow().requests[0].kind,
        crate::picker::PickKind::NewFolder
    );
    assert_eq!(editor.last_dir.as_deref(), Some(dir.join("p").as_path()));
    // The next dialog starts there, also after a restart.
    fake.answer(dir.join("p2"));
    run(&mut editor, &ctx, "file.new");
    assert_eq!(
        fake.0.borrow().requests[1].start_dir.as_deref(),
        Some(dir.join("p").as_path())
    );
    let again = Editor::new(Some(dir.join("settings")));
    assert_eq!(again.last_dir, editor.last_dir);
}

#[test]
fn a_folder_that_is_not_empty_is_refused_and_nothing_changes() {
    let dir = scratch("newfull");
    std::fs::create_dir_all(dir.join("full")).unwrap();
    std::fs::write(dir.join("full/keep.txt"), b"x").unwrap();
    let (mut editor, fake, ctx) = with_fake(None);
    editor.open(&fixture()).unwrap();
    fake.answer(dir.join("full"));
    run(&mut editor, &ctx, "file.new");
    assert_eq!(editor.doc.as_ref().unwrap().name(), "minimal");
    assert_eq!(std::fs::read_dir(dir.join("full")).unwrap().count(), 1);
}

#[test]
fn open_save_and_import_use_the_picked_paths() {
    let dir = scratch("picked");
    std::fs::create_dir_all(&dir).unwrap();
    let (mut editor, fake, ctx) = with_fake(None);
    fake.answer(fixture());
    run(&mut editor, &ctx, "file.open-folder");
    assert_eq!(editor.doc.as_ref().unwrap().name(), "minimal");
    assert_eq!(
        fake.0.borrow().requests[0].kind,
        crate::picker::PickKind::OpenFolder
    );
    // Save as: the archive gets its extension; as folder: a folder even with a dot.
    fake.answer(dir.join("saved"));
    run(&mut editor, &ctx, "file.save-as");
    assert!(dir.join("saved.tsukumoe").is_file());
    fake.answer(dir.join("f.v1"));
    run(&mut editor, &ctx, "file.save-as-folder");
    assert!(dir.join("f.v1/manifest.json").is_file());
    // Export: the runtime file gets its extension and the project stays as saved.
    fake.answer(dir.join("out"));
    run(&mut editor, &ctx, "file.export");
    let tmod = std::fs::read(dir.join("out.tmod")).unwrap();
    assert!(!tmod.is_empty());
    assert!(!editor.doc.as_ref().unwrap().dirty());
    // Import PSD: the dialog opens on the picked file.
    fake.answer(dir.join("x.psd"));
    run(&mut editor, &ctx, "file.import-psd");
    let Some(Dialog::PsdImport(state)) = &editor.dialog else {
        panic!("no import dialog");
    };
    assert!(state.path.ends_with("x.psd"));
    // Saving needs a project.
    let (mut none, fake, ctx) = with_fake(None);
    fake.answer(dir.join("y"));
    run(&mut none, &ctx, "file.save-as");
    run(&mut none, &ctx, "file.import-psd");
    run(&mut none, &ctx, "file.export");
    assert!(fake.0.borrow().requests.is_empty());
}

#[test]
fn an_export_packs_the_textures_and_says_so() {
    use tsukumoe_core::command::Command;
    let dir = scratch("atlas-export");
    std::fs::create_dir_all(&dir).unwrap();
    let ctx = Context::default();
    let mut editor = open_minimal();
    // Four meshes with a texture each, added to the project's files.
    let mut commands = vec![Command::AddPart {
        name: "Q".into(),
        parent: None,
    }];
    for i in 0..4u32 {
        commands.push(Command::AddMesh {
            name: format!("T{i}"),
            part: "Q".into(),
            positions: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
            indices: vec![0, 1, 2, 0, 2, 3],
        });
        commands.push(Command::SetMeshTexture {
            name: format!("T{i}"),
            texture: i,
        });
    }
    for c in commands {
        assert!(editor.submit(&ctx, c));
    }
    for i in 0..4 {
        let png = tsukumoe_psd::Image {
            width: 8,
            height: 8,
            rgba: vec![40 * (i as u8 + 1); 8 * 8 * 4],
        }
        .to_png()
        .unwrap();
        editor
            .doc
            .as_mut()
            .unwrap()
            .put_file(&format!("textures/t{i}.png"), png);
    }
    let report = editor.export_runtime(&dir.join("packed.tmod")).unwrap();
    assert!(report.after < report.before, "{report:?}");
    editor.options.atlas = false;
    let plain = editor.export_runtime(&dir.join("plain.tmod")).unwrap();
    assert_eq!(plain.before, plain.after);
}

fn psd_file(dir: &Path) -> PathBuf {
    use tsukumoe_psd::writer::{LayerSpec, Node, PsdSpec, write};
    let layer = Node::Layer(LayerSpec::solid("bg", 0, 0, 8, 8, [1, 2, 3, 255]));
    let file = dir.join("a.psd");
    std::fs::write(&file, write(&PsdSpec::new(8, 8, vec![layer]))).unwrap();
    file
}

#[test]
fn a_new_project_from_a_psd_imports_in_one_step_or_leaves_nothing() {
    let dir = scratch("fromps");
    std::fs::create_dir_all(&dir).unwrap();
    let psd = psd_file(&dir);
    let (mut editor, fake, ctx) = with_fake(None);
    editor.open(&fixture()).unwrap();

    // Confirmed: one undo reverts the import; the project folder stays.
    fake.answer(&psd);
    fake.answer(dir.join("p"));
    run(&mut editor, &ctx, "file.new-from-psd");
    let Some(Dialog::PsdImport(mut state)) = editor.dialog.take() else {
        panic!("no import dialog");
    };
    state.load_blocking(editor.doc.as_ref().unwrap());
    state.confirm(editor.doc.as_mut().unwrap()).unwrap();
    editor.psd_dialog_closed(&state);
    let doc = editor.doc.as_mut().unwrap();
    assert_eq!(doc.dispatcher.model().meshes().len(), 1);
    assert!(doc.dispatcher.undo());
    assert!(doc.dispatcher.model().meshes().is_empty());
    assert!(editor.stash.is_none() && dir.join("p/manifest.json").is_file());

    // Cancelled: the folder is gone and the earlier project is back.
    let (mut editor, fake, _) = with_fake(None);
    editor.open(&fixture()).unwrap();
    fake.answer(&psd);
    fake.answer(dir.join("q"));
    run(&mut editor, &ctx, "file.new-from-psd");
    assert!(dir.join("q").is_dir());
    let Some(Dialog::PsdImport(state)) = editor.dialog.take() else {
        panic!("no import dialog");
    };
    editor.psd_dialog_closed(&state);
    assert!(!dir.join("q").exists());
    assert_eq!(editor.doc.as_ref().unwrap().name(), "minimal");
}

#[test]
fn export_frames_without_a_picked_motion_writes_nothing() {
    let dir = scratch("frames");
    let (mut editor, fake, ctx) = with_fake(None);
    editor.open(&fixture()).unwrap();
    fake.answer(dir.join("none"));
    run(&mut editor, &ctx, "file.export-frames");
    assert!(!dir.join("none").exists());
}

#[test]
fn unsaved_changes_guard_blocks_replacing_dirty_document() {
    let (mut editor, _fake, ctx) = with_fake(None);
    editor.open(&fixture()).unwrap();
    editor.submit(
        &ctx,
        tsukumoe_core::command::Command::AddPart {
            name: "DirtyPart".into(),
            parent: None,
        },
    );
    assert!(editor.doc.as_ref().unwrap().dirty());
    editor.run_action(&ctx, "file.open");
    assert!(
        matches!(
            editor.dialog,
            Some(Dialog::UnsavedChanges(UnsavedAction::Action(ref a))) if a == "file.open"
        ),
        "expected UnsavedChanges dialog when opening over a dirty document"
    );
}

#[test]
fn panel_destructive_removals_require_confirmation() {
    let (mut editor, _fake, ctx) = with_fake(None);
    editor.open(&fixture()).unwrap();
    editor.submit(
        &ctx,
        tsukumoe_core::command::Command::AddExpression {
            name: "Smile".into(),
            fade_in: 0.2,
            fade_out: 0.2,
        },
    );
    assert!(
        editor
            .doc
            .as_ref()
            .unwrap()
            .dispatcher
            .model()
            .expressions()
            .find("Smile")
            .is_some()
    );

    // Sending a destructive panel command opens Confirm instead of deleting immediately.
    let ran = editor.submit_panel_command(
        &ctx,
        tsukumoe_core::command::Command::RemoveExpression {
            name: "Smile".into(),
        },
        Some("remove_expression: Smile".into()),
    );
    assert!(!ran);
    assert!(
        editor
            .doc
            .as_ref()
            .unwrap()
            .dispatcher
            .model()
            .expressions()
            .find("Smile")
            .is_some()
    );
    let Some(Dialog::Confirm(pending)) = editor.dialog.take() else {
        panic!("expected Confirm dialog for RemoveExpression");
    };
    assert_eq!(pending.kind, crate::confirm::Kind::Tree);
    assert_eq!(pending.what, "Smile");

    // Confirming runs the queued command.
    editor.run_then(&ctx, pending.then);
    assert!(
        editor
            .doc
            .as_ref()
            .unwrap()
            .dispatcher
            .model()
            .expressions()
            .find("Smile")
            .is_none()
    );
}

#[test]
fn deform_path_undo_redo_restores_both_mesh_and_curve_and_tree_can_select_it() {
    let (mut editor, _fake, ctx) = with_fake(None);
    editor.open(&fixture()).unwrap();
    let mesh_name = "TestHair".to_owned();
    let orig_positions = vec![[0.0, 0.0], [2.0, 0.0], [1.0, 2.0]];
    editor.submit(
        &ctx,
        tsukumoe_core::command::Command::AddPart {
            name: "TestPart".into(),
            parent: None,
        },
    );
    editor.submit(
        &ctx,
        tsukumoe_core::command::Command::AddMesh {
            name: mesh_name.clone(),
            part: "TestPart".into(),
            positions: orig_positions.clone(),
            uvs: orig_positions.clone(),
            indices: vec![0, 1, 2],
        },
    );

    // Create a deform path via Deformers panel Out::NewDeformPath.
    editor.apply_tree_out(
        &ctx,
        tree::Out::NewDeformPath(crate::deform_path::PathTarget::Mesh {
            name: mesh_name.clone(),
        }),
    );
    assert_eq!(editor.view.tool, Tool::Path);
    let path_id = editor.path_tool.active_path.expect("active path set");
    let before_pts = vec![[0.0, 0.0], [1.0, 0.0], [2.0, 0.0]];
    let after_pts = vec![[0.0, 0.0], [1.0, 1.5], [2.0, 0.0]];
    editor.view.deform_paths.get_mut(path_id).unwrap().points = before_pts.clone();

    let moved_positions: Vec<[f32; 2]> = orig_positions
        .iter()
        .map(|p| [p[0], p[1] + 0.5])
        .collect();
    let applied = editor.apply_path_deform(
        &ctx,
        crate::deform_path::PathRelease {
            path_id,
            before_points: before_pts.clone(),
            after_points: after_pts.clone(),
            op: Some((
                tsukumoe_core::command::Command::SetMeshPositions {
                    name: mesh_name.clone(),
                    positions: moved_positions.clone(),
                },
                format!("path_deform_mesh: {mesh_name}"),
            )),
        },
    );
    assert!(applied);
    assert_eq!(
        editor.view.deform_paths.get(path_id).unwrap().points,
        after_pts
    );

    // Undo reverts BOTH mesh vertices and curve control points in lockstep.
    assert!(editor.undo());
    let mesh_after_undo = editor
        .doc
        .as_ref()
        .unwrap()
        .dispatcher
        .model()
        .meshes()
        .get(
            editor
                .doc
                .as_ref()
                .unwrap()
                .dispatcher
                .model()
                .meshes()
                .find(&mesh_name)
                .unwrap(),
        )
        .unwrap()
        .positions
        .clone();
    assert_eq!(mesh_after_undo, orig_positions);
    assert_eq!(
        editor.view.deform_paths.get(path_id).unwrap().points,
        before_pts
    );

    // Redo restores BOTH mesh vertices and curve control points.
    assert!(editor.redo());
    let mesh_after_redo = editor
        .doc
        .as_ref()
        .unwrap()
        .dispatcher
        .model()
        .meshes()
        .get(
            editor
                .doc
                .as_ref()
                .unwrap()
                .dispatcher
                .model()
                .meshes()
                .find(&mesh_name)
                .unwrap(),
        )
        .unwrap()
        .positions
        .clone();
    assert_eq!(mesh_after_redo, moved_positions);
    assert_eq!(
        editor.view.deform_paths.get(path_id).unwrap().points,
        after_pts
    );

    // Selecting the path from the Deformers panel switches to Tool::Path and activates it.
    editor.view.tool = Tool::Select;
    editor.path_tool.active_path = None;
    editor.apply_tree_out(&ctx, tree::Out::SelectDeformPath(path_id));
    assert_eq!(editor.view.tool, Tool::Path);
    assert_eq!(editor.path_tool.active_path, Some(path_id));
    assert_eq!(
        editor.view.selection(),
        Some(&Selection::Mesh(mesh_name))
    );
}
