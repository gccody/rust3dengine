use super::*;
use ember_runtime::core::glam::Quat;
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{Camera, MeshRenderer};

fn project() -> (tempfile::TempDir, EditorCore) {
    let dir = tempfile::tempdir().unwrap();
    let core = EditorCore::open(dir.path(), true).unwrap();
    (dir, core)
}

#[test]
fn moving_nothing_records_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    let undo = core.history.undo_len();
    let dirty = core.dirty;
    core.move_entities(&[], None, Some(0)).unwrap();
    assert_eq!(core.history.undo_len(), undo);
    assert_eq!(core.dirty, dirty);
    // Duplicate ids move once.
    let a = core.create_entity("A", None, None).unwrap();
    let b = core.create_entity("B", None, None).unwrap();
    core.move_entities(&[b, b], None, Some(0)).unwrap();
    assert_eq!(core.world.roots_ordered()[0], b);
    assert!(core.world.roots_ordered().contains(&a));
    assert!(
        core.move_entities(&[EntityId(999_999)], None, None)
            .is_err()
    );
}

#[test]
fn opens_new_project_with_starter_scene() {
    let (_dir, core) = project();
    assert_eq!(core.scene_path, "scenes/main.scene.ron");
    assert!(core.world.find_by_name("Main Camera").is_some());
    assert!(!core.dirty);
    assert!(!core.is_playing());
}

#[test]
fn opening_missing_project_without_create_fails() {
    let dir = tempfile::tempdir().unwrap();
    assert!(EditorCore::open(dir.path(), false).is_err());
}

#[test]
fn edits_are_undoable_and_mark_dirty() {
    let (_dir, mut core) = project();
    let n = core.world.len();
    let id = core
        .create_entity("Box", None, Some(Transform::from_translation(Vec3::X)))
        .unwrap();
    assert!(core.dirty);
    assert_eq!(core.world.len(), n + 1);
    core.edit("Add camera", |w, _| {
        w.insert(id, Camera::default())
            .map_err(|e| EditorError::Invalid(e.to_string()))
    })
    .unwrap();
    assert_eq!(core.undo().unwrap().as_deref(), Some("Add camera"));
    assert!(!core.world.has::<Camera>(id));
    assert_eq!(core.undo().unwrap().as_deref(), Some("Create Box"));
    assert!(!core.world.contains(id));
    core.redo().unwrap();
    assert!(core.world.contains(id));
}

#[test]
fn long_edits_coalesce() {
    let (_dir, mut core) = project();
    let id = core.create_entity("Box", None, None).unwrap();
    let before = core.history.undo_len();
    core.begin_edit("Drag");
    for i in 0..10 {
        core.world
            .insert(id, Transform::from_translation(Vec3::splat(i as f32)))
            .unwrap();
    }
    core.end_edit();
    assert_eq!(core.history.undo_len(), before + 1);
    core.undo().unwrap();
    assert_eq!(
        core.world.get::<Transform>(id).unwrap().translation,
        Vec3::ZERO
    );
}

#[test]
fn save_and_reopen_scene() {
    let (dir, mut core) = project();
    let id = core.create_entity("Saved", None, None).unwrap();
    core.save_scene(None).unwrap();
    assert!(!core.dirty);
    let reopened = EditorCore::open(dir.path(), false).unwrap();
    assert_eq!(reopened.world.name(id), "Saved");
    // Save-as switches the current scene path.
    core.save_scene(Some("scenes/copy.scene.ron")).unwrap();
    assert_eq!(core.scene_path, "scenes/copy.scene.ron");
    assert!(core.save_scene(Some("../escape.ron")).is_err());
}

#[test]
fn delete_duplicate_and_reparent() {
    let (_dir, mut core) = project();
    let parent = core.create_entity("Parent", None, None).unwrap();
    let child = core.create_entity("Child", Some(parent), None).unwrap();
    core.selection.set(Some(child));
    let copy = core.duplicate_entity(parent).unwrap();
    assert_eq!(core.world.name(copy), "Parent (2)");
    assert_eq!(core.world.children(copy).len(), 1);
    core.set_parent(child, None).unwrap();
    assert_eq!(core.world.parent(child), None);
    let removed = core.delete_entity(parent).unwrap();
    assert_eq!(removed, vec![parent]);
    core.delete_entity(child).unwrap();
    assert!(core.selection.is_empty(), "selection cleared when deleted");
}

#[test]
fn prefabs_round_trip() {
    let (_dir, mut core) = project();
    let cube = core.world.find_by_name("Cube").unwrap();
    let path = core.create_prefab(cube, "prefabs/cube.prefab.ron").unwrap();
    let inst = core
        .instantiate_prefab(&path, None, Some(Vec3::new(3.0, 0.0, 0.0)))
        .unwrap();
    assert!(core.world.has::<MeshRenderer>(inst));
    assert_eq!(
        core.world.get::<Transform>(inst).unwrap().translation,
        Vec3::new(3.0, 0.0, 0.0)
    );
    assert!(
        core.instantiate_prefab("prefabs/missing.prefab.ron", None, None)
            .is_err()
    );
}

#[test]
fn scripts_are_checked_before_saving() {
    let (_dir, mut core) = project();
    let err = core
        .write_script(
            "scripts/bad.spk",
            "fn on_update(dt: float) { x = 1 }",
            false,
        )
        .unwrap_err();
    match err {
        EditorError::Script(d) => assert!(d[0].message.contains('x'), "{d:?}"),
        other => panic!("{other:?}"),
    }
    use ember_runtime::core::assets::AssetSource;
    assert!(!core.assets.exists("scripts/bad.spk"));
    let diags = core
        .write_script("scripts/bad.spk", "fn on_update(dt: float) { x = 1 }", true)
        .unwrap();
    assert_eq!(diags.len(), 1);
    assert!(core.assets.exists("scripts/bad.spk"));
    assert_eq!(core.check_all_scripts().len(), 1);
    assert!(core.write_script("scripts/x.txt", "", false).is_err());
}

/// Every runtime error is counted (the console reports a repeating one
/// once) and the latest names the hook it cut short: what the error banner
/// and `play.state` show.
#[test]
fn play_errors_count_every_occurrence_and_name_the_hook() {
    let (_dir, mut core) = project();
    core.set_audio_enabled(false);
    core.write_script(
        "scripts/hud.spk",
        "fn on_update(dt: float) {\n    let a = [1]\n    let b = a[5]\n}",
        false,
    )
    .unwrap();
    let cube = core.world.find_by_name("Cube").unwrap();
    core.edit("Add script", |w, _| {
        w.insert(cube, ember_runtime::core::Script::new("scripts/hud.spk"))
            .map_err(|e| EditorError::Invalid(e.to_string()))
    })
    .unwrap();
    assert!(core.play_errors().is_none());
    core.start_play().unwrap();
    core.step(5, 1.0 / 60.0).unwrap();
    let errors = core.play_errors().unwrap();
    assert!(errors.count >= 5, "{errors:?}");
    let latest = errors.latest.as_ref().unwrap();
    assert_eq!((latest.path.as_str(), latest.line), ("scripts/hud.spk", 3));
    assert_eq!(latest.hook, "on_update");
    let state = crate::rpc::methods::dispatch(
        &mut core,
        None,
        "play.state",
        &serde_json::json!({}),
        &mut crate::rpc::methods::Effects::default(),
    )
    .unwrap();
    assert_eq!(state["latest_error"]["hook"], "on_update");
    assert!(state["errors"].as_u64().unwrap() >= 5);
    core.stop_play();
    assert!(core.play_errors().is_none());
}

/// Names the engine looks up at run time are checked against the project
/// before the game runs: an input action, a sound path, an audio bus.
#[test]
fn unknown_input_actions_and_paths_are_warned_with_a_quick_fix() {
    let (dir, core) = project();
    std::fs::write(
        dir.path().join("input.ron"),
        "(version: 1, actions: {\"quicksave\": (bindings: [Key(F5)]), \"jump\": (bindings: [Key(Space)])})",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("sounds")).unwrap();
    std::fs::write(dir.path().join("sounds/coin.wav"), b"RIFF").unwrap();
    find_lint::project_files_changed();
    let src = "fn on_update(dt: float) {\n    if input.action_pressed(\"quiksave\") { }\n    if input.action_down(\"jump\") { }\n    audio.play(\"sounds/coin.wav\")\n    audio.play(\"sounds/con.wav\")\n    audio.play_on(\"sounds/coin.wav\", \"sfx\")\n    audio.play_on(\"sounds/coin.wav\", \"musik\")\n}\n";
    let diags = core.lint_script_source("scripts/inventory.spk", src);
    let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(diags.len(), 3, "{messages:#?}");
    assert!(messages[0].contains("no input action is named \"quiksave\""));
    assert_eq!(diags[0].suggestion.as_deref(), Some("\"quicksave\""));
    assert_eq!((diags[0].line, diags[0].col), (2, 29));
    assert_eq!(diags[1].suggestion.as_deref(), Some("\"sounds/coin.wav\""));
    assert_eq!(diags[2].suggestion.as_deref(), Some("\"music\""));
    // `ember-editor check` sees the same.
    std::fs::create_dir_all(dir.path().join("scripts")).unwrap();
    std::fs::write(dir.path().join("scripts/inventory.spk"), src).unwrap();
    find_lint::project_files_changed();
    let all = core.lint_all_scripts();
    assert_eq!(all.len(), 3, "{all:#?}");
    assert!(all.iter().all(|d| !d.is_error()));
}

#[test]
fn play_mode_runs_a_copy_and_supports_hot_reload() {
    let (_dir, mut core) = project();
    core.set_audio_enabled(false);
    core.write_script(
        "scripts/mover.spk",
        "export var speed: float = 1.0\nfn on_update(dt: float) { self.position.x += speed * dt }",
        false,
    )
    .unwrap();
    let cube = core.world.find_by_name("Cube").unwrap();
    core.edit("Add script", |w, _| {
        w.insert(cube, ember_runtime::core::Script::new("scripts/mover.spk"))
            .map_err(|e| EditorError::Invalid(e.to_string()))
    })
    .unwrap();
    core.start_play().unwrap();
    assert!(core.undo().is_err(), "no undo while playing");
    core.step(60, 1.0 / 60.0).unwrap();
    let x = core
        .active_world()
        .get::<Transform>(cube)
        .unwrap()
        .translation
        .x;
    assert!((x - 1.0).abs() < 1e-3, "x = {x}");
    // Hot reload: double speed, position state kept.
    core.write_script(
        "scripts/mover.spk",
        "export var speed: float = 1.0\nfn on_update(dt: float) { self.position.x += speed * 2.0 * dt }",
        false,
    )
    .unwrap();
    core.step(60, 1.0 / 60.0).unwrap();
    let x = core
        .active_world()
        .get::<Transform>(cube)
        .unwrap()
        .translation
        .x;
    assert!((x - 3.0).abs() < 1e-3, "x = {x}");
    // Pausing stops real-time ticks but stepping still works.
    core.set_paused(true).unwrap();
    core.tick(1.0);
    let x2 = core
        .active_world()
        .get::<Transform>(cube)
        .unwrap()
        .translation
        .x;
    assert_eq!(x, x2);
    core.stop_play();
    // The edited scene is untouched by play mode.
    assert_eq!(
        core.world.get::<Transform>(cube).unwrap().translation.x,
        0.0
    );
    assert!(core.step(1, 1.0 / 60.0).is_err());
    assert!(
        core.log
            .entries()
            .any(|e| e.message.contains("hot reloaded"))
    );
}

#[test]
fn each_play_session_start_is_remembered_for_the_console() {
    let (_dir, mut core) = project();
    assert!(core.play_session_starts().is_empty());
    core.start_play().unwrap();
    core.stop_play();
    core.start_play().unwrap();
    let starts = core.play_session_starts().to_vec();
    assert_eq!(starts.len(), 2);
    assert!(starts[0] < starts[1]);
    let started = core
        .log
        .entries()
        .find(|e| e.seq == starts[1])
        .map(|e| e.message.clone());
    assert_eq!(started.as_deref(), Some("play mode started"));
}

#[test]
fn edits_during_play_are_not_recorded() {
    let (_dir, mut core) = project();
    core.set_audio_enabled(false);
    core.start_play().unwrap();
    let undo_before = core.history.undo_len();
    let id = core.create_entity("Runtime Only", None, None).unwrap();
    assert!(core.active_world().contains(id));
    assert_eq!(core.history.undo_len(), undo_before);
    core.stop_play();
    assert!(!core.world.contains(id));
}

#[test]
fn new_scene_and_open_scene() {
    let (_dir, mut core) = project();
    core.new_scene("scenes/level2.scene.ron", "Level 2")
        .unwrap();
    assert!(core.world.is_empty());
    core.create_entity("Thing", None, None).unwrap();
    core.save_scene(None).unwrap();
    core.open_scene("scenes/main.scene.ron").unwrap();
    assert!(core.world.find_by_name("Thing").is_none());
    core.open_scene("scenes/level2.scene.ron").unwrap();
    assert!(core.world.find_by_name("Thing").is_some());
    assert!(core.open_scene("scenes/none.scene.ron").is_err());
}

#[test]
fn script_exports_are_listed_and_cached() {
    let (_dir, mut core) = project();
    core.write_script(
        "scripts/a.spk",
        "export var speed: float = 2.0\nexport var name: str = \"x\"",
        false,
    )
    .unwrap();
    let e = core.script_exports("scripts/a.spk");
    assert_eq!(
        e.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
        vec!["speed", "name"]
    );
    assert_eq!(
        core.script_exports("scripts/a.spk").len(),
        2,
        "cached result"
    );
    core.write_script("scripts/a.spk", "export var speed: float = 2.0", false)
        .unwrap();
    assert_eq!(
        core.script_exports("scripts/a.spk").len(),
        1,
        "cache invalidated by new source"
    );
    assert!(core.script_exports("scripts/missing.spk").is_empty());
}

/// A script saved while an import it names is missing fails to compile;
/// creating the imported file afterwards must bring its exports into the
/// inspector without touching the script (the failed compile used to be
/// cached with no dependencies, so the fields stayed hidden until the
/// editor restarted).
#[test]
fn script_exports_follow_imports_created_after_a_failed_compile() {
    let (_dir, mut core) = project();
    let plate = "import \"scripts/lib/sig.spk\"\nexport var target: entity\nexport var tag: str = \"player\"\nfn on_start() { let s = sig.ON }";
    let _ = core.write_script("scripts/plate.spk", plate, true);
    assert!(
        core.script_exports("scripts/plate.spk").is_empty(),
        "the import is missing"
    );
    core.write_script("scripts/lib/sig.spk", "const ON = 1", false)
        .unwrap();
    let names: Vec<_> = core
        .script_exports("scripts/plate.spk")
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(names, vec!["target", "tag"]);
    // Breaking the import again hides them, fixing it shows them again.
    let _ = core.write_script("scripts/lib/sig.spk", "const OFF = 1", true);
    assert!(core.script_exports("scripts/plate.spk").is_empty());
    core.write_script("scripts/lib/sig.spk", "const ON = 2", false)
        .unwrap();
    assert_eq!(core.script_exports("scripts/plate.spk").len(), 2);
}

#[test]
fn failed_edits_are_rolled_back_and_not_recorded() {
    let (_dir, mut core) = project();
    let before = core.world.len();
    let undo = core.history.undo_len();
    core.dirty = false;
    let r: EditorResult<()> = core.edit("Broken", |w, _| {
        w.spawn_named("Half");
        Err(EditorError::Invalid("nope".into()))
    });
    assert!(r.is_err());
    assert_eq!(core.world.len(), before);
    assert!(core.world.find_by_name("Half").is_none());
    assert_eq!(core.history.undo_len(), undo);
    assert!(!core.dirty);
}

#[test]
fn duplicate_name_survives_undo_redo() {
    let (_dir, mut core) = project();
    let cube = core.world.find_by_name("Cube").unwrap();
    let copy = core.duplicate_entity(cube).unwrap();
    core.undo().unwrap();
    core.redo().unwrap();
    assert_eq!(core.world.name(copy), "Cube (2)");
}

#[test]
fn play_mode_delete_runs_lifecycle() {
    let (_dir, mut core) = project();
    core.set_audio_enabled(false);
    core.write_script(
        "scripts/bye.spk",
        "fn on_destroy() { print(\"bye \" + self.name) }",
        false,
    )
    .unwrap();
    let cube = core.world.find_by_name("Cube").unwrap();
    core.edit("script", |w, _| {
        w.insert(cube, ember_runtime::core::Script::new("scripts/bye.spk"))
            .map_err(|e| EditorError::Invalid(e.to_string()))
    })
    .unwrap();
    core.start_play().unwrap();
    let removed = core.delete_entity(cube).unwrap();
    assert_eq!(removed, vec![cube]);
    assert!(!core.active_world().contains(cube));
    core.tick(0.0);
    assert!(core.log.entries().any(|e| e.message == "bye Cube"));
    assert_eq!(core.log.error_count(), 0, "{:?}", core.log.since(0));
    assert!(core.delete_entity(cube).is_err());
    core.stop_play();
    assert!(core.world.contains(cube));
}

#[test]
fn input_given_to_a_paused_game_does_not_pile_up() {
    let (_dir, mut core) = project();
    core.set_audio_enabled(false);
    core.write_script(
        "scripts/keys.spk",
        "export var presses: int = 0\nexport var typed: str = \"\"\n\
         fn on_update(dt: float) {\n\
             if input.key_pressed(\"Space\") { presses += 1 }\n\
             typed += input.text()\n\
         }",
        false,
    )
    .unwrap();
    let cube = core.world.find_by_name("Cube").unwrap();
    core.edit("script", |w, _| {
        w.insert(cube, ember_runtime::core::Script::new("scripts/keys.spk"))
            .map_err(|e| EditorError::Invalid(e.to_string()))
    })
    .unwrap();
    core.start_play().unwrap();
    core.step(1, 1.0 / 60.0).unwrap();
    core.set_paused(true).unwrap();
    // The viewport forwards keys and text while the game is paused.
    for _ in 0..3 {
        let input = &mut core.play.as_mut().unwrap().sim.state.input;
        input.press_key(ember_runtime::core::input::Key::Space);
        input.push_text("a");
        input.release_key(ember_runtime::core::input::Key::Space);
        core.absorb_paused_input();
        core.tick(1.0 / 60.0);
    }
    core.set_paused(false).unwrap();
    core.tick(1.0 / 60.0);
    assert_eq!(
        core.script_field(cube, "presses").unwrap(),
        spark::Value::Int(0)
    );
    assert_eq!(
        core.script_field(cube, "typed").unwrap(),
        spark::Value::str("")
    );
    // A scripted client that queues input and steps the paused game still
    // gets it delivered.
    core.set_paused(true).unwrap();
    let input = &mut core.play.as_mut().unwrap().sim.state.input;
    input.press_key(ember_runtime::core::input::Key::Space);
    core.tick(1.0 / 60.0);
    core.step(1, 1.0 / 60.0).unwrap();
    assert_eq!(
        core.script_field(cube, "presses").unwrap(),
        spark::Value::Int(1)
    );
    core.stop_play();
}

#[test]
fn hidden_asset_paths_are_refused() {
    let (_dir, mut core) = project();
    assert!(core.write_asset_text(".git/hooks/pre-commit", "x").is_err());
    assert!(core.write_asset_text("assets/.secret", "x").is_err());
    assert!(core.write_asset_text("../outside.txt", "x").is_err());
    assert!(core.write_asset_text("data/ok.txt", "x").is_ok());
}

#[test]
fn asset_writes_are_atomic_and_leave_no_temporaries() {
    use ember_runtime::core::fsutil::{TEMP_PREFIX, is_temp_file_name};
    let (dir, mut core) = project();
    core.write_asset_text("data/a.txt", "one").unwrap();
    core.write_asset_text("data/a.txt", "two").unwrap();
    core.save_scene(None).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("data").join("a.txt")).unwrap(),
        "two"
    );
    for sub in ["", "data", "scenes"] {
        let leftovers: Vec<_> = std::fs::read_dir(dir.path().join(sub))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_str().is_some_and(is_temp_file_name))
            .collect();
        assert!(leftovers.is_empty(), "{sub}: {leftovers:?}");
    }
    // A temporary orphaned by a crash is not a project asset.
    std::fs::write(
        dir.path().join(format!("{TEMP_PREFIX}9-9-x.txt")),
        "partial",
    )
    .unwrap();
    assert!(!core.assets.list().iter().any(|p| p.contains(TEMP_PREFIX)));
}

#[test]
fn prefab_instantiation_keeps_rotation_and_scale() {
    let (_dir, mut core) = project();
    let cube = core.world.find_by_name("Cube").unwrap();
    let mut t = *core.world.get::<Transform>(cube).unwrap();
    t.scale = Vec3::splat(0.5);
    t.rotation = Quat::from_rotation_y(1.0);
    core.world.insert(cube, t).unwrap();
    let path = core.create_prefab(cube, "prefabs/cube.prefab.ron").unwrap();
    let inst = core
        .instantiate_prefab(&path, None, Some(Vec3::new(4.0, 1.0, 0.0)))
        .unwrap();
    let it = *core.world.get::<Transform>(inst).unwrap();
    assert_eq!(it.translation, Vec3::new(4.0, 1.0, 0.0));
    assert_eq!(it.scale, Vec3::splat(0.5));
    assert!(it.rotation.abs_diff_eq(t.rotation, 1e-6));
    assert!(
        core.instantiate_prefab(&path, None, Some(Vec3::new(f32::NAN, 0.0, 0.0)))
            .is_err()
    );
    assert!(
        core.instantiate_prefab("../outside.prefab.ron", None, None)
            .is_err()
    );
}

#[test]
fn multi_delete_and_duplicate_are_single_undo_steps() {
    let (_dir, mut core) = project();
    let a = core.create_entity("A", None, None).unwrap();
    let b = core.create_entity("B", None, None).unwrap();
    let child = core.create_entity("Child", Some(a), None).unwrap();
    let n = core.world.len();
    core.selection.set_many([a, b, child]);
    let roots = core.selection.roots(&core.world);
    assert_eq!(roots, vec![a, b]);
    let copies = core.duplicate_entities(&roots).unwrap();
    assert_eq!(copies.len(), 2);
    assert_eq!(core.world.len(), n + 3);
    assert_eq!(core.world.name(copies[0]), "A (2)");
    core.undo().unwrap();
    assert_eq!(core.world.len(), n);
    let removed = core.delete_entities(&roots).unwrap();
    assert_eq!(removed.len(), 3);
    assert!(core.selection.is_empty());
    assert_eq!(core.history.undo_label(), Some("Delete 2 entities"));
    core.undo().unwrap();
    assert!(core.world.contains(child));
    assert!(core.delete_entities(&[EntityId(999_999)]).is_err());
}

#[test]
fn numbered_copy_names_skip_used_names() {
    let (_dir, mut core) = project();
    let a = core.create_entity("Crate", None, None).unwrap();
    let c1 = core.duplicate_entity(a).unwrap();
    let c2 = core.duplicate_entity(a).unwrap();
    let c3 = core.duplicate_entity(c2).unwrap();
    assert_eq!(core.world.name(c1), "Crate (2)");
    assert_eq!(core.world.name(c2), "Crate (3)");
    assert_eq!(core.world.name(c3), "Crate (4)");
}

#[test]
fn copy_paste_and_rename() {
    let (_dir, mut core) = project();
    let a = core.create_entity("Lamp", None, None).unwrap();
    let _child = core.create_entity("Bulb", Some(a), None).unwrap();
    let text = core.copy_entities(&[a]).unwrap();
    let n = core.world.len();
    let pasted = core.paste_entities(&text, None).unwrap();
    assert_eq!(pasted.len(), 1);
    assert_eq!(core.world.len(), n + 2);
    assert_eq!(core.world.children(pasted[0]).len(), 1);
    assert!(core.paste_entities("not ron at all", None).is_err());
    assert!(core.copy_entities(&[]).is_err());
    core.rename_entity(a, "  Street Lamp ").unwrap();
    assert_eq!(core.world.name(a), "Street Lamp");
    core.undo().unwrap();
    assert_eq!(core.world.name(a), "Lamp");
}

#[test]
fn reparent_many_rejects_cycles() {
    let (_dir, mut core) = project();
    let a = core.create_entity("A", None, None).unwrap();
    let b = core.create_entity("B", Some(a), None).unwrap();
    let c = core.create_entity("C", None, None).unwrap();
    core.set_parent_many(&[c], Some(b)).unwrap();
    assert_eq!(core.world.parent(c), Some(b));
    let before = core.world.len();
    assert!(core.set_parent_many(&[a], Some(c)).is_err(), "cycle");
    assert_eq!(core.world.parent(a), None, "failed edit is reverted");
    assert_eq!(core.world.len(), before);
}

#[test]
fn readme_spark_example_compiles() {
    let readme = include_str!("../../../../README.md");
    let start = readme
        .find("```spark\n")
        .expect("README has a Spark example")
        + "```spark\n".len();
    let end = start + readme[start..].find("```").expect("closed code block");
    let (_dir, core) = project();
    let diags = core.check_script_source("scripts/readme.spk", &readme[start..end]);
    assert!(
        diags.is_empty(),
        "{:?}",
        diags.iter().map(|d| d.to_string()).collect::<Vec<_>>()
    );
}

#[test]
fn renaming_an_asset_updates_prefabs_and_other_scenes_on_disk() {
    let (dir, mut core) = project();
    core.write_script("scripts/pickup.spk", "fn on_start() {\n}\n", false)
        .unwrap();
    let e = core.create_entity("Pickup", None, None).unwrap();
    core.world
        .insert(
            e,
            ember_runtime::core::Script {
                path: "scripts/pickup.spk".into(),
                ..Default::default()
            },
        )
        .unwrap();
    core.create_prefab(e, "prefabs/pickup.prefab.ron").unwrap();
    // Another scene and a script mentioning the path.
    std::fs::write(dir.path().join("scenes/other.scene.ron"), "// keep me\n(version: 1, entities: [(id: 1, script: Some((path: \"scripts/pickup.spk\")))])\n").unwrap();
    core.write_script(
        "scripts/spawn.spk",
        "fn on_start() {\n    print(\"scripts/pickup.spk\")\n}\n",
        false,
    )
    .unwrap();
    core.rename_asset("scripts/pickup.spk", "scripts/coin_pickup.spk")
        .unwrap();
    let prefab = std::fs::read_to_string(dir.path().join("prefabs/pickup.prefab.ron")).unwrap();
    assert!(
        prefab.contains("scripts/coin_pickup.spk") && !prefab.contains("\"scripts/pickup.spk\"")
    );
    let other = std::fs::read_to_string(dir.path().join("scenes/other.scene.ron")).unwrap();
    assert!(
        other.starts_with("// keep me"),
        "comments and formatting are kept"
    );
    assert!(other.contains("scripts/coin_pickup.spk"));
    let spawn = std::fs::read_to_string(dir.path().join("scripts/spawn.spk")).unwrap();
    assert!(spawn.contains("scripts/coin_pickup.spk"));
    assert_eq!(
        core.world
            .get::<ember_runtime::core::Script>(e)
            .unwrap()
            .path,
        "scripts/coin_pickup.spk"
    );
}

#[test]
fn animation_import_preview_and_state() {
    use ember_runtime::core::Animator;
    use ember_runtime::core::glam::Quat;
    let (_dir, mut core) = project();
    core.set_audio_enabled(false);
    let glb = ember_runtime::renderer::samples::rigged_arm_glb().unwrap();
    core.write_asset_bytes("assets/models/arm.glb", &glb)
        .unwrap();
    let root = core
        .import_model(
            "assets/models/arm.glb",
            None,
            Some(Transform::from_translation(Vec3::X)),
        )
        .unwrap();
    assert_eq!(core.history.undo_label(), Some("Import arm.glb"));
    assert_eq!(
        core.world.get::<Transform>(root).unwrap().translation,
        Vec3::X
    );
    assert!(
        core.import_model("assets/models/missing.glb", None, None)
            .is_err()
    );
    assert!(
        core.import_model("assets/models/arm.glb", Some(EntityId(9999)), None)
            .is_err()
    );

    let clips = core.animation_clips(root).unwrap();
    let names: Vec<&str> = clips["clips"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["wave", "bend", "walk"]);
    assert_eq!(clips["clips"][0]["duration"], 2.0);

    // Edit mode: an undoable pose.
    let bone1 = core.world.get::<Animator>(root).unwrap().nodes[1];
    let rest = *core.world.get::<Transform>(bone1).unwrap();
    let r = core.preview_animation(root, Some("wave"), 1.0).unwrap();
    assert_eq!(r["playing"], false);
    let posed = core.world.get::<Transform>(bone1).unwrap().rotation;
    assert!(posed.dot(Quat::from_rotation_z(45f32.to_radians())).abs() > 0.9999);
    assert!(core.dirty);
    assert_eq!(
        core.undo().unwrap().as_deref(),
        Some("Preview wave at 1.00s")
    );
    assert_eq!(*core.world.get::<Transform>(bone1).unwrap(), rest);
    // Scrubbing: consecutive previews collapse into one undo step.
    let depth = core.history.undo_len();
    for i in 0..20 {
        core.preview_animation(root, Some("wave"), i as f32 * 0.1)
            .unwrap();
    }
    assert_eq!(core.history.undo_len(), depth + 1);
    core.undo().unwrap();
    assert_eq!(*core.world.get::<Transform>(bone1).unwrap(), rest);
    let depth = core.history.undo_len();
    core.preview_animation(root, Some("bend"), 0.5).unwrap();
    core.preview_animation(root, None, 0.0).unwrap();
    assert_eq!(*core.world.get::<Transform>(bone1).unwrap(), rest);
    assert_eq!(
        core.history.undo_len(),
        depth,
        "back to the rest pose after a scrub leaves no undo step"
    );

    // Bad input is an error, never a panic.
    assert!(core.preview_animation(root, Some("nope"), 0.0).is_err());
    assert!(
        core.preview_animation(root, Some("wave"), f32::NAN)
            .is_err()
    );
    let plain = core.create_entity("Plain", None, None).unwrap();
    assert!(core.animation_clips(plain).is_err());
    assert!(core.animation_clips(EntityId(9999)).is_err());
    assert!(matches!(
        core.animation_state(root),
        Err(EditorError::State(_))
    ));

    // Play mode: the running animator is seeked.
    core.start_play().unwrap();
    let state = core.animation_state(root).unwrap();
    assert_eq!(state["playing"], false);
    assert!(
        core.preview_animation(root, None, 0.0).is_err(),
        "clip required"
    );
    core.preview_animation(root, Some("bend"), 0.5).unwrap();
    core.step(15, 1.0 / 60.0).unwrap();
    let state = core.animation_state(root).unwrap();
    let clip = &state["layers"][0]["clips"][0];
    assert_eq!(clip["clip"], "bend");
    assert!(
        (clip["time"].as_f64().unwrap() - 0.75).abs() < 1e-3,
        "{clip}"
    );
    assert_eq!(state["playing"], true);
    assert_eq!(core.log.error_count(), 0, "{:?}", core.log.since(0));
    core.stop_play();
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[test]
fn fit_to_scene_sizes_the_bake_box_to_the_level_as_one_undo_step() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    assert!(core.nav_fit_bounds(None).is_err(), "no surface yet");
    let (floor, volume, child_host) = {
        let w = &mut core.world;
        let floor = w.spawn_named("Floor");
        w.insert(
            floor,
            Transform {
                translation: Vec3::new(30.0, 0.0, -10.0),
                scale: Vec3::new(40.0, 1.0, 20.0),
                ..Transform::default()
            },
        )
        .unwrap();
        w.insert(floor, ember_runtime::core::Collider::default())
            .unwrap();
        let volume = w.spawn_named("NavMesh");
        w.insert(volume, Transform::default()).unwrap();
        w.insert(volume, ember_runtime::core::NavMeshSurface::default())
            .unwrap();
        let host = w.spawn_named("Level Root");
        w.insert(host, Transform::default()).unwrap();
        w.insert(
            host,
            ember_runtime::core::NavMeshSurface {
                agent_type: 1,
                ..Default::default()
            },
        )
        .unwrap();
        let kid = w.spawn_named("Kid");
        w.set_parent(kid, Some(host)).unwrap();
        (floor, volume, host)
    };
    let _ = floor;
    let fitted = core.nav_fit_bounds(None).unwrap();
    assert_eq!(fitted.len(), 2);
    // The pure volume moved into the level; its box covers the floor (and the
    // template scene's own geometry) with room to stand on it.
    let t = core.world.get::<Transform>(volume).unwrap().translation;
    assert_ne!(t, Vec3::ZERO, "the volume moved to the geometry's middle");
    let b = core
        .world
        .get::<ember_runtime::core::NavMeshSurface>(volume)
        .unwrap()
        .bounds;
    for corner in [Vec3::new(10.0, 0.5, -20.0), Vec3::new(50.0, 0.5, 0.0)] {
        let d = (corner - t).abs();
        assert!(d.x <= b.x && d.z <= b.z, "{corner} in {t} ± {b}");
    }
    assert!(t.y + b.y >= 0.5 + 1.8, "room to stand: {t} ± {b}");
    assert!(b.x < 40.0, "no larger than the level needs: {b}");
    // A surface on an entity with children stays put and grows around it.
    assert_eq!(
        core.world.get::<Transform>(child_host).unwrap().translation,
        Vec3::ZERO
    );
    let b = core
        .world
        .get::<ember_runtime::core::NavMeshSurface>(child_host)
        .unwrap()
        .bounds;
    assert!(b.x >= 50.0 && b.z >= 20.0, "{b}");
    assert_eq!(core.undo().unwrap().as_deref(), Some("Fit NavMesh Bounds"));
    assert_eq!(
        core.world.get::<Transform>(volume).unwrap().translation,
        Vec3::ZERO
    );
    assert_eq!(
        core.world
            .get::<ember_runtime::core::NavMeshSurface>(volume)
            .unwrap()
            .bounds,
        Vec3::ZERO
    );
    // Not in play mode.
    core.start_play().unwrap();
    assert!(core.nav_fit_bounds(None).is_err());
    core.stop_play();
}

#[test]
fn sandbox_navmesh_bakes_interactively_and_draws_debug_geometry() {
    let dir = tempfile::tempdir().unwrap();
    let sandbox = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox");
    copy_dir(&sandbox, dir.path());
    let mut core = EditorCore::open(dir.path(), false).unwrap();
    core.set_audio_enabled(false);
    assert!(core.nav_debug_geometry().is_none(), "nothing baked yet");
    let reports = core.nav_bake(None, None).unwrap();
    // The sandbox's two surfaces: agent types 0 and 1 ("NavMesh Large").
    assert_eq!(reports.len(), 2, "{reports:?}");
    let report = &reports[0];
    assert_eq!((report.agent_type, reports[1].agent_type), (0, 1));
    assert_eq!(report.path, "navmesh/main.navmesh");
    assert_eq!(reports[1].path, "navmesh/main.agent1.navmesh");
    assert!(report.polys > 0 && report.links == 2, "{report:?}");
    assert!(reports[1].polys > 0);
    // Interactive: well under a second even in a debug build.
    assert!(report.total_ms < 2000.0, "{report:?}");
    assert!(core.assets.exists("navmesh/main.navmesh"));
    assert!(core.assets.exists("navmesh/main.agent1.navmesh"));
    // Each agent type has its own mesh: the large agents' keeps farther from walls.
    let area = |t: u32| {
        core.with_nav_mesh_for(Some(t), |m| {
            assert_eq!(m.agent_type(), t);
            m.config().agent_radius
        })
        .unwrap()
    };
    assert!(area(1) > area(0));
    // The jump link is drawn as an arc above both of its ends.
    let jump = core.nav_debug_geometry().unwrap();
    assert!(
        jump.lines
            .iter()
            .any(|(a, _, c)| (a.x + 42.0).abs() < 0.1 && a.y > 1.6 && (c.x - 1.0).abs() < 1e-3),
        "the jump arc rises above the platform"
    );
    let geo = core.nav_debug_geometry().unwrap();
    assert!(!geo.lines.is_empty() && !geo.triangles.is_empty());
    // The crate (a carving obstacle) is outlined: 12 box edges in its colour.
    let obstacle_lines = geo
        .lines
        .iter()
        .filter(|(a, _, c)| {
            (a.x + 46.0).abs() < 1.0 && (a.z - 6.0).abs() < 1.0 && (c.y - 0.35).abs() < 1e-3
        })
        .count();
    assert!(obstacle_lines == 12, "{obstacle_lines}");
    // Links are not baked: moving one moves it on the shown navmesh at once (and changes
    // the revision the overlay is cached on).
    let link = core
        .world
        .entities()
        .into_iter()
        .find(|&e| core.world.has::<ember_runtime::core::NavLink>(e))
        .unwrap();
    let start = |core: &EditorCore| core.with_nav_mesh(|m| m.off_mesh_links()[0].start);
    let before = start(&core).unwrap();
    let revision = core.nav_revision();
    core.edit("move link", |w, _| {
        w.get_mut::<Transform>(link).unwrap().translation.x += 2.0;
        Ok(())
    })
    .unwrap();
    let moved = start(&core).unwrap();
    assert!((moved - before).length() > 1.0, "{before} -> {moved}");
    assert_ne!(core.nav_revision(), revision);
    let arcs = core.nav_debug_geometry().unwrap();
    assert!(
        arcs.lines
            .iter()
            .any(|(a, _, _)| (*a - moved).length() < 1e-3),
        "the link arc starts at the new place"
    );
    assert_eq!(core.undo().unwrap().as_deref(), Some("move link"));
    assert!((start(&core).unwrap() - before).length() < 1e-4);
    // The bake recorded the asset path (undoable) and play mode loads the asset.
    assert!(core.dirty);
    core.start_play().unwrap();
    let status = core
        .play
        .as_ref()
        .unwrap()
        .sim
        .state
        .navigation
        .status()
        .to_string();
    assert_eq!(status, "loaded navmesh/main.navmesh");
    let layers: Vec<(u32, String)> = core
        .play
        .as_ref()
        .unwrap()
        .sim
        .state
        .navigation
        .layers()
        .iter()
        .map(|l| (l.agent_type(), l.status().to_string()))
        .collect();
    assert_eq!(
        layers,
        [
            (0, "loaded navmesh/main.navmesh".to_string()),
            (1, "loaded navmesh/main.agent1.navmesh".to_string())
        ]
    );
    assert!(core.nav_debug_geometry().is_some());
    assert!(core.nav_debug_geometry_for(Some(1)).is_some());
    core.stop_play();
    assert_eq!(core.undo().unwrap().as_deref(), Some("Bake navmesh"));
    for (_, surface) in ember_runtime::navigation::surface_entities(&core.world) {
        assert!(
            surface.baked_path.is_empty(),
            "one undo restores every surface's previous path"
        );
    }
}

fn layout_rect(
    layout: &ember_runtime::ui::layout::ComputedLayout,
    id: EntityId,
) -> ember_runtime::ui::layout::Rect2 {
    layout.node(id).unwrap().rect
}

#[test]
fn every_ui_preset_builds_a_laid_out_element() {
    use ember_runtime::core::glam::Vec2;
    use ember_runtime::core::ui::{UiCanvas, UiRect, UiSlider, UiTextField, UiToggle};
    let (_dir, mut core) = project();
    let screen = Vec2::new(1920.0, 1080.0);
    for preset in UiPreset::ALL {
        assert_eq!(UiPreset::from_name(preset.name()), Some(preset));
        assert_eq!(UiPreset::from_name(preset.label()), Some(preset));
        let id = core.create_ui(preset, None).unwrap();
        let label = format!("Create {}", preset.label());
        assert_eq!(
            core.history.undo_label(),
            Some(label.as_str()),
            "one undo step"
        );
        let layout = core.ui_layout(screen, 1.0);
        match preset {
            UiPreset::Canvas | UiPreset::WorldCanvas => {
                assert!(core.world.has::<UiCanvas>(id));
                assert!(core.world.parent(id).is_none());
            }
            _ => {
                assert!(core.world.has::<UiRect>(id));
                let n = layout
                    .node(id)
                    .unwrap_or_else(|| panic!("{preset:?} not laid out"));
                assert!(n.rect.size().x > 0.0 && n.rect.size().y > 0.0, "{preset:?}");
                assert!(
                    core.world
                        .get::<UiCanvas>(core.world.parent(id).unwrap())
                        .is_some(),
                    "{preset:?} goes on a canvas"
                );
            }
        }
    }
    // Widget references point at the right children.
    let slider = core.create_ui(UiPreset::Slider, None).unwrap();
    let s = (*core.world.get::<UiSlider>(slider).unwrap()).clone();
    assert_eq!(core.world.name(s.handle), "Handle");
    assert_eq!(core.world.name(s.fill), "Fill");
    let toggle = core.create_ui(UiPreset::Toggle, None).unwrap();
    let t = (*core.world.get::<UiToggle>(toggle).unwrap()).clone();
    assert_eq!(core.world.name(t.graphic), "Checkmark");
    let dropdown = core.create_ui(UiPreset::Dropdown, None).unwrap();
    let d = (*core
        .world
        .get::<ember_runtime::core::ui::UiDropdown>(dropdown)
        .unwrap())
    .clone();
    assert_eq!(core.world.name(d.label), "Label");
    assert_eq!(d.selected_text(), Some("Option A"));
    let field = core.create_ui(UiPreset::TextField, None).unwrap();
    let f = (*core.world.get::<UiTextField>(field).unwrap()).clone();
    assert_eq!(core.world.parent(f.text_entity), Some(field));
    // Texts are outlined so they read over a bright sky; the HUD text is a big score
    // in the top-left corner, left-aligned.
    let text = core.create_ui(UiPreset::Text, None).unwrap();
    let t = (*core
        .world
        .get::<ember_runtime::core::ui::UiText>(text)
        .unwrap())
    .clone();
    assert!(t.outline_width > 0.0 && t.size >= 32.0);
    let hud = core.create_ui(UiPreset::HudText, None).unwrap();
    let h = (*core
        .world
        .get::<ember_runtime::core::ui::UiText>(hud)
        .unwrap())
    .clone();
    assert_eq!(h.align, ember_runtime::core::ui::UiHAlign::Left);
    assert!(h.outline_width > 0.0 && h.size >= 48.0);
    let r = layout_rect(&core.ui_layout(screen, 1.0), hud);
    assert!(
        r.min.x > 0.0 && r.min.x < 64.0 && r.min.y > 0.0 && r.min.y < 64.0,
        "top-left corner with a margin: {r:?}"
    );
    let r = layout_rect(&core.ui_layout(Vec2::new(1280.0, 720.0), 1.0), hud);
    assert!(
        r.min.x < 64.0 && r.min.y < 64.0,
        "stays there on any screen: {r:?}"
    );
    // Elements created into a layout are placed by it.
    let column = core.create_ui(UiPreset::VerticalLayout, None).unwrap();
    let b1 = core.create_ui(UiPreset::Button, Some(column)).unwrap();
    let b2 = core.create_ui(UiPreset::Button, Some(column)).unwrap();
    let layout = core.ui_layout(screen, 1.0);
    let (r1, r2) = (layout.node(b1).unwrap(), layout.node(b2).unwrap());
    assert!(r1.controlled && r2.controlled);
    assert!(r2.rect.min.y > r1.rect.max.y);
    assert!(
        core.ui_set_rect(b1, r1.rect, screen, 1.0).is_err(),
        "layout-controlled"
    );
    // A new text starts empty (the game usually fills it) and the edit-mode preview
    // shows a faint placeholder naming it instead of stand-in content.
    let score = core.create_ui(UiPreset::Text, None).unwrap();
    assert_eq!(
        core.world
            .get::<ember_runtime::core::ui::UiText>(score)
            .unwrap()
            .text,
        ""
    );
    core.world.insert(score, Name("Score".into())).unwrap();
    let texts: Vec<String> = core
        .ui_preview_commands(screen, 1.0)
        .iter()
        .filter_map(|c| match c {
            ember_runtime::hud::UiCommand::TextBox(t) => Some(t.style.text()),
            _ => None,
        })
        .collect();
    assert!(
        texts.contains(&"\u{2039}Score\u{203a}".to_string()),
        "{texts:?}"
    );
    // Screenshots show the UI as the game draws it: no placeholder.
    let game_texts: Vec<String> = core
        .ui_game_commands(screen, 1.0)
        .iter()
        .filter_map(|c| match c {
            ember_runtime::hud::UiCommand::TextBox(t) => Some(t.style.text()),
            _ => None,
        })
        .collect();
    assert!(
        !game_texts.iter().any(|t| t.contains('\u{2039}')),
        "{game_texts:?}"
    );
    // The View menu can switch the placeholders off in the scene view.
    let camera = ember_runtime::render::game_camera(core.active_world());
    let (_, hidden) = core.ui_preview_with(screen, 1.0, &camera, false);
    assert!(
        !hidden.iter().any(|c| matches!(c,
            ember_runtime::hud::UiCommand::TextBox(t) if t.style.text().contains('\u{2039}'))),
        "no placeholder with the option off"
    );
    // ... and clicking that placeholder in the scene view selects the text.
    let layout = core.ui_layout(screen, 1.0);
    let r = layout.node(score).unwrap().rect;
    let centre = (r.min + r.max) * 0.5;
    assert_eq!(
        crate::gui::ui_tools::pick(&core.world, &layout, centre, &[]),
        Some(score),
        "an empty text can be picked"
    );
    // A non-UI parent falls back to the canvas.
    let cube = core.create_entity("Cube", None, None).unwrap();
    let text = core.create_ui(UiPreset::Text, Some(cube)).unwrap();
    assert_ne!(core.world.parent(text), Some(cube));
    assert!(
        core.create_ui(UiPreset::Text, Some(EntityId(999_999)))
            .is_err()
    );
    // Undo removes a whole preset.
    let n = core.world.len();
    core.create_ui(UiPreset::Slider, None).unwrap();
    assert!(core.world.len() > n + 3);
    core.undo().unwrap();
    assert_eq!(core.world.len(), n);
}

#[test]
fn ui_rect_editing_and_anchor_presets() {
    use ember_runtime::core::glam::Vec2;
    use ember_runtime::core::ui::UiRect;
    use ember_runtime::ui::layout::{AnchorPreset, Rect2};
    let (_dir, mut core) = project();
    let screen = Vec2::new(1920.0, 1080.0);
    let panel = core.create_ui(UiPreset::Panel, None).unwrap();
    let target = Rect2::from_min_size(Vec2::new(100.0, 50.0), Vec2::new(300.0, 200.0));
    core.ui_set_rect(panel, target, screen, 1.0).unwrap();
    let r = core.ui_layout(screen, 1.0).node(panel).unwrap().rect;
    assert!((r.min - target.min).length() < 0.01 && (r.size() - target.size()).length() < 0.01);
    // At half the resolution the canvas scales, so the screen rect halves.
    let half = core.ui_layout(screen * 0.5, 1.0);
    let sr = half.screen_rect(half.index_of(panel).unwrap());
    assert!((sr.min - target.min * 0.5).length() < 0.01);
    // Stretch preset keeps the rect; snapping fills the parent.
    core.ui_anchor_preset(panel, AnchorPreset::StretchAll, false, false, screen, 1.0)
        .unwrap();
    let rect = (*core.world.get::<UiRect>(panel).unwrap()).clone();
    assert_eq!((rect.anchor_min, rect.anchor_max), (Vec2::ZERO, Vec2::ONE));
    let r = core.ui_layout(screen, 1.0).node(panel).unwrap().rect;
    assert!((r.min - target.min).length() < 0.01);
    core.ui_anchor_preset(panel, AnchorPreset::StretchAll, true, true, screen, 1.0)
        .unwrap();
    let r = core.ui_layout(screen, 1.0).node(panel).unwrap().rect;
    assert_eq!(r, Rect2::from_min_size(Vec2::ZERO, screen));
    // Hits: the panel, then nothing outside the screen.
    assert_eq!(
        core.ui_hit(Vec2::new(5.0, 5.0), screen, 1.0, false),
        vec![panel]
    );
    assert!(
        core.ui_hit(Vec2::new(-5.0, 5.0), screen, 1.0, false)
            .is_empty()
    );
    // Invalid input.
    assert!(
        core.ui_set_rect(EntityId(4242), target, screen, 1.0)
            .is_err()
    );
    assert!(
        core.ui_set_rect(
            panel,
            Rect2 {
                min: Vec2::NAN,
                max: Vec2::ONE
            },
            screen,
            1.0
        )
        .is_err()
    );
    // The JSON lists the element with its handles.
    let json = core.ui_layout_json(screen, 1.0);
    let el = &json["elements"][0];
    assert_eq!(el["id"], panel.0);
    assert_eq!(el["anchor_max"], serde_json::json!([1920.0, 1080.0]));
    assert_eq!(el["corners"].as_array().unwrap().len(), 4);
}

#[test]
fn ui_native_size_and_preview() {
    use ember_runtime::core::glam::Vec2;
    use ember_runtime::core::ui::{UiImage, UiRect};
    let (dir, mut core) = project();
    image::RgbaImage::from_pixel(64, 32, image::Rgba([255, 255, 255, 255]))
        .save(dir.path().join("icon.png"))
        .unwrap();
    let img = core.create_ui(UiPreset::Image, None).unwrap();
    assert!(core.ui_native_size(img).is_err(), "no texture yet");
    core.edit("texture", |w, _| {
        w.get_mut::<UiImage>(img).unwrap().image = "icon.png".into();
        Ok(())
    })
    .unwrap();
    assert_eq!(core.ui_native_size(img).unwrap(), Vec2::new(64.0, 32.0));
    assert_eq!(
        core.world.get::<UiRect>(img).unwrap().size,
        Vec2::new(64.0, 32.0)
    );
    let cmds = core.ui_preview_commands(Vec2::new(1280.0, 720.0), 1.0);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, ember_runtime::hud::UiCommand::Mesh(m) if m.texture.is_some()))
    );
    assert!(core.ui_asset_errors().is_empty());
    // A missing texture is reported, and the preview still draws a placeholder.
    core.edit("texture", |w, _| {
        w.get_mut::<UiImage>(img).unwrap().image = "missing.png".into();
        Ok(())
    })
    .unwrap();
    let cmds = core.ui_preview_commands(Vec2::new(1280.0, 720.0), 1.0);
    assert!(!cmds.is_empty());
    assert_eq!(core.ui_asset_errors().len(), 1);
    // Play mode uses the viewport's DPI scale.
    // Previews use the editor's scale factor; play mode the one the host gives the game.
    core.ui_dpi_scale = 2.0;
    assert_eq!(core.ui_default_dpi(), 2.0);
    core.start_play().unwrap();
    core.play.as_mut().unwrap().sim.state.scale_factor = 1.5;
    core.step(1, 1.0 / 60.0).unwrap();
    assert_eq!(core.ui_state().unwrap()["dpi"], 1.5);
    assert_eq!(core.ui_default_dpi(), 1.5);
    core.stop_play();
}

#[test]
fn material_assets_create_read_write() {
    let (dir, mut core) = project();
    let path = core
        .create_material(
            "assets/materials\\stone.material.ron",
            Some(serde_json::json!({"roughness": 0.9, "filter": "Nearest"})),
            false,
        )
        .unwrap();
    assert_eq!(path, "assets/materials/stone.material.ron");
    assert!(dir.path().join(&path).is_file());
    let m = core.read_material(&path).unwrap();
    assert_eq!(m.roughness, 0.9);
    assert_eq!(
        m.filter,
        ember_runtime::core::lookdev::TextureFilter::Nearest
    );
    // Existing files are kept unless overwritten.
    assert!(core.create_material(&path, None, false).is_err());
    assert!(core.create_material(&path, None, true).is_ok());
    assert_eq!(core.read_material(&path).unwrap().roughness, 0.5);
    // Patches change only the given fields.
    let m = core
        .write_material(
            &path,
            serde_json::json!({"metallic": 1.0, "uv_transform": {"scale": [3.0, 3.0]}}),
        )
        .unwrap();
    assert_eq!(
        (m.metallic, m.roughness, m.uv_transform.scale.x),
        (1.0, 0.5, 3.0)
    );
    assert_eq!(core.read_material(&path).unwrap(), m);
    // Bad input is rejected without touching the file.
    for (bad_path, patch) in [
        (path.as_str(), serde_json::json!({"metalic": 1.0})),
        (path.as_str(), serde_json::json!({"roughness": "rough"})),
        (
            path.as_str(),
            serde_json::json!({"normal_texture": "../../x.png"}),
        ),
        ("assets/missing.material.ron", serde_json::json!({})),
        ("assets/wrong.ron", serde_json::json!({})),
    ] {
        assert!(core.write_material(bad_path, patch).is_err(), "{bad_path}");
    }
    assert_eq!(core.read_material(&path).unwrap(), m);
    assert!(
        core.create_material("../outside.material.ron", None, false)
            .is_err()
    );
    assert!(
        core.create_material(".hidden/x.material.ron", None, false)
            .is_err()
    );
    std::fs::write(dir.path().join("assets/broken.material.ron"), "(((").unwrap();
    assert!(core.read_material("assets/broken.material.ron").is_err());
}

#[test]
fn gltf_materials_extract_to_assets_and_textures() {
    let (dir, mut core) = project();
    let glb = ember_runtime::renderer::samples::crate_glb().unwrap();
    core.write_asset_bytes("assets/models/crate.glb", &glb)
        .unwrap();
    let out = core
        .extract_gltf_materials("assets/models/crate.glb", None, false)
        .unwrap();
    assert!(!out.materials.is_empty());
    assert!(!out.textures.is_empty());
    for p in out.materials.iter().chain(&out.textures) {
        assert!(p.starts_with("assets/models/crate_materials/"), "{p}");
        assert!(dir.path().join(p).is_file(), "{p}");
    }
    // Materials reference the extracted textures and load like any material asset.
    let m = core.read_material(&out.materials[0]).unwrap();
    let tex = m.base_color_texture.expect("base color texture extracted");
    assert!(out.textures.contains(&tex));
    let png = std::fs::read(dir.path().join(&tex)).unwrap();
    assert!(ember_runtime::renderer::image_data::decode_rgba8(&png).is_ok());
    // A second extraction refuses to overwrite, unless asked; a custom directory works.
    assert!(
        core.extract_gltf_materials("assets/models/crate.glb", None, false)
            .is_err()
    );
    assert!(
        core.extract_gltf_materials("assets/models/crate.glb", None, true)
            .is_ok()
    );
    let custom = core
        .extract_gltf_materials("assets/models/crate.glb", Some("assets/mats"), false)
        .unwrap();
    assert!(
        custom
            .materials
            .iter()
            .all(|p| p.starts_with("assets/mats/"))
    );
    // Missing or invalid models are errors.
    assert!(
        core.extract_gltf_materials("assets/models/none.glb", None, false)
            .is_err()
    );
    core.write_asset_text("assets/models/bad.glb", "not a model")
        .unwrap();
    assert!(
        core.extract_gltf_materials("assets/models/bad.glb", None, false)
            .is_err()
    );
    assert!(
        core.extract_gltf_materials("assets/models/crate.glb", Some("../escape"), false)
            .is_err()
    );
}

#[test]
fn play_mode_reports_the_edited_scene_file() {
    // Games restart with `scene.load(scene.current())`; in the editor that
    // must name the edited scene, as it does in the player.
    let (_dir, mut core) = project();
    core.set_audio_enabled(false);
    core.start_play().unwrap();
    let path = core.scene_path.clone();
    assert!(!path.is_empty());
    assert_eq!(core.play.as_ref().unwrap().sim.state.scene_path(), path);
    core.stop_play();
}

#[test]
fn ui_layout_helpers_compute_without_editing() {
    use ember_runtime::core::glam::Vec2;
    use ember_runtime::core::ui::{UiImage, UiRect};
    use ember_runtime::ui::layout::{AnchorPreset, Rect2};
    let (dir, mut core) = project();
    let screen = Vec2::new(1280.0, 720.0);
    let panel = core.create_ui(UiPreset::Panel, None).unwrap();
    let undo = core.history.undo_len();
    let layout = core.ui_layout(screen, 1.0);
    let target = Rect2::from_min_size(Vec2::new(40.0, 30.0), Vec2::new(200.0, 100.0));
    // Pure: the solved rect is returned, nothing is recorded.
    let solved = core.ui_rect_for(&layout, panel, target).unwrap();
    assert_eq!(core.history.undo_len(), undo);
    assert_ne!(*core.world.get::<UiRect>(panel).unwrap(), solved);
    core.world.insert(panel, solved).unwrap();
    let r = core.ui_layout(screen, 1.0);
    let sr = r.screen_rect(r.index_of(panel).unwrap());
    assert!((sr.min - target.min).length() < 0.01 && (sr.max - target.max).length() < 0.01);
    assert!(core.ui_rect_for(&layout, EntityId(999), target).is_err());
    assert!(
        core.ui_rect_for(
            &layout,
            panel,
            Rect2 {
                min: Vec2::splat(f32::INFINITY),
                max: Vec2::ONE
            }
        )
        .is_err()
    );
    // The anchor preset rect matches the undoable operation.
    let layout = core.ui_layout(screen, 1.0);
    let preview = core
        .ui_anchor_preset_rect(&layout, panel, AnchorPreset::TopRight, true, false)
        .unwrap();
    assert_eq!(core.history.undo_len(), undo);
    core.ui_anchor_preset(panel, AnchorPreset::TopRight, true, false, screen, 1.0)
        .unwrap();
    assert_eq!(*core.world.get::<UiRect>(panel).unwrap(), preview);
    assert_eq!(core.history.undo_label(), Some("Anchor preset"));
    // Hits on a precomputed layout equal the convenience method.
    let layout = core.ui_layout(screen, 1.0);
    let p = Vec2::new(100.0, 60.0);
    assert_eq!(
        core.ui_hit_in(&layout, p, false),
        core.ui_hit(p, screen, 1.0, false)
    );
    assert_eq!(core.ui_hit_in(&layout, p, false), vec![panel]);
    // Native size: computed without editing, applied only to fixed axes.
    image::RgbaImage::from_pixel(48, 24, image::Rgba([255, 255, 255, 255]))
        .save(dir.path().join("tile.png"))
        .unwrap();
    let img = core.create_ui(UiPreset::Image, None).unwrap();
    core.edit("texture", |w, _| {
        let mut i = w.get_mut::<UiImage>(img).unwrap();
        i.image = "tile.png".into();
        i.uv_rect.z = 0.5;
        Ok(())
    })
    .unwrap();
    let undo = core.history.undo_len();
    assert_eq!(core.ui_native_size_of(img).unwrap(), Vec2::new(24.0, 24.0));
    assert_eq!(core.history.undo_len(), undo);
    let mut rect = UiRect {
        anchor_min: Vec2::new(0.0, 0.5),
        anchor_max: Vec2::new(1.0, 0.5),
        size: Vec2::new(-10.0, 5.0),
        ..UiRect::default()
    };
    apply_native_size(&mut rect, Vec2::new(24.0, 24.0));
    assert_eq!(
        rect.size,
        Vec2::new(-10.0, 24.0),
        "stretched x keeps its margins"
    );
    assert!(core.ui_native_size_of(panel).is_err(), "no ui_image");
}

#[test]
fn world_canvas_layout_follows_the_given_camera() {
    use ember_runtime::core::glam::{Mat4, Vec2};
    use ember_runtime::renderer::CameraDesc;
    let (_dir, mut core) = project();
    let canvas = core.create_ui(UiPreset::WorldCanvas, None).unwrap();
    let screen = Vec2::new(800.0, 600.0);
    let panel = core.world.children(canvas)[0];
    let base = core.editor_camera.desc();
    let camera_at = |eye: Vec3| CameraDesc {
        view: Mat4::from_translation(eye).inverse(),
        position: eye,
        ..base
    };
    let width_from = |eye: Vec3| {
        let l = core.ui_layout_with(screen, 1.0, &camera_at(eye));
        l.index_of(panel).map(|i| l.screen_rect(i).size().x)
    };
    let near = width_from(Vec3::new(0.0, 2.0, 3.0)).expect("visible");
    let far = width_from(Vec3::new(0.0, 2.0, 12.0)).expect("visible");
    assert!(near > far * 2.0, "closer looks bigger: {near} vs {far}");
    let cmds = core.ui_preview_commands_with(screen, 1.0, &camera_at(Vec3::new(0.0, 2.0, 3.0)));
    assert!(!cmds.is_empty(), "the world panel is drawn");
}

#[test]
fn handle_solving_uses_driven_anchors() {
    use ember_runtime::core::glam::Vec2;
    use ember_runtime::core::ui::UiSlider;
    use ember_runtime::ui::layout::{AnchorPreset, Rect2};
    let (_dir, mut core) = project();
    let screen = Vec2::new(1280.0, 720.0);
    let slider = core.create_ui(UiPreset::Slider, None).unwrap();
    core.edit("value", |w, _| {
        let mut s = w.get_mut::<UiSlider>(slider).unwrap();
        s.min = 0.0;
        s.max = 1.0;
        s.value = 0.5;
        Ok(())
    })
    .unwrap();
    let handle = core.world.get::<UiSlider>(slider).unwrap().handle;
    let l = core.ui_layout(screen, 1.0);
    let before = l.screen_rect(l.index_of(handle).unwrap());
    let target = before.translate(Vec2::new(0.0, 3.0));
    let rect = core.ui_rect_for(&l, handle, target).unwrap();
    let near =
        |a: Rect2, b: Rect2| (a.min - b.min).length() < 0.01 && (a.max - b.max).length() < 0.01;
    let predicted = core.ui_screen_rect_for(&l, handle, &rect).unwrap();
    assert!(near(predicted, target), "{predicted:?} vs {target:?}");
    core.world.insert(handle, rect).unwrap();
    let l = core.ui_layout(screen, 1.0);
    let after = l.screen_rect(l.index_of(handle).unwrap());
    assert!(
        near(after, target),
        "moved without jumping or resizing: {after:?} vs {target:?}"
    );
    // Presets would only change anchors the slider overrides.
    assert!(core.ui_anchors_driven(&l, handle));
    assert!(
        core.ui_anchor_preset_rect(&l, handle, AnchorPreset::Center, false, false)
            .is_err()
    );
    assert!(!core.ui_anchors_driven(&l, slider));
}

#[test]
fn snapped_handle_drags_round_only_what_is_dragged() {
    use ember_runtime::core::glam::Vec2;
    use ember_runtime::core::ui::UiRect;
    use ember_runtime::ui::layout::Rect2;
    let (_dir, mut core) = project();
    let screen = Vec2::new(1280.0, 720.0);
    let panel = core.create_ui(UiPreset::Panel, None).unwrap();
    core.edit("size", |w, _| {
        let mut r = w.get_mut::<UiRect>(panel).unwrap();
        r.anchor_min = Vec2::splat(0.5);
        r.anchor_max = Vec2::splat(0.5);
        r.size = Vec2::new(105.0, 33.0);
        r.position = Vec2::new(1.0, 2.0);
        Ok(())
    })
    .unwrap();
    let l = core.ui_layout(screen, 1.0);
    let i = l.index_of(panel).unwrap();
    let sr = l.screen_rect(i);
    let scale = l.canvases[l.nodes[i].canvas].scale;
    // A snapped move rounds the position and never resizes.
    let moved = core
        .ui_rect_for_snapped(
            &l,
            panel,
            sr.translate(Vec2::new(3.0, 6.0) * scale),
            Some(UiSnap::Move(10.0)),
        )
        .unwrap();
    assert_eq!(moved.size, Vec2::new(105.0, 33.0));
    assert_eq!(moved.position, Vec2::new(0.0, 10.0));
    // An unsnapped move keeps fractional sizes exactly too.
    let free = core
        .ui_rect_for_snapped(
            &l,
            panel,
            sr.translate(Vec2::new(0.37, 0.0)),
            Some(UiSnap::Move(0.0)),
        )
        .unwrap();
    assert_eq!(free.size, Vec2::new(105.0, 33.0));
    // Dragging the right edge snaps that edge only.
    let local = l.nodes[i].rect;
    let wider = Rect2 {
        min: sr.min,
        max: sr.max + Vec2::new(7.0 * scale, 0.0),
    };
    let r = core
        .ui_rect_for_snapped(
            &l,
            panel,
            wider,
            Some(UiSnap::Edges(10.0, [false, false, true, false])),
        )
        .unwrap();
    core.world.insert(panel, r).unwrap();
    let l2 = core.ui_layout(screen, 1.0);
    let n = l2.node(panel).unwrap();
    let (after, parent) = (n.rect, n.parent_rect);
    assert!(
        (after.min - local.min).length() < 1e-3,
        "left and top stay: {after:?} vs {local:?}"
    );
    assert!((after.max.y - local.max.y).abs() < 1e-3, "bottom stays");
    let right = (after.max.x - parent.min.x) / 10.0;
    assert!(
        (right - right.round()).abs() < 1e-3,
        "right edge on the grid: {after:?}"
    );
    assert!(after.max.x > local.max.x, "it grew");
}

/// The review found `load_grading_profile` read the whole file before the 64 KiB check;
/// an oversized (here sparse, 256 MiB) file is now refused from its size alone.
#[test]
fn oversized_grading_profiles_are_refused_before_reading() {
    use ember_runtime::core::render_features::{GradingPreset, grading_profile_to_string};
    let (dir, mut core) = project();
    std::fs::create_dir_all(dir.path().join("gradings")).unwrap();
    let file = std::fs::File::create(dir.path().join("gradings/huge.grading.ron")).unwrap();
    file.set_len(256 << 20).unwrap();
    let err = core
        .load_grading_profile("gradings/huge.grading.ron", GradingTarget::Scene)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains(&format!("{} bytes", 256u64 << 20)) && err.contains("limit"),
        "refused from the file size, not after reading it: {err}"
    );
    // A small profile still loads.
    let text = grading_profile_to_string(&GradingPreset::Noir.grading()).unwrap();
    std::fs::write(dir.path().join("gradings/noir.grading.ron"), text).unwrap();
    core.load_grading_profile("gradings/noir.grading.ron", GradingTarget::Scene)
        .unwrap();
    assert_eq!(core.grading(GradingTarget::Scene).unwrap().saturation, 0.0);
}

/// Presets and profiles applied to a post-process volume override every field; a partial
/// grading overrides only the fields given, so the volume layers on the scene's look.
#[test]
fn volume_gradings_set_their_overrides() {
    use ember_runtime::core::render_features::{
        GradingField, GradingOverrides, GradingPreset, PostProcessVolume,
    };
    let (_dir, mut core) = project();
    let id = core.world.spawn_named("Volume");
    core.world.insert(id, PostProcessVolume::default()).unwrap();
    let target = GradingTarget::Entity(id);
    assert_eq!(
        core.grading_overrides(target),
        Some(GradingOverrides::default())
    );
    assert_eq!(core.grading_overrides(GradingTarget::Scene), None);
    core.apply_grading_preset(target, GradingPreset::Warm)
        .unwrap();
    assert_eq!(
        core.grading_overrides(target),
        Some(GradingOverrides::all())
    );
    let mut fields = GradingOverrides::default();
    fields.set(GradingField::VignetteIntensity, true);
    core.set_grading_fields(target, GradingPreset::Noir.grading(), fields)
        .unwrap();
    assert_eq!(core.grading_overrides(target), Some(fields));
    core.undo().unwrap();
    assert_eq!(
        core.grading_overrides(target),
        Some(GradingOverrides::all())
    );
}

#[test]
fn console_lists_each_compile_problem_once_and_drops_it_when_fixed() {
    let (_dir, mut core) = project();
    core.set_audio_enabled(false);
    let good =
        "export var speed: float = 1.0\nfn on_update(dt: float) { self.position.x += speed * dt }";
    let bad = "export var speed: float = 1.0\nfn on_update(dt: float) { self.position.x += speed + \"fast\" }";
    core.write_script("scripts/mover.spk", good, false).unwrap();
    let cube = core.world.find_by_name("Cube").unwrap();
    core.edit("Add script", |w, _| {
        w.insert(cube, ember_runtime::core::Script::new("scripts/mover.spk"))
            .map_err(|e| EditorError::Invalid(e.to_string()))
    })
    .unwrap();
    core.start_play().unwrap();
    core.step(2, 1.0 / 60.0).unwrap();
    let errors = |core: &EditorCore| core.log.error_count();
    assert_eq!(errors(&core), 0);
    // Saved with an error while playing: the editor lists it, the game's
    // reload (which fails on the same text) does not list it again.
    core.write_script("scripts/mover.spk", bad, true).unwrap();
    assert_eq!(errors(&core), 1, "{:?}", core.log.since(0));
    core.reload_changed_scripts();
    core.step(2, 1.0 / 60.0).unwrap();
    core.reload_changed_scripts();
    assert_eq!(errors(&core), 1, "reported once: {:?}", core.log.since(0));
    let entry = core
        .log
        .entries()
        .find(|e| e.level == LogLevel::Error)
        .unwrap();
    assert_eq!(entry.source, "scripts/mover.spk");
    assert!(entry.message.starts_with("error"), "{}", entry.message);
    // Fixed: the error leaves the console, so its count is what is wrong now.
    core.write_script("scripts/mover.spk", good, false).unwrap();
    core.step(2, 1.0 / 60.0).unwrap();
    assert_eq!(errors(&core), 0, "{:?}", core.log.since(0));
    // Another program saves it broken: the game's reload reports it, once.
    std::fs::write(core.project_dir.join("scripts/mover.spk"), bad).unwrap();
    core.reload_changed_scripts();
    core.step(2, 1.0 / 60.0).unwrap();
    assert_eq!(errors(&core), 1);
    core.report_script_problems(
        "scripts/mover.spk",
        &core.lint_script_source("scripts/mover.spk", bad),
    );
    assert_eq!(errors(&core), 1, "the editor's check adds no second line");
    // ...and the game's successful reload of the fix clears it.
    std::fs::write(core.project_dir.join("scripts/mover.spk"), good).unwrap();
    core.reload_changed_scripts();
    core.step(2, 1.0 / 60.0).unwrap();
    assert_eq!(errors(&core), 0, "{:?}", core.log.since(0));
}

#[test]
fn the_history_lists_its_steps_and_jumps_to_any_of_them() {
    use crate::rpc::methods::{Effects, dispatch};
    let (_dir, mut core) = project();
    let rpc = |core: &mut EditorCore, method: &str, params: serde_json::Value| {
        dispatch(core, None, method, &params, &mut Effects::default()).map_err(|e| format!("{e:?}"))
    };
    let base = core.history_steps().done.len();
    let a = core.create_entity("Wall", None, None).unwrap();
    core.create_entity("Pillar", None, None).unwrap();
    core.create_entity("Ramp", None, None).unwrap();
    let list = rpc(&mut core, "history.list", serde_json::json!({})).unwrap();
    let done: Vec<String> = serde_json::from_value(list["done"].clone()).unwrap();
    assert_eq!(
        &done[base..],
        ["Create Wall", "Create Pillar", "Create Ramp"]
    );
    // The opened scene is the saved one (the panel's "saved" tag).
    assert_eq!(list["saved"], serde_json::json!(0));
    // Back to right after the wall: two steps undone at once.
    let r = rpc(
        &mut core,
        "history.jump",
        serde_json::json!({"done": base + 1}),
    )
    .unwrap();
    assert_eq!(
        r["steps"],
        serde_json::json!(["Create Ramp", "Create Pillar"])
    );
    assert_eq!(r["undone"], 2);
    assert!(core.world.contains(a));
    assert!(core.world.find_by_name("Ramp").is_none());
    assert_eq!(
        core.history_steps().undone,
        ["Create Pillar", "Create Ramp"]
    );
    // And forward again.
    rpc(
        &mut core,
        "history.jump",
        serde_json::json!({"done": base + 3}),
    )
    .unwrap();
    assert!(core.world.find_by_name("Ramp").is_some());
    assert!(
        rpc(
            &mut core,
            "history.jump",
            serde_json::json!({"done": base + 4})
        )
        .is_err()
    );
    assert!(rpc(&mut core, "history.jump", serde_json::json!({"done": -1})).is_err());
}

#[test]
fn scene_bounds_cover_the_visible_level_not_lights_or_hidden_objects() {
    use ember_runtime::core::{Inactive, MeshSource, PointLight, Primitive, Transform};
    let (_dir, mut core) = project();
    core.new_scene("scenes/empty.scene.ron", "Empty").unwrap();
    assert_eq!(
        core.scene_bounds(),
        None,
        "an empty scene has nothing to frame"
    );
    // Only a light: its origin.
    let light = core.create_entity("Lamp", None, None).unwrap();
    core.edit("setup", |w, _| {
        w.insert(
            light,
            Transform::from_translation(Vec3::new(50.0, 9.0, 0.0)),
        )
        .unwrap();
        w.insert(light, PointLight::default()).unwrap();
        Ok(())
    })
    .unwrap();
    let (lo, hi) = core.scene_bounds().unwrap();
    assert!((lo - Vec3::new(50.0, 9.0, 0.0)).length() < 1e-3 && lo == hi);
    // A cube at the origin: the level is the cube, the far light does not stretch it,
    // and an inactive cube far away is left out.
    let cube = |core: &mut EditorCore, name: &str, at: Vec3| {
        let id = core.create_entity(name, None, None).unwrap();
        core.edit("setup", |w, _| {
            w.insert(id, Transform::from_translation(at)).unwrap();
            w.insert(
                id,
                MeshRenderer {
                    mesh: MeshSource::Primitive(Primitive::Cube),
                    ..Default::default()
                },
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
        id
    };
    cube(&mut core, "Box", Vec3::ZERO);
    let hidden = cube(&mut core, "Hidden", Vec3::new(-80.0, 0.0, 0.0));
    core.edit("hide", |w, _| {
        w.insert(hidden, Inactive::default()).unwrap();
        Ok(())
    })
    .unwrap();
    let (lo, hi) = core.scene_bounds().unwrap();
    assert!(
        lo.cmpge(Vec3::splat(-0.51)).all() && hi.cmple(Vec3::splat(0.51)).all(),
        "{lo} {hi}"
    );
}
