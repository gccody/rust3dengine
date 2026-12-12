//! Tests of editor plugins: discovery, loading, the call envelope (one
//! undo step, roll back and stop on error), the API's guards, inspector
//! sections, gizmos, hooks, dialogs, hot reload and persistence.

use super::*;
use ember_runtime::core::{FieldValue, Script};

const RING: &str = r#"
var runs = 0

fn on_load() {
    editor.add_menu_item("Level/Spawn Ring", "spawn_ring")
    editor.add_command("Spawn ring of objects", "spawn_ring")
}

fn spawn_ring() {
    let root = scene.create("Ring")
    for i in 0..8 {
        let a = float(i) / 8.0 * math.pi() * 2.0
        let e = scene.create_primitive("cube", "Ring Cube", vec3(math.cos(a) * 3.0, 0.5, math.sin(a) * 3.0))
        e.parent = root
    }
    runs += 1
    editor.select(root)
    editor.status(f"spawned ring {runs}")
}

fn run() {
    spawn_ring()
}
"#;

fn project_with(files: &[(&str, &str)]) -> (tempfile::TempDir, EditorCore) {
    let dir = tempfile::tempdir().unwrap();
    // Create the project first, then add the plugins and open it again so
    // they load the way they do for a user.
    drop(EditorCore::open(dir.path(), true).unwrap());
    for (path, text) in files {
        let full = dir.path().join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }
    let core = EditorCore::open(dir.path(), false).unwrap();
    (dir, core)
}

fn status(core: &EditorCore, path: &str) -> PluginStatus {
    core.plugin_list()
        .into_iter()
        .find(|p| p.path == path)
        .map(|p| p.status)
        .unwrap()
}

fn count_named(core: &EditorCore, name: &str) -> usize {
    core.world
        .entities()
        .into_iter()
        .filter(|&e| core.world.name(e) == name)
        .count()
}

#[test]
fn editor_scripts_are_not_offered_for_entities() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    let body = "export var speed: float = 1.0\nfn on_update(dt: float) {\n}\n";
    for p in [
        "scripts/mover.spk",
        "editor/ring_tool.spk",
        "editor/lib/util.spk",
        "addons/door_tools/door_tools.spk",
    ] {
        core.write_script(p, body, true).unwrap();
    }
    let list = core.attachable_scripts();
    assert!(list.contains(&"scripts/mover.spk".to_string()), "{list:?}");
    assert!(list.iter().all(|p| !is_editor_script(p)), "{list:?}");
    assert!(is_editor_script("addons/door_tools/door_tools.spk"));
    assert!(is_editor_script("editor/lib/util.spk"));
    assert!(!is_editor_script("scripts/editor.spk"));
    assert!(!is_editor_script("editor/notes.md"));
}

#[test]
fn plugin_paths_and_names() {
    assert!(is_plugin_path("editor/ring.spk"));
    assert!(is_plugin_path("addons/door_tools/door_tools.spk"));
    assert!(
        !is_plugin_path("editor/lib/util.spk"),
        "subfolders hold libraries"
    );
    assert!(!is_plugin_path("addons/door.spk"));
    assert!(!is_plugin_path("scripts/player.spk"));
    assert!(!is_plugin_path("editor/.hidden.spk"));
    assert!(!is_plugin_path("editor/readme.md"));
    assert_eq!(plugin_name("editor/ring_tool.spk"), "ring_tool");
    assert_eq!(
        plugin_name("addons/door_tools/door_tools.spk"),
        "door_tools"
    );
    assert_eq!(
        plugin_name("addons/door_tools/gizmos.spk"),
        "door_tools/gizmos"
    );
}

#[test]
fn plugins_load_register_menus_and_run_as_one_undo_step() {
    let (_dir, mut core) = project_with(&[("editor/ring.spk", RING)]);
    let list = core.plugin_list();
    assert_eq!(list.len(), 1);
    let p = &list[0];
    assert_eq!(p.status, PluginStatus::Loaded, "{p:?}");
    assert!(p.tool);
    assert_eq!(p.actions.len(), 2);
    assert!(p.actions[0].menu && p.actions[0].label == "Level/Spawn Ring");
    assert!(!p.actions[1].menu);
    // Loading changed nothing.
    assert!(!core.dirty);
    let before = core.world.len();
    let undo_steps = core.history.undo_labels().len();

    core.run_plugin("editor/ring.spk", "spawn_ring").unwrap();
    assert_eq!(core.world.len(), before + 9);
    assert_eq!(count_named(&core, "Ring Cube"), 8);
    let root = core.world.find_by_name("Ring").unwrap();
    assert_eq!(core.world.children(root).len(), 8);
    assert_eq!(core.selection.primary(), Some(root));
    assert_eq!(
        core.history.undo_labels().len(),
        undo_steps + 1,
        "one undo step"
    );
    assert_eq!(core.history.undo_label(), Some("ring: Spawn Ring"));
    assert!(core.dirty);
    assert_eq!(
        core.take_plugin_notices(),
        vec!["spawned ring 1".to_string()]
    );

    core.undo().unwrap();
    assert_eq!(core.world.len(), before, "one undo removes the whole ring");
    core.redo().unwrap();
    assert_eq!(count_named(&core, "Ring Cube"), 8);

    // The plugin keeps its state between calls; `run` is the tool entry.
    core.run_plugin("editor/ring.spk", "run").unwrap();
    assert_eq!(
        core.take_plugin_notices(),
        vec!["spawned ring 2".to_string()]
    );
}

#[test]
fn a_failing_call_is_rolled_back_and_stops_the_plugin() {
    let src = r#"
fn on_load() { editor.add_command("Break", "explode") }
fn explode() {
    scene.create("Half done")
    let xs = [1, 2]
    print(str(xs[5]))
}
"#;
    let (dir, mut core) = project_with(&[("editor/bad.spk", src)]);
    let before = core.world.len();
    let steps = core.history.undo_labels().len();
    let err = core.run_plugin("editor/bad.spk", "explode").unwrap_err();
    assert!(
        err.to_string().contains("out of range") || err.to_string().contains("index"),
        "{err}"
    );
    assert_eq!(core.world.len(), before, "nothing of the failed call stays");
    assert_eq!(core.history.undo_labels().len(), steps, "no undo step");
    assert!(!core.dirty);
    assert!(matches!(
        status(&core, "editor/bad.spk"),
        PluginStatus::Stopped(_)
    ));
    assert!(
        core.log
            .entries()
            .any(|e| e.source == "editor/bad.spk" && e.message.contains("plugin stopped")),
        "the error is in the console"
    );
    // A stopped plugin does not run until restarted.
    assert!(core.run_plugin("editor/bad.spk", "explode").is_err());
    // Fixing the file reloads it (hot reload).
    std::fs::write(
        dir.path().join("editor/bad.spk"),
        "fn on_load() { editor.add_command(\"Fine\", \"fine\") }\nfn fine() { scene.create(\"Fine\") }\n",
    )
    .unwrap();
    assert_eq!(
        core.reload_changed_plugins(),
        vec!["editor/bad.spk".to_string()]
    );
    assert_eq!(status(&core, "editor/bad.spk"), PluginStatus::Loaded);
    core.run_plugin("editor/bad.spk", "fine").unwrap();
    assert!(core.world.find_by_name("Fine").is_some());
}

#[test]
fn infinite_loops_hit_the_budget() {
    let src = "fn run() { var i = 0\n while true { i += 1 } }\n";
    let (_dir, mut core) = project_with(&[("editor/loop.spk", src)]);
    let err = core.run_plugin("editor/loop.spk", "run").unwrap_err();
    assert!(err.to_string().contains("budget"), "{err}");
    assert!(matches!(
        status(&core, "editor/loop.spk"),
        PluginStatus::Stopped(_)
    ));
}

#[test]
fn compile_errors_and_coroutines_are_reported() {
    let (_dir, core) = project_with(&[
        ("editor/broken.spk", "fn run() { scene.creat(\"x\") }\n"),
        ("editor/waits.spk", "fn run() { wait(1.0) }\n"),
        (
            "addons/kit/kit.spk",
            "fn on_load() { world.spawn(\"x\") }\n",
        ),
    ]);
    match status(&core, "editor/broken.spk") {
        PluginStatus::Error(e) => assert!(e.contains("`create`"), "did-you-mean: {e}"),
        s => panic!("{s:?}"),
    }
    match status(&core, "editor/waits.spk") {
        PluginStatus::Error(e) => assert!(e.contains("coroutines"), "{e}"),
        s => panic!("{s:?}"),
    }
    // Game API modules are not part of the editor API.
    assert!(matches!(
        status(&core, "addons/kit/kit.spk"),
        PluginStatus::Error(_)
    ));
}

#[test]
fn setup_hooks_gizmos_and_inspector_without_events_cannot_change_the_scene() {
    let src = r#"
fn on_load() { scene.create("at load") }
"#;
    let (_dir, core) = project_with(&[("editor/load.spk", src)]);
    match status(&core, "editor/load.spk") {
        PluginStatus::Stopped(e) => assert!(e.contains("on_load"), "{e}"),
        s => panic!("{s:?}"),
    }
    assert!(core.world.find_by_name("at load").is_none());
    assert!(!core.dirty);

    let src = r#"
fn on_draw_gizmos() { scene.create("in gizmos") }
"#;
    let (_dir, mut core) = project_with(&[("editor/g.spk", src)]);
    core.update_plugin_gizmos();
    assert!(matches!(
        status(&core, "editor/g.spk"),
        PluginStatus::Stopped(_)
    ));
    assert!(core.world.find_by_name("in gizmos").is_none());
}

#[test]
fn play_mode_refuses_plugin_changes() {
    let (_dir, mut core) = project_with(&[("editor/ring.spk", RING)]);
    core.set_audio_enabled(false);
    core.start_play().unwrap();
    let err = core.run_plugin("editor/ring.spk", "run").unwrap_err();
    assert!(err.to_string().contains("edit mode"), "{err}");
    core.stop_play();
    assert_eq!(status(&core, "editor/ring.spk"), PluginStatus::Loaded);
}

const DOOR_TOOL: &str = r#"
fn on_inspector(e: entity) {
    if not e.has_script("scripts/door.spk") { return }
    gui.section("Door")
    let open = e.get_bool("open")
    var state = "closed"
    var action = "Open door"
    if open {
        state = "open"
        action = "Close door"
    }
    gui.label("State: " + state)
    if gui.button(action) {
        e.set_bool("open", not open)
    }
    let angle = gui.float_field("Open angle", e.get_float("open_angle"))
    if angle != e.get_float("open_angle") {
        e.set_float("open_angle", angle)
    }
}

fn on_draw_gizmos() {
    for e in editor.selection() {
        if e.has_script("scripts/door.spk") {
            gizmo.circle(e.world_position, 1.0, vec3(1, 0.8, 0.2))
        }
    }
}
"#;

const DOOR: &str = r#"
export var open = false
export var open_angle = 90.0
"#;

fn door_project() -> (tempfile::TempDir, EditorCore, EntityId) {
    let (dir, mut core) = project_with(&[
        ("addons/door_tools/door_tools.spk", DOOR_TOOL),
        ("scripts/door.spk", DOOR),
    ]);
    let door = core.create_entity("Door", None, None).unwrap();
    core.add_script(door, "scripts/door.spk").unwrap();
    (dir, core, door)
}

fn widget_key(sections: &[PluginSection], label: &str) -> String {
    sections
        .iter()
        .flat_map(|s| &s.widgets)
        .find_map(|w| match w {
            PluginWidget::Button { key, label: l } if l == label => Some(key.clone()),
            PluginWidget::Float { key, label: l, .. } if l == label => Some(key.clone()),
            _ => None,
        })
        .unwrap()
}

#[test]
fn inspector_sections_buttons_and_fields() {
    let (_dir, mut core, door) = door_project();
    let other = core.create_entity("Other", None, None).unwrap();
    assert!(
        core.plugin_inspector(other, &[]).is_empty(),
        "draws only for doors"
    );

    let sections = core.plugin_inspector(door, &[]);
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0].title, "Door");
    assert_eq!(
        sections[0].widgets[0],
        PluginWidget::Label {
            text: "State: closed".into()
        }
    );
    let steps = core.history.undo_labels().len();
    let click = PluginEvent {
        plugin: "addons/door_tools/door_tools.spk".into(),
        key: widget_key(&sections, "Open door"),
        value: EventValue::Click,
    };
    let sections = core.plugin_inspector(door, &[click]);
    let script = core
        .world
        .get::<Script>(door)
        .map(|s| (*s).clone())
        .unwrap();
    assert_eq!(script.fields.get("open"), Some(&FieldValue::Bool(true)));
    assert_eq!(core.history.undo_labels().len(), steps + 1);
    assert_eq!(core.history.undo_label(), Some("door_tools: Open door"));
    // The section redrawn after the click shows the new state.
    assert!(
        matches!(&sections[0].widgets[0], PluginWidget::Label { text } if text == "State: open")
    );

    let edit = PluginEvent {
        plugin: "addons/door_tools/door_tools.spk".into(),
        key: widget_key(&sections, "Open angle"),
        value: EventValue::Float(45.0),
    };
    core.plugin_inspector(door, &[edit]);
    let script = core
        .world
        .get::<Script>(door)
        .map(|s| (*s).clone())
        .unwrap();
    assert_eq!(
        script.fields.get("open_angle"),
        Some(&FieldValue::Float(45.0))
    );
    core.undo().unwrap();
    core.undo().unwrap();
    let script = core
        .world
        .get::<Script>(door)
        .map(|s| (*s).clone())
        .unwrap();
    assert!(script.fields.is_empty(), "{:?}", script.fields);
}

#[test]
fn gizmos_follow_the_selection() {
    let (_dir, mut core, door) = door_project();
    core.update_plugin_gizmos();
    assert_eq!(core.plugin_gizmo_lines().count(), 0);
    core.selection.set(Some(door));
    core.update_plugin_gizmos();
    assert_eq!(core.plugin_gizmo_lines().count(), 48);
}

#[test]
fn script_field_types_are_checked() {
    let src = r#"
fn wrong() {
    let d = scene.find("Door")
    d.set_int("open", 3)
}
fn missing() {
    let d = scene.find("Door")
    d.set_float("speed", 3.0)
}
fn nan() {
    let d = scene.find("Door")
    d.position = vec3(0.0, 0.0 / 0.0, 0.0)
}
"#;
    let (dir, mut core) = project_with(&[("editor/f.spk", src), ("scripts/door.spk", DOOR)]);
    let door = core.create_entity("Door", None, None).unwrap();
    core.add_script(door, "scripts/door.spk").unwrap();
    let err = core.run_plugin("editor/f.spk", "wrong").unwrap_err();
    assert!(err.to_string().contains("is a bool"), "{err}");
    for (f, needle) in [("missing", "exports a field"), ("nan", "finite")] {
        core.restart_plugin("editor/f.spk").unwrap();
        let err = core.run_plugin("editor/f.spk", f).unwrap_err();
        assert!(err.to_string().contains(needle), "{f}: {err}");
    }
    drop(dir);
}

#[test]
fn files_stay_inside_the_project() {
    let src = r#"
fn escape() { assets.write_text("../outside.txt", "x") }
fn scene_file() { assets.write_text(editor.scene_path(), "x") }
fn note() { assets.write_text("notes/todo.txt", "hello") }
fn read() { editor.log(assets.read_text("notes/todo.txt")) }
"#;
    let (dir, mut core) = project_with(&[("editor/files.spk", src)]);
    assert!(core.run_plugin("editor/files.spk", "escape").is_err());
    assert!(!dir.path().parent().unwrap().join("outside.txt").exists());
    core.restart_plugin("editor/files.spk").unwrap();
    assert!(core.run_plugin("editor/files.spk", "scene_file").is_err());
    core.restart_plugin("editor/files.spk").unwrap();
    core.run_plugin("editor/files.spk", "note").unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("notes/todo.txt")).unwrap(),
        "hello"
    );
    core.run_plugin("editor/files.spk", "read").unwrap();
    assert!(core.log.entries().any(|e| e.message == "hello"));
}

#[test]
fn selection_and_scene_hooks() {
    let src = r#"
var seen = 0
fn on_selection_changed() {
    seen += 1
    editor.log(f"selection {editor.selection().len()}")
}
fn on_scene_saved(path: str) { editor.log("saved " + path) }
"#;
    let (_dir, mut core) = project_with(&[("editor/hooks.spk", src)]);
    let e = core.create_entity("Thing", None, None).unwrap();
    core.tick(0.016);
    core.selection.set(Some(e));
    core.tick(0.016);
    assert!(core.log.entries().any(|l| l.message == "selection 1"));
    let path = core.save_scene(None).unwrap();
    assert!(
        core.log
            .entries()
            .any(|l| l.message == format!("saved {path}"))
    );
}

#[test]
fn dialogs_wait_for_an_answer_and_confirmations_run_their_function() {
    let src = r#"
fn run() {
    editor.message("Hello", "Just so you know")
    editor.confirm("Delete all cubes?", "This cannot be undone... except with undo", "really")
}
fn really() { scene.create("Confirmed") }
"#;
    let (_dir, mut core) = project_with(&[("editor/d.spk", src)]);
    core.run_plugin("editor/d.spk", "run").unwrap();
    let dialogs = core.plugin_dialogs().to_vec();
    assert_eq!(dialogs.len(), 2);
    assert_eq!(dialogs[1].on_ok.as_deref(), Some("really"));
    core.answer_plugin_dialog(dialogs[0].id, true).unwrap();
    core.answer_plugin_dialog(dialogs[1].id, false).unwrap();
    assert!(core.world.find_by_name("Confirmed").is_none());
    core.run_plugin("editor/d.spk", "run").unwrap();
    let id = core.plugin_dialogs()[1].id;
    core.answer_plugin_dialog(id, true).unwrap();
    assert!(core.world.find_by_name("Confirmed").is_some());
    assert!(core.answer_plugin_dialog(999, true).is_err());
}

#[test]
fn disabling_is_remembered_and_runs_on_unload() {
    let src = r#"
fn on_load() { editor.add_command("Hi", "hi") }
fn on_unload() { editor.log("bye") }
fn hi() { }
"#;
    let (dir, mut core) = project_with(&[("editor/p.spk", src)]);
    core.set_plugin_enabled("editor/p.spk", false).unwrap();
    assert_eq!(status(&core, "editor/p.spk"), PluginStatus::Disabled);
    assert!(core.log.entries().any(|e| e.message == "bye"));
    assert!(core.plugin_list()[0].actions.is_empty());
    assert!(core.run_plugin("editor/p.spk", "hi").is_err());
    // Polling does not bring it back.
    core.reload_changed_plugins();
    assert_eq!(status(&core, "editor/p.spk"), PluginStatus::Disabled);
    drop(core);
    let mut core = EditorCore::open(dir.path(), false).unwrap();
    assert_eq!(status(&core, "editor/p.spk"), PluginStatus::Disabled);
    core.set_plugin_enabled("editor/p.spk", true).unwrap();
    assert_eq!(status(&core, "editor/p.spk"), PluginStatus::Loaded);
    core.run_plugin("editor/p.spk", "hi").unwrap();
    assert!(core.set_plugin_enabled("editor/none.spk", true).is_err());
}

#[test]
fn hot_reload_follows_imports_new_and_deleted_plugins() {
    let lib = "fn name() -> str { return \"one\" }\n";
    let src = "import \"editor/lib/names.spk\"\nfn on_load() { editor.log(names.name()) }\n";
    let (dir, mut core) = project_with(&[("editor/lib/names.spk", lib), ("editor/n.spk", src)]);
    assert_eq!(core.plugin_list().len(), 1, "libraries are not plugins");
    assert!(core.log.entries().any(|e| e.message == "one"));
    assert!(core.reload_changed_plugins().is_empty(), "nothing changed");
    std::fs::write(
        dir.path().join("editor/lib/names.spk"),
        "fn name() -> str { return \"two\" }\n",
    )
    .unwrap();
    assert_eq!(
        core.reload_changed_plugins(),
        vec!["editor/n.spk".to_string()]
    );
    assert!(core.log.entries().any(|e| e.message == "two"));
    std::fs::write(dir.path().join("editor/extra.spk"), "fn run() { }\n").unwrap();
    assert_eq!(
        core.reload_changed_plugins(),
        vec!["editor/extra.spk".to_string()]
    );
    std::fs::remove_file(dir.path().join("editor/extra.spk")).unwrap();
    core.reload_changed_plugins();
    assert_eq!(core.plugin_list().len(), 1);
}

#[test]
fn plugin_sources_lint_against_the_editor_api() {
    let (_dir, core) = project_with(&[]);
    let ok = core.lint_plugin_source(
        "editor/x.spk",
        "fn run() { scene.create(\"a\") }\n",
        &HashMap::new(),
    );
    assert!(ok.iter().all(|d| !d.is_error()), "{ok:?}");
    let bad = core.lint_plugin_source(
        "editor/x.spk",
        "fn run() { world.spawn(\"a\") }\n",
        &HashMap::new(),
    );
    assert!(bad.iter().any(ScriptDiagnostic::is_error));
}

#[test]
fn the_guide_examples_compile_against_the_plugin_api() {
    let guide = include_str!("../../../../../docs/editor-plugins.md");
    let (_dir, core) = project_with(&[("scripts/door.spk", DOOR)]);
    let mut blocks = 0;
    let mut rest = guide;
    while let Some(start) = rest.find("```spark\n") {
        let body = &rest[start + "```spark\n".len()..];
        let end = body.find("```").unwrap();
        let code = &body[..end];
        let diags = core.lint_plugin_source("editor/example.spk", code, &HashMap::new());
        // Readers copy these verbatim: no errors and no warnings.
        assert!(
            diags.is_empty(),
            "{code}\n{:?}",
            diags.iter().map(ToString::to_string).collect::<Vec<_>>()
        );
        blocks += 1;
        rest = &body[end + 3..];
    }
    assert!(blocks >= 3);
}

#[test]
fn the_sandbox_example_plugins_compile() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox");
    let (_dir, core) = project_with(&[("scripts/door.spk", DOOR)]);
    for path in ["editor/ring_tool.spk", "addons/door_tools/door_tools.spk"] {
        let code = std::fs::read_to_string(root.join(path)).unwrap();
        let diags = core.lint_plugin_source(path, &code, &HashMap::new());
        assert!(diags.is_empty(), "{path}: {diags:?}");
    }
}

#[test]
fn completion_in_plugin_files_lists_the_editor_api() {
    let (_dir, core) = project_with(&[]);
    let src = "fn run() {\n    let e = scene.create(\"a\")\n    e.\n}\n";
    let at = src.find("e.\n").unwrap() + 2;
    let members = core
        .script_members_at("editor/x.spk", src, at, &HashMap::new())
        .unwrap()
        .expect("entity members");
    let names: Vec<&str> = members.members.iter().map(|m| m.name.as_str()).collect();
    assert!(
        names.contains(&"set_float") && names.contains(&"world_position"),
        "{names:?}"
    );
}
