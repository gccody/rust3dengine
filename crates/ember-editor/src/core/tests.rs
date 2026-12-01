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
    core.preview_animation(root, Some("bend"), 0.5).unwrap();
    core.preview_animation(root, None, 0.0).unwrap();
    assert_eq!(*core.world.get::<Transform>(bone1).unwrap(), rest);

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
fn sandbox_navmesh_bakes_interactively_and_draws_debug_geometry() {
    let dir = tempfile::tempdir().unwrap();
    let sandbox = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox");
    copy_dir(&sandbox, dir.path());
    let mut core = EditorCore::open(dir.path(), false).unwrap();
    core.set_audio_enabled(false);
    assert!(core.nav_debug_geometry().is_none(), "nothing baked yet");
    let report = core.nav_bake(None).unwrap();
    assert_eq!(report.path, "navmesh/main.navmesh");
    assert!(report.polys > 0 && report.links == 1, "{report:?}");
    // Interactive: well under a second even in a debug build.
    assert!(report.total_ms < 2000.0, "{report:?}");
    assert!(core.assets.exists("navmesh/main.navmesh"));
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
    assert!(core.nav_debug_geometry().is_some());
    core.stop_play();
    assert_eq!(core.undo().unwrap().as_deref(), Some("Bake navmesh"));
    let (_, surface) = ember_runtime::navigation::surface_entity(&core.world).unwrap();
    assert!(
        surface.baked_path.is_empty(),
        "undo restores the previous path"
    );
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
