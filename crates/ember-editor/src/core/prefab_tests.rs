//! Editor prefab workflows: linking, overrides, apply/revert, unpack,
//! prefab edit mode, hot reload and undo/redo of each (files included).

use std::path::Path;
use std::time::{Duration, SystemTime};

use super::*;
use ember_runtime::core::glam::{Vec3, Vec4};
use ember_runtime::core::{
    ComponentKind, FieldValue, MeshRenderer, PointLight, PrefabInstance, Script,
};

fn project() -> (tempfile::TempDir, EditorCore) {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    (dir, core)
}

fn read(dir: &Path, path: &str) -> Option<String> {
    std::fs::read_to_string(dir.join(path)).ok()
}

/// Writes a file as another program would, with a modification time that
/// is guaranteed to differ from the previous one.
fn write_externally(dir: &Path, path: &str, text: &str) {
    let full = dir.join(path);
    let previous = std::fs::metadata(&full).and_then(|m| m.modified()).ok();
    std::fs::write(&full, text).unwrap();
    let t = previous
        .map(|t| t + Duration::from_secs(5))
        .unwrap_or_else(SystemTime::now);
    std::fs::File::options()
        .write(true)
        .open(&full)
        .unwrap()
        .set_modified(t)
        .unwrap();
}

fn color(core: &EditorCore, id: EntityId) -> Vec4 {
    core.world
        .get::<MeshRenderer>(id)
        .unwrap()
        .material
        .base_color
}

fn instance(core: &EditorCore, id: EntityId) -> PrefabInstance {
    (*core.world.get::<PrefabInstance>(id).unwrap()).clone()
}

/// The starter cube with a child light, made into a prefab.
fn lamp(core: &mut EditorCore) -> (EntityId, String) {
    let cube = core.world.find_by_name("Cube").unwrap();
    let light = core.create_entity("Light", Some(cube), None).unwrap();
    core.edit("Add light", |w, _| {
        w.insert(light, PointLight::default())
            .map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    let path = core.create_prefab(cube, "prefabs/lamp.prefab.ron").unwrap();
    (cube, path)
}

#[test]
fn creating_a_prefab_links_the_entity_and_undo_removes_the_file() {
    let (dir, mut core) = project();
    let (cube, path) = lamp(&mut core);
    assert!(read(dir.path(), &path).is_some());
    let inst = instance(&core, cube);
    assert_eq!(inst.path, path);
    assert_eq!(inst.entities.len(), 2);
    assert!(inst.overrides.is_empty(), "{:?}", inst.overrides);
    assert_eq!(core.history.undo_label(), Some("Create prefab Cube"));
    let info = core.prefab_info(cube).unwrap();
    assert!(info.is_root);

    core.undo().unwrap();
    assert!(!core.world.has::<PrefabInstance>(cube));
    assert!(
        read(dir.path(), &path).is_none(),
        "undo deletes the new file"
    );
    core.redo().unwrap();
    assert!(core.world.has::<PrefabInstance>(cube));
    assert!(read(dir.path(), &path).is_some());

    // Bad paths and members are rejected.
    assert!(core.create_prefab(cube, "prefabs/x.ron").is_err());
    assert!(core.create_prefab(cube, "../x.prefab.ron").is_err());
    let light = inst.entities["2"];
    assert!(
        core.create_prefab(light, "prefabs/light.prefab.ron")
            .is_err()
    );
}

#[test]
fn instances_are_linked_and_overrides_follow_edits() {
    let (_dir, mut core) = project();
    let (_, path) = lamp(&mut core);
    let a = core
        .instantiate_prefab(&path, None, Some(Vec3::new(5.0, 0.0, 0.0)))
        .unwrap();
    assert_eq!(core.world.children(a).len(), 1);
    // Editing an instance records an override in the same undo step.
    core.edit("Recolor", |w, _| {
        w.get_mut::<MeshRenderer>(a).unwrap().material.base_color = Vec4::new(0.0, 0.0, 1.0, 1.0);
        Ok(())
    })
    .unwrap();
    let overrides = core.prefab_overrides(a).unwrap();
    assert!(
        overrides
            .iter()
            .any(|o| o.component.as_deref() == Some("mesh_renderer")),
        "{overrides:?}"
    );
    core.undo().unwrap();
    assert!(
        !core
            .prefab_overrides(a)
            .unwrap()
            .iter()
            .any(|o| o.component.as_deref() == Some("mesh_renderer"))
    );
    core.undo().unwrap();
    assert!(!core.world.contains(a), "instantiation is undoable");
    core.redo().unwrap();
    assert!(core.world.contains(a));
    assert!(core.prefab_overrides(EntityId(9999)).is_err());
    let plain = core.create_entity("Plain", None, None).unwrap();
    assert!(core.prefab_overrides(plain).is_err());
}

#[test]
fn apply_and_revert_per_component_are_undoable_with_the_file() {
    let (dir, mut core) = project();
    let (cube, path) = lamp(&mut core);
    let other = core.instantiate_prefab(&path, None, None).unwrap();
    let original = read(dir.path(), &path).unwrap();
    core.edit("Edit", |w, _| {
        w.get_mut::<MeshRenderer>(cube).unwrap().material.base_color =
            Vec4::new(0.0, 1.0, 0.0, 1.0);
        w.insert(cube, Name("Green Lamp".into()))
            .map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    let n = core
        .apply_prefab_overrides(cube, None, Some(ComponentKind::MeshRenderer))
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(color(&core, other), Vec4::new(0.0, 1.0, 0.0, 1.0));
    assert_eq!(core.world.name(other), "Cube", "the name stays an override");
    assert_ne!(read(dir.path(), &path).unwrap(), original);

    // Undo puts back the file and the other instance.
    core.undo().unwrap();
    assert_eq!(read(dir.path(), &path).unwrap(), original);
    assert_ne!(color(&core, other), Vec4::new(0.0, 1.0, 0.0, 1.0));
    assert_eq!(color(&core, cube), Vec4::new(0.0, 1.0, 0.0, 1.0));
    core.redo().unwrap();
    assert_eq!(color(&core, other), Vec4::new(0.0, 1.0, 0.0, 1.0));
    // The prefab cache follows the restored files.
    let third = core.instantiate_prefab(&path, None, None).unwrap();
    assert_eq!(color(&core, third), Vec4::new(0.0, 1.0, 0.0, 1.0));

    // Revert the name only, then undo it.
    let n = core
        .revert_prefab_overrides(cube, Some("1"), Some(ComponentKind::Name))
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(core.world.name(cube), "Cube");
    core.undo().unwrap();
    assert_eq!(core.world.name(cube), "Green Lamp");
    // Errors leave everything as it was.
    assert!(
        core.apply_prefab_overrides(EntityId(4242), None, None)
            .is_err()
    );
}

#[test]
fn unpack_is_undoable() {
    let (_dir, mut core) = project();
    let (cube, _) = lamp(&mut core);
    let light = instance(&core, cube).entities["2"];
    assert!(
        core.unpack_prefab(light, false).is_err(),
        "members are not roots"
    );
    core.unpack_prefab(cube, true).unwrap();
    assert!(core.prefab_info(cube).is_none());
    assert!(core.prefab_info(light).is_none());
    core.undo().unwrap();
    assert!(core.prefab_info(light).is_some());
}

#[test]
fn nested_prefabs_and_cycles_through_the_editor() {
    let (_dir, mut core) = project();
    let (cube, lamp_path) = lamp(&mut core);
    let street = core.create_entity("Street", None, None).unwrap();
    core.set_parent(cube, Some(street)).unwrap();
    let street_path = core
        .create_prefab(street, "prefabs/street.prefab.ron")
        .unwrap();
    // The lamp is now part of the street instance (a nested prefab).
    assert!(core.prefab_info(cube).is_some_and(|m| m.root == street));
    let instances = core.prefab_instances(&lamp_path).unwrap();
    assert_eq!(instances, vec![(street, false)]);
    assert_eq!(
        core.prefab_instances(&street_path).unwrap(),
        vec![(street, true)]
    );
    // A prefab containing itself is rejected and nothing is written.
    let undo = core.history.undo_len();
    let s2 = core.instantiate_prefab(&street_path, None, None).unwrap();
    core.set_parent(s2, Some(street)).unwrap();
    let undo2 = core.history.undo_len();
    assert!(core.apply_prefab_overrides(street, None, None).is_err());
    assert_eq!(core.history.undo_len(), undo2);
    assert!(undo2 > undo);
}

#[test]
fn prefab_edit_mode_saves_and_propagates_undoably() {
    let (dir, mut core) = project();
    let (cube, path) = lamp(&mut core);
    let other = core.instantiate_prefab(&path, None, None).unwrap();
    let scene_undo = core.history.undo_len();
    let root = core.open_prefab(&path).unwrap();
    assert_eq!(core.prefab_mode(), Some(path.as_str()));
    assert!(core.start_play().is_err());
    assert_eq!(core.history.undo_len(), 0, "the prefab has its own history");
    core.edit("Recolor prefab", |w, _| {
        w.get_mut::<MeshRenderer>(root).unwrap().material.base_color =
            Vec4::new(1.0, 0.0, 1.0, 1.0);
        Ok(())
    })
    .unwrap();
    assert!(
        core.open_scene("scenes/main.scene.ron").is_err(),
        "unsaved prefab"
    );
    core.save_scene(None).unwrap();
    assert!(
        read(dir.path(), &path)
            .unwrap()
            .contains("(1.0, 0.0, 1.0, 1.0)")
    );
    core.close_prefab(false).unwrap();
    assert_eq!(core.prefab_mode(), None);
    assert_eq!(core.scene_path, "scenes/main.scene.ron");
    assert_eq!(color(&core, other), Vec4::new(1.0, 0.0, 1.0, 1.0));
    assert_eq!(color(&core, cube), Vec4::new(1.0, 0.0, 1.0, 1.0));
    // The propagation is one undo step of the scene, file included.
    assert_eq!(core.history.undo_len(), scene_undo + 1);
    core.undo().unwrap();
    assert!(
        !read(dir.path(), &path)
            .unwrap()
            .contains("(1.0, 0.0, 1.0, 1.0)")
    );
    assert_ne!(color(&core, other), Vec4::new(1.0, 0.0, 1.0, 1.0));
    // Closing without saving discards changes.
    let root = core.open_prefab(&path).unwrap();
    core.rename_entity(root, "Changed").unwrap();
    core.close_prefab(false).unwrap();
    assert!(!read(dir.path(), &path).unwrap().contains("Changed"));
    assert!(core.close_prefab(false).is_err());
}

#[test]
fn prefab_files_changed_on_disk_update_instances() {
    let (dir, mut core) = project();
    let (cube, path) = lamp(&mut core);
    core.edit("Move", |w, _| {
        w.insert(cube, Transform::from_translation(Vec3::new(0.0, 4.0, 0.0)))
            .map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    assert!(core.poll_asset_changes().is_empty());
    let depth = core.history.undo_len();
    let text = read(dir.path(), &path).unwrap();
    write_externally(dir.path(), &path, &text.replace("\"Light\"", "\"Bulb\""));
    assert_eq!(core.reload_changed_scripts(), vec![path.clone()]);
    let light = instance(&core, cube).entities["2"];
    assert_eq!(core.world.name(light), "Bulb");
    assert_eq!(
        core.world.get::<Transform>(cube).unwrap().translation,
        Vec3::new(0.0, 4.0, 0.0),
        "overrides survive"
    );
    // The reload is one undo step on top of the history, which is kept.
    assert_eq!(core.history.undo_len(), depth + 1);
    assert!(core.history.undo_label().unwrap().starts_with("Reload"));
    assert!(core.undo().unwrap().unwrap().starts_with("Reload"));
    assert_eq!(core.world.name(light), "Light", "previous version shown");
    assert!(
        read(dir.path(), &path).unwrap().contains("\"Bulb\""),
        "the file is not touched"
    );
    core.redo().unwrap();
    assert_eq!(core.world.name(light), "Bulb");

    // Through the automation API the same change is undoable.
    let text = read(dir.path(), &path).unwrap();
    core.write_asset(&path, text.replace("\"Bulb\"", "\"Lantern\"").as_bytes())
        .unwrap();
    assert_eq!(core.world.name(light), "Lantern");
    core.undo().unwrap();
    assert_eq!(core.world.name(light), "Bulb");
    assert!(read(dir.path(), &path).unwrap().contains("\"Bulb\""));
}

#[test]
fn scenes_save_instances_compactly_and_reload_them() {
    let (dir, mut core) = project();
    let (cube, path) = lamp(&mut core);
    let b = core
        .instantiate_prefab(&path, None, Some(Vec3::new(3.0, 0.0, 0.0)))
        .unwrap();
    core.save_scene(None).unwrap();
    let text = read(dir.path(), "scenes/main.scene.ron").unwrap();
    assert!(text.contains("prefab_instance"), "{text}");
    assert!(
        !text.contains("\"Light\""),
        "members are not stored: {text}"
    );
    let before: Vec<_> = core
        .world
        .entities()
        .iter()
        .map(|e| core.world.record(*e).unwrap())
        .collect();
    core.open_scene("scenes/main.scene.ron").unwrap();
    let after: Vec<_> = core
        .world
        .entities()
        .iter()
        .map(|e| core.world.record(*e).unwrap())
        .collect();
    assert_eq!(before, after);
    assert!(core.prefab_info(b).is_some() && core.prefab_info(cube).is_some());
    // Saving again is byte-identical.
    core.save_scene(None).unwrap();
    assert_eq!(read(dir.path(), "scenes/main.scene.ron").unwrap(), text);
    // Play mode sees the expanded instances.
    core.start_play().unwrap();
    assert_eq!(core.active_world().children(b).len(), 1);
    let copy = core.instantiate_prefab(&path, None, None).unwrap();
    assert!(
        core.prefab_info(copy).is_none(),
        "play-mode copies are plain"
    );
    core.stop_play();
}

#[test]
fn pasting_clears_outside_references_from_other_scenes() {
    let (_dir, mut core) = project();
    let camera = core.world.find_by_name("Main Camera").unwrap();
    let e = core.create_entity("Follower", None, None).unwrap();
    core.edit("Script", |w, _| {
        let mut s = Script::new("scripts/f.spk");
        s.fields.insert("target".into(), FieldValue::Entity(camera));
        w.insert(e, s).map_err(|err| invalid(err.to_string()))
    })
    .unwrap();
    let text = core.copy_entities(&[e]).unwrap();
    let same = core.paste_entities(&text, None).unwrap()[0];
    assert_eq!(
        core.world.get::<Script>(same).unwrap().fields["target"],
        FieldValue::Entity(camera)
    );
    core.new_scene("scenes/other.scene.ron", "Other").unwrap();
    let unrelated = core.create_entity("Unrelated", None, None).unwrap();
    let pasted = core.paste_entities(&text, None).unwrap()[0];
    let target = core.world.get::<Script>(pasted).unwrap().fields["target"].clone();
    assert_eq!(target, FieldValue::Entity(EntityId::INVALID));
    assert_ne!(target, FieldValue::Entity(unrelated));
}

#[test]
fn nested_prefabs_applied_inside_prefab_mode_reach_the_waiting_scene() {
    let (_dir, mut core) = project();
    let (cube, _) = lamp(&mut core);
    let street = core.create_entity("Street", None, None).unwrap();
    core.set_parent(cube, Some(street)).unwrap();
    let street_path = core
        .create_prefab(street, "prefabs/street.prefab.ron")
        .unwrap();
    core.open_prefab(&street_path).unwrap();
    // Inside the street prefab, the lamp is a linked instance of its own.
    let inner = core.world.find_by_name("Cube").unwrap();
    assert!(core.prefab_info(inner).unwrap().is_root);
    core.edit("Recolor lamp", |w, _| {
        w.get_mut::<MeshRenderer>(inner)
            .unwrap()
            .material
            .base_color = Vec4::new(1.0, 1.0, 0.0, 1.0);
        Ok(())
    })
    .unwrap();
    core.apply_prefab_overrides(inner, None, Some(ComponentKind::MeshRenderer))
        .unwrap();
    core.close_prefab(false).unwrap();
    assert_eq!(color(&core, cube), Vec4::new(1.0, 1.0, 0.0, 1.0));
}

#[test]
fn save_all_saves_the_prefab_and_the_waiting_scene() {
    let (dir, mut core) = project();
    let (_, path) = lamp(&mut core);
    core.create_entity("Unsaved", None, None).unwrap();
    let root = core.open_prefab(&path).unwrap();
    core.rename_entity(root, "Renamed").unwrap();
    assert_eq!(
        core.unsaved_documents(),
        vec![path.clone(), "scenes/main.scene.ron".to_string()]
    );
    let saved = core.save_all().unwrap();
    assert_eq!(
        saved,
        vec![path.clone(), "scenes/main.scene.ron".to_string()]
    );
    assert!(core.unsaved_documents().is_empty());
    assert_eq!(core.prefab_mode(), None);
    assert!(read(dir.path(), &path).unwrap().contains("Renamed"));
    assert!(
        read(dir.path(), "scenes/main.scene.ron")
            .unwrap()
            .contains("Unsaved")
    );
}

#[test]
fn undoing_a_reload_keeps_earlier_steps_and_never_touches_the_file() {
    let (dir, mut core) = project();
    let (cube, path) = lamp(&mut core);
    core.save_scene(None).unwrap();
    core.edit("Move", |w, _| {
        w.insert(cube, Transform::from_translation(Vec3::new(0.0, 4.0, 0.0)))
            .map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    let light = instance(&core, cube).entities["2"];
    let text = read(dir.path(), &path).unwrap();
    write_externally(dir.path(), &path, &text.replace("\"Light\"", "\"Bulb\""));
    core.poll_asset_changes();
    assert_eq!(core.world.name(light), "Bulb");
    assert!(warned_info(&core, "Reload"));
    // Undo the reload, then the move made before it.
    core.undo().unwrap();
    assert_eq!(core.world.name(light), "Light");
    assert_eq!(core.undo().unwrap().as_deref(), Some("Move"));
    assert_ne!(
        core.world.get::<Transform>(cube).unwrap().translation,
        Vec3::new(0.0, 4.0, 0.0),
        "the earlier step was undone"
    );
    // What the editor shows is what the scene saves: the previous name is
    // an override on top of the file, which was never touched.
    core.save_scene(None).unwrap();
    core.open_scene("scenes/main.scene.ron").unwrap();
    let light = instance(&core, cube).entities["2"];
    assert_eq!(core.world.name(light), "Light");
    assert!(read(dir.path(), &path).unwrap().contains("\"Bulb\""));
    assert!(!core.prefab_overrides(cube).unwrap().is_empty());
}

/// Reloads `lamp` after renaming its light on disk to `name`.
fn rename_light_externally(dir: &Path, core: &mut EditorCore, path: &str, from: &str, to: &str) {
    let text = read(dir, path).unwrap();
    write_externally(
        dir,
        path,
        &text.replace(&format!("\"{from}\""), &format!("\"{to}\"")),
    );
    core.poll_asset_changes();
}

#[test]
fn an_undone_reload_saves_what_is_shown_touched_or_not() {
    for touch in [false, true] {
        let (dir, mut core) = project();
        let (cube, path) = lamp(&mut core);
        core.save_scene(None).unwrap();
        let light = instance(&core, cube).entities["2"];
        rename_light_externally(dir.path(), &mut core, &path, "Light", "Bulb");
        core.undo().unwrap();
        assert_eq!(core.world.name(light), "Light");
        if touch {
            // Editing the instance afterwards keeps the shown name.
            core.edit("Move", |w, _| {
                w.insert(cube, Transform::from_translation(Vec3::new(1.0, 2.0, 3.0)))
                    .map_err(|e| invalid(e.to_string()))
            })
            .unwrap();
            assert_eq!(core.world.name(light), "Light");
        }
        // A later change of the file keeps the override too.
        rename_light_externally(dir.path(), &mut core, &path, "Bulb", "Lamp");
        assert_eq!(core.world.name(light), "Light", "touch = {touch}");
        core.save_scene(None).unwrap();
        core.open_scene("scenes/main.scene.ron").unwrap();
        let light = instance(&core, cube).entities["2"];
        assert_eq!(core.world.name(light), "Light", "touch = {touch}");
        if touch {
            assert_eq!(
                core.world.get::<Transform>(cube).unwrap().translation,
                Vec3::new(1.0, 2.0, 3.0)
            );
        }
    }
}

#[test]
fn a_redone_reload_saves_the_file_version_without_overrides() {
    let (dir, mut core) = project();
    let (cube, path) = lamp(&mut core);
    core.save_scene(None).unwrap();
    let light = instance(&core, cube).entities["2"];
    rename_light_externally(dir.path(), &mut core, &path, "Light", "Bulb");
    core.undo().unwrap();
    core.redo().unwrap();
    assert_eq!(core.world.name(light), "Bulb");
    assert!(core.prefab_overrides(cube).unwrap().is_empty());
    core.save_scene(None).unwrap();
    core.open_scene("scenes/main.scene.ron").unwrap();
    let light = instance(&core, cube).entities["2"];
    assert_eq!(core.world.name(light), "Bulb");
    assert!(core.prefab_overrides(cube).unwrap().is_empty());
    // And it follows the next change of the file.
    rename_light_externally(dir.path(), &mut core, &path, "Bulb", "Lamp");
    assert_eq!(core.world.name(light), "Lamp");
}

#[test]
fn prefab_changes_seen_while_editing_a_prefab_are_one_scene_step() {
    let (dir, mut core) = project();
    let (cube, path) = lamp(&mut core);
    core.edit("Move", |w, _| {
        w.insert(cube, Transform::from_translation(Vec3::new(0.0, 4.0, 0.0)))
            .map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    let scene_depth = core.history.undo_len();
    core.open_prefab(&path).unwrap();
    let text = read(dir.path(), &path).unwrap();
    write_externally(dir.path(), &path, &text.replace("\"Light\"", "\"Bulb\""));
    core.poll_asset_changes();
    core.close_prefab(false).unwrap();
    let light = instance(&core, cube).entities["2"];
    assert_eq!(core.world.name(light), "Bulb");
    assert_eq!(core.history.undo_len(), scene_depth + 1, "history kept");
    assert!(
        core.history
            .undo_label()
            .unwrap()
            .starts_with("Update instances")
    );
    core.undo().unwrap();
    assert_eq!(core.world.name(light), "Light");
    assert_eq!(core.undo().unwrap().as_deref(), Some("Move"));
}

fn warned_info(core: &EditorCore, needle: &str) -> bool {
    core.log.entries().any(|e| e.message.contains(needle))
}

#[test]
fn unique_instance_names_stay_out_of_the_prefab() {
    let (dir, mut core) = project();
    // A prefab whose child shares the root's name.
    let root = core.create_entity("Crate", None, None).unwrap();
    core.create_entity("Crate", Some(root), None).unwrap();
    core.create_prefab(root, "prefabs/crate.prefab.ron")
        .unwrap();
    core.delete_entities(&[root]).unwrap();
    // The first drop keeps the name: its own child does not count.
    let a = core
        .instantiate_prefab_named("prefabs/crate.prefab.ron", None, None, true)
        .unwrap();
    assert_eq!(core.world.name(a), "Crate");
    let b = core
        .instantiate_prefab_named("prefabs/crate.prefab.ron", None, None, true)
        .unwrap();
    assert_eq!(core.world.name(b), "Crate (2)");
    // Apply all on the renamed instance with another change.
    core.edit("Add mesh", |w, _| {
        w.insert(b, MeshRenderer::default())
            .map_err(|e| invalid(e.to_string()))?;
        Ok(())
    })
    .unwrap();
    core.apply_prefab_overrides(b, None, None).unwrap();
    let text = read(dir.path(), "prefabs/crate.prefab.ron").unwrap();
    assert!(!text.contains("Crate (2)"), "{text}");
    assert!(text.contains("mesh_renderer"), "{text}");
    assert_eq!(core.world.name(a), "Crate");
    assert_eq!(core.world.name(b), "Crate (2)");
    assert!(core.world.get::<MeshRenderer>(a).is_some());
}

#[test]
fn closing_a_prefab_returns_to_the_scene_camera() {
    let (_dir, mut core) = project();
    let (_cube, path) = lamp(&mut core);
    let scene_view = EditorCamera {
        focus: Vec3::new(40.0, 2.0, -12.0),
        distance: 33.0,
        ortho: true,
        ..Default::default()
    };
    core.editor_camera = scene_view;
    assert!(!core.has_prefab_view(&path));
    core.open_prefab(&path).unwrap();
    // The prefab is framed (the GUI moves the camera onto it).
    let prefab_view = EditorCamera {
        focus: Vec3::new(0.0, 0.5, 0.0),
        distance: 3.0,
        ..Default::default()
    };
    core.editor_camera = prefab_view;
    core.close_prefab(false).unwrap();
    assert_eq!(core.editor_camera, scene_view, "the scene's view is back");
    // Reopening shows the prefab as it was left; closing again restores
    // the scene's view once more.
    assert!(core.has_prefab_view(&path));
    assert!(core.has_prefab_view(&format!("./{path}")));
    core.open_prefab(&path).unwrap();
    assert_eq!(core.editor_camera, prefab_view);
    core.close_prefab(true).unwrap();
    assert_eq!(core.editor_camera, scene_view);
    // Leaving through a scene switch restores it too.
    core.open_prefab(&path).unwrap();
    core.editor_camera = EditorCamera::default();
    core.open_scene("scenes/main.scene.ron").unwrap();
    assert_eq!(core.editor_camera, scene_view);
}

/// Opens `path` in prefab mode, recolours its root and saves it.
fn recolor_prefab(core: &mut EditorCore, path: &str, c: Vec4) {
    let root = core.open_prefab(path).unwrap();
    core.edit("Recolor", |w, _| {
        w.get_mut::<MeshRenderer>(root).unwrap().material.base_color = c;
        Ok(())
    })
    .unwrap();
    core.save_scene(None).unwrap();
    core.close_prefab(false).unwrap();
}

/// The point light's range in the first child of `root` that has one.
fn light_range(core: &EditorCore, root: EntityId) -> f32 {
    core.world
        .descendants(root)
        .into_iter()
        .find_map(|c| core.world.get::<PointLight>(c).map(|l| l.range))
        .unwrap()
}

#[test]
fn variants_follow_their_base_and_keep_their_own_changes() {
    let (dir, mut core) = project();
    let (_cube, base) = lamp(&mut core);
    // From the Assets panel: a variant file whose root is an instance of
    // the base, one undo step that removes the file again.
    let undo = core.history.undo_len();
    let variant = core
        .create_prefab_variant(&base, Some("prefabs/lamp_red.prefab.ron"))
        .unwrap();
    assert_eq!(core.history.undo_len(), undo + 1);
    assert_eq!(
        core.prefab_base(&variant).unwrap().as_deref(),
        Some(base.as_str())
    );
    assert_eq!(core.prefab_base(&base).unwrap(), None);
    assert!(
        core.create_prefab_variant(&base, Some(&variant)).is_err(),
        "exists"
    );
    assert!(core.create_prefab_variant(&base, Some(&base)).is_err());
    assert!(
        core.create_prefab_variant("prefabs/none.prefab.ron", Some("prefabs/x.prefab.ron"))
            .is_err()
    );
    // Without a path (the Assets context menu) it goes next to the base,
    // numbered once the name is taken.
    let stem = base.strip_suffix(".prefab.ron").unwrap();
    let a = core.create_prefab_variant(&base, None).unwrap();
    assert_eq!(a, format!("{stem}_variant.prefab.ron"));
    let b = core.create_prefab_variant(&base, None).unwrap();
    assert_ne!(a, b);
    assert!(b.ends_with(".prefab.ron") && b.starts_with(stem), "{b}");
    assert_eq!(
        core.prefab_base(&b).unwrap().as_deref(),
        Some(base.as_str())
    );
    // The variant's own change: red.
    recolor_prefab(&mut core, &variant, Vec4::new(1.0, 0.0, 0.0, 1.0));
    let v = core.instantiate_prefab(&variant, None, None).unwrap();
    assert_eq!(core.world.name(v), "Cube Variant");
    assert_eq!(color(&core, v), Vec4::new(1.0, 0.0, 0.0, 1.0));
    // An edit of the base (the light's range) reaches the variant's
    // instances; the variant's colour stays its own.
    let root = core.open_prefab(&base).unwrap();
    let light = core.world.children(root)[0];
    core.edit("Range", |w, _| {
        w.get_mut::<PointLight>(light).unwrap().range = 42.0;
        Ok(())
    })
    .unwrap();
    core.save_scene(None).unwrap();
    core.close_prefab(false).unwrap();
    assert_eq!(light_range(&core, v), 42.0);
    assert_eq!(color(&core, v), Vec4::new(1.0, 0.0, 0.0, 1.0));
    // So does a base colour change where the variant did not change it:
    // a second variant without overrides follows it.
    let plain = core
        .create_prefab_variant(&base, Some("prefabs/lamp_plain.prefab.ron"))
        .unwrap();
    let p = core.instantiate_prefab(&plain, None, None).unwrap();
    recolor_prefab(&mut core, &base, Vec4::new(0.0, 0.0, 1.0, 1.0));
    assert_eq!(color(&core, p), Vec4::new(0.0, 0.0, 1.0, 1.0));
    assert_eq!(color(&core, v), Vec4::new(1.0, 0.0, 0.0, 1.0));
    // Reopening the project keeps it all (the files are the truth).
    core.save_scene(None).unwrap();
    let mut reopened = EditorCore::open(dir.path(), true).unwrap();
    let v2 = reopened.instantiate_prefab(&variant, None, None).unwrap();
    assert_eq!(color(&reopened, v2), Vec4::new(1.0, 0.0, 0.0, 1.0));
    assert_eq!(light_range(&reopened, v2), 42.0);
}

#[test]
fn a_variant_made_from_an_instance_keeps_its_overrides_and_links_it() {
    let (_dir, mut core) = project();
    let (_cube, base) = lamp(&mut core);
    let inst = core.instantiate_prefab(&base, None, None).unwrap();
    core.edit("Green", |w, _| {
        w.get_mut::<MeshRenderer>(inst).unwrap().material.base_color =
            Vec4::new(0.0, 1.0, 0.0, 1.0);
        Ok(())
    })
    .unwrap();
    // The prefab instance header's "Create Variant".
    let variant = core
        .create_prefab(inst, "prefabs/lamp_green.prefab.ron")
        .unwrap();
    assert_eq!(
        core.prefab_base(&variant).unwrap().as_deref(),
        Some(base.as_str())
    );
    assert_eq!(
        instance(&core, inst).path,
        variant,
        "the instance now uses the variant"
    );
    assert_eq!(color(&core, inst), Vec4::new(0.0, 1.0, 0.0, 1.0));
    let root = core.open_prefab(&base).unwrap();
    let light = core.world.children(root)[0];
    core.edit("Range", |w, _| {
        w.get_mut::<PointLight>(light).unwrap().range = 7.5;
        Ok(())
    })
    .unwrap();
    core.save_scene(None).unwrap();
    core.close_prefab(false).unwrap();
    assert_eq!(light_range(&core, inst), 7.5);
    assert_eq!(color(&core, inst), Vec4::new(0.0, 1.0, 0.0, 1.0));
}

#[test]
fn variants_of_prefabs_with_nested_prefabs_follow_the_nested_prefab() {
    let (_dir, mut core) = project();
    let (cube, lamp_path) = lamp(&mut core);
    let street = core.create_entity("Street", None, None).unwrap();
    core.set_parent(cube, Some(street)).unwrap();
    let street_path = core
        .create_prefab(street, "prefabs/street.prefab.ron")
        .unwrap();
    let variant = core
        .create_prefab_variant(&street_path, Some("prefabs/street_night.prefab.ron"))
        .unwrap();
    let v = core.instantiate_prefab(&variant, None, None).unwrap();
    // An edit of the innermost prefab (the lamp) reaches the variant.
    let root = core.open_prefab(&lamp_path).unwrap();
    let light = core.world.children(root)[0];
    core.edit("Range", |w, _| {
        w.get_mut::<PointLight>(light).unwrap().range = 13.0;
        Ok(())
    })
    .unwrap();
    core.save_scene(None).unwrap();
    core.close_prefab(false).unwrap();
    assert_eq!(light_range(&core, v), 13.0);
    // And a variant of the variant follows both.
    let deeper = core
        .create_prefab_variant(&variant, Some("prefabs/street_night_rain.prefab.ron"))
        .unwrap();
    let d = core.instantiate_prefab(&deeper, None, None).unwrap();
    assert_eq!(light_range(&core, d), 13.0);
    assert_eq!(
        core.prefab_base(&deeper).unwrap().as_deref(),
        Some(variant.as_str())
    );
}

#[test]
fn locked_children_make_an_instance_one_piece_without_an_override() {
    let (_dir, mut core) = project();
    let (_, path) = lamp(&mut core);
    let a = core
        .instantiate_prefab(&path, None, Some(Vec3::new(5.0, 0.0, 0.0)))
        .unwrap();
    let light = instance(&core, a).entities["2"];
    // Unlocked (the default): a click goes root first, then the part.
    assert_eq!(super::viewport::pick_target(&core.world, light, &[]), a);
    assert_eq!(
        super::viewport::pick_target(&core.world, light, &[a]),
        light
    );
    core.selection.set(Some(light));

    core.set_prefab_children_locked(light, true).unwrap();
    assert!(
        instance(&core, a).children_locked,
        "a part names its instance"
    );
    assert_eq!(core.history.undo_label(), Some("Lock Prefab Children"));
    // A selected part gives way to the root; clicks never reach a part.
    assert_eq!(core.selection.ids(), &[a]);
    assert_eq!(super::viewport::pick_target(&core.world, light, &[a]), a);
    assert_eq!(
        super::viewport::pick_target(&core.world, light, &[light]),
        a
    );
    // Not an override: nothing to apply or revert.
    assert!(core.prefab_overrides(a).unwrap().is_empty());
    // Saved with the scene and read back.
    core.save_scene(None).unwrap();
    let scene = core.scene_path.clone();
    core.open_scene(&scene).unwrap();
    assert!(instance(&core, a).children_locked);
    // Prefab updates keep it.
    core.edit("Recolor", |w, _| {
        w.get_mut::<MeshRenderer>(a).unwrap().material.base_color = Vec4::new(0.0, 1.0, 0.0, 1.0);
        Ok(())
    })
    .unwrap();
    core.apply_prefab_overrides(a, None, None).unwrap();
    assert!(instance(&core, a).children_locked);
    // Unlock, and undo.
    core.set_prefab_children_locked(a, false).unwrap();
    assert!(!instance(&core, a).children_locked);
    assert_eq!(
        super::viewport::pick_target(&core.world, light, &[a]),
        light
    );
    core.undo().unwrap();
    assert!(instance(&core, a).children_locked);
    // Plain entities have no children to lock.
    let plain = core.create_entity("Plain", None, None).unwrap();
    assert!(core.set_prefab_children_locked(plain, true).is_err());
}

#[test]
fn deleted_prefab_parts_are_listed_under_their_parent_and_restored() {
    let (_dir, mut core) = project();
    let (_, path) = lamp(&mut core);
    let a = core.instantiate_prefab(&path, None, None).unwrap();
    let light = instance(&core, a).entities["2"];
    assert!(ember_runtime::core::prefab::removed_children(&core.world).is_empty());
    core.delete_entities(&[light]).unwrap();
    let removed = ember_runtime::core::prefab::removed_children(&core.world);
    let under = &removed[&a];
    assert_eq!(under.len(), 1);
    assert_eq!(under[0].root, a);
    assert_eq!(under[0].label, "Light");
    let key = under[0].key.clone();
    core.revert_prefab_overrides(a, Some(&key), None).unwrap();
    assert_eq!(core.world.name(light), "Light", "back under its old id");
    assert!(ember_runtime::core::prefab::removed_children(&core.world).is_empty());
}
