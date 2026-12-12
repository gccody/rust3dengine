//! Regression tests for editor prefab workflows found broken while
//! battle-testing linked prefabs: overwriting prefabs, missing and
//! half-written prefab files, non-bool RPC flags, reparenting members,
//! undoing renames, the instance root's placement and relinking.

use std::path::Path;
use std::time::{Duration, SystemTime};

use serde_json::json;

use super::*;
use ember_runtime::core::glam::{Quat, Vec3, Vec4};
use ember_runtime::core::{ComponentKind, MeshRenderer, PointLight, PrefabInstance};

use crate::rpc::methods::{Effects, dispatch};

fn project() -> (tempfile::TempDir, EditorCore) {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    (dir, core)
}

fn read(dir: &Path, path: &str) -> Option<String> {
    std::fs::read_to_string(dir.join(path)).ok()
}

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

fn rpc(
    core: &mut EditorCore,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, String> {
    dispatch(core, None, method, &params, &mut Effects::default()).map_err(|e| format!("{e:?}"))
}

fn instance(core: &EditorCore, id: EntityId) -> PrefabInstance {
    (*core.world.get::<PrefabInstance>(id).unwrap()).clone()
}

fn recolor(core: &mut EditorCore, id: EntityId, c: Vec4) {
    core.edit("Recolor", |w, _| {
        w.get_mut::<MeshRenderer>(id).unwrap().material.base_color = c;
        Ok(())
    })
    .unwrap();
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

fn warned(core: &EditorCore, needle: &str) -> bool {
    core.log.entries().any(|e| e.message.contains(needle))
}

// ------------------------------------------------------------------ create

#[test]
fn creating_a_prefab_over_an_existing_file_needs_overwrite() {
    let (dir, mut core) = project();
    let (_cube, path) = lamp(&mut core);
    let original = read(dir.path(), &path).unwrap();
    let other = core.create_entity("Unrelated", None, None).unwrap();
    let err = core.create_prefab(other, &path).unwrap_err().to_string();
    assert!(err.contains("already exists"), "{err}");
    assert_eq!(read(dir.path(), &path).unwrap(), original);
    // Over RPC: refused, a non-bool flag is an error, `overwrite: true` works.
    assert!(
        rpc(
            &mut core,
            "prefab.create",
            json!({"id": other.0, "path": path})
        )
        .is_err()
    );
    assert!(
        rpc(
            &mut core,
            "prefab.create",
            json!({"id": other.0, "path": path, "overwrite": "yes"})
        )
        .is_err()
    );
    assert_eq!(read(dir.path(), &path).unwrap(), original);
    rpc(
        &mut core,
        "prefab.create",
        json!({"id": other.0, "path": path, "overwrite": true}),
    )
    .unwrap();
    assert!(read(dir.path(), &path).unwrap().contains("Unrelated"));
    // Undo restores the previous prefab file.
    core.undo().unwrap();
    assert_eq!(read(dir.path(), &path).unwrap(), original);
}

// ----------------------------------------------------- missing or broken files

#[test]
fn edits_while_the_prefab_file_is_missing_are_saved() {
    let (dir, mut core) = project();
    let (_cube, path) = lamp(&mut core);
    let b = core.instantiate_prefab(&path, None, Some(Vec3::X)).unwrap();
    core.save_scene(None).unwrap();
    std::fs::remove_file(dir.path().join(&path)).unwrap();
    core.poll_asset_changes();
    assert!(core.world.contains(b));
    recolor(&mut core, b, Vec4::new(1.0, 0.0, 1.0, 1.0));
    let light = core.world.children(b)[0];
    core.edit("Brighter", |w, _| {
        w.get_mut::<PointLight>(light).unwrap().intensity = 99.0;
        Ok(())
    })
    .unwrap();
    core.save_scene(None).unwrap();
    let saved = read(dir.path(), "scenes/main.scene.ron").unwrap();
    assert!(saved.contains("99"), "{saved}");
    assert!(warned(&core, "placeholder"));
    // Reopening keeps the placeholder's state (the prefab coming back is
    // covered in ember-core).
    core.open_scene("scenes/main.scene.ron").unwrap();
    assert_eq!(core.world.get::<PointLight>(light).unwrap().intensity, 99.0);
}

#[test]
fn a_half_written_prefab_does_not_turn_into_overrides() {
    let (dir, mut core) = project();
    let (cube, path) = lamp(&mut core);
    let original = read(dir.path(), &path).unwrap();
    write_externally(dir.path(), &path, &original[..original.len() / 2]);
    core.poll_asset_changes();
    assert_eq!(core.world.children(cube).len(), 1, "instance unharmed");
    write_externally(
        dir.path(),
        &path,
        &original.replace("\"Light\"", "\"Bulb\""),
    );
    core.poll_asset_changes();
    let light = core.world.children(cube)[0];
    assert_eq!(core.world.name(light), "Bulb");
    assert!(core.prefab_overrides(cube).unwrap().is_empty());
}

// ------------------------------------------------------------- RPC booleans

#[test]
fn non_bool_rpc_flags_are_rejected() {
    let (dir, mut core) = project();
    let (_cube, path) = lamp(&mut core);
    let root = core.open_prefab(&path).unwrap();
    core.rename_entity(root, "Renamed In Prefab").unwrap();
    assert!(rpc(&mut core, "prefab.close", json!({"save": "true"})).is_err());
    assert_eq!(core.prefab_mode(), Some(path.as_str()), "still open");
    rpc(&mut core, "prefab.close", json!({"save": true})).unwrap();
    assert!(
        read(dir.path(), &path)
            .unwrap()
            .contains("Renamed In Prefab")
    );
    assert!(rpc(&mut core, "editor.quit", json!({"save": 1})).is_err());
    let cube = core.world.find_by_name("Renamed In Prefab").unwrap();
    assert!(
        rpc(
            &mut core,
            "prefab.unpack",
            json!({"id": cube.0, "completely": "no"})
        )
        .is_err()
    );
}

// --------------------------------------------------------------- structure

#[test]
fn members_cannot_be_moved_out_of_their_place() {
    let (_dir, mut core) = project();
    let (cube, _path) = lamp(&mut core);
    let light = core.world.children(cube)[0];
    let shelf = core.create_entity("Shelf", None, None).unwrap();
    let err = core.set_parent(light, Some(shelf)).unwrap_err().to_string();
    assert!(err.contains("prefab") && err.contains("unpack"), "{err}");
    assert!(core.set_parent(light, None).is_err());
    assert!(core.set_parent_many(&[light], Some(shelf)).is_err());
    assert!(core.move_entities(&[light], Some(shelf), None).is_err());
    assert!(
        rpc(
            &mut core,
            "entity.set_parent",
            json!({"id": light.0, "parent": shelf.0})
        )
        .is_err()
    );
    assert_eq!(core.world.parent(light), Some(cube));
    // Reordering a member among its siblings is fine.
    core.move_entities(&[light], Some(cube), Some(0)).unwrap();
    // The instance root and entities added to it move freely.
    core.set_parent(cube, Some(shelf)).unwrap();
    let sticker = core.create_entity("Sticker", Some(light), None).unwrap();
    core.set_parent(sticker, Some(shelf)).unwrap();
    core.set_parent(sticker, Some(light)).unwrap();
    // Saved and reopened, everything is where it was put.
    core.save_scene(None).unwrap();
    core.open_scene("scenes/main.scene.ron").unwrap();
    assert_eq!(core.world.parent(cube), Some(shelf));
    assert_eq!(core.world.parent(light), Some(cube));
    assert_eq!(core.world.parent(sticker), Some(light));
}

#[test]
fn deleting_a_member_is_recorded_by_the_incremental_sync() {
    let (_dir, mut core) = project();
    let (cube, _path) = lamp(&mut core);
    let light = core.world.children(cube)[0];
    let plain = core.create_entity("Plain", None, None).unwrap();
    core.rename_entity(plain, "Still Plain").unwrap();
    assert!(instance(&core, cube).removed.is_empty());
    core.delete_entity(light).unwrap();
    assert_eq!(instance(&core, cube).removed.len(), 1);
    // One undo step restores the entity and the instance data together.
    core.undo().unwrap();
    assert!(core.world.contains(light));
    assert!(instance(&core, cube).removed.is_empty());
}

// ------------------------------------------------------------------ rename

#[test]
fn undoing_a_prefab_rename_moves_the_file_back_and_restores_references() {
    let (dir, mut core) = project();
    let (cube, lamp_path) = lamp(&mut core);
    // Another prefab on disk nests the lamp.
    let street = core.create_entity("Street", None, None).unwrap();
    core.set_parent(cube, Some(street)).unwrap();
    let street_path = core
        .create_prefab(street, "prefabs/street.prefab.ron")
        .unwrap();
    let street_text = read(dir.path(), &street_path).unwrap();
    assert!(street_text.contains("lamp.prefab.ron"));
    let lamp_text = read(dir.path(), &lamp_path).unwrap();
    let moved = "prefabs/moved.prefab.ron";
    core.rename_asset(&lamp_path, moved).unwrap();
    assert!(read(dir.path(), moved).is_some() && read(dir.path(), &lamp_path).is_none());
    assert!(read(dir.path(), &street_path).unwrap().contains(moved));
    core.undo().unwrap();
    assert_eq!(read(dir.path(), &lamp_path).unwrap(), lamp_text);
    assert!(read(dir.path(), moved).is_none());
    assert_eq!(read(dir.path(), &street_path).unwrap(), street_text);
    let path = instance(&core, street).path;
    assert!(core.assets.exists(&path), "{path}");
    // Redo moves it again.
    core.redo().unwrap();
    assert!(read(dir.path(), moved).is_some() && read(dir.path(), &lamp_path).is_none());
    assert!(read(dir.path(), &street_path).unwrap().contains(moved));
    // Nothing broke: the scene saves and reopens with every entity.
    let count = core.world.len();
    core.save_scene(None).unwrap();
    core.open_scene("scenes/main.scene.ron").unwrap();
    assert_eq!(core.world.len(), count);
}

#[test]
fn undoing_a_folder_rename_restores_every_file() {
    let (dir, mut core) = project();
    let (_cube, lamp_path) = lamp(&mut core);
    let lamp_text = read(dir.path(), &lamp_path).unwrap();
    core.rename_asset("prefabs", "props").unwrap();
    assert!(read(dir.path(), "props/lamp.prefab.ron").is_some());
    core.undo().unwrap();
    assert_eq!(read(dir.path(), &lamp_path).unwrap(), lamp_text);
    assert!(read(dir.path(), "props/lamp.prefab.ron").is_none());
}

// --------------------------------------------------------------- placement

#[test]
fn the_instance_root_placement_is_never_an_override() {
    let (dir, mut core) = project();
    let (_cube, path) = lamp(&mut core);
    let b = core
        .instantiate_prefab(&path, None, Some(Vec3::new(4.0, 0.0, 2.0)))
        .unwrap();
    assert!(core.prefab_overrides(b).unwrap().is_empty());
    // Moving and rotating the root: still no override.
    core.edit("Move", |w, _| {
        let mut t = w.get_mut::<Transform>(b).unwrap();
        t.translation = Vec3::new(-3.0, 1.0, 7.0);
        t.rotation = Quat::from_rotation_y(0.5);
        Ok(())
    })
    .unwrap();
    assert!(core.prefab_overrides(b).unwrap().is_empty());
    let placed = *core.world.get::<Transform>(b).unwrap();
    // A non-unit scale is an override, listed per field.
    core.edit("Scale", |w, _| {
        w.get_mut::<Transform>(b).unwrap().scale = Vec3::splat(2.0);
        Ok(())
    })
    .unwrap();
    let list = core.prefab_overrides(b).unwrap();
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0].component.as_deref(), Some("transform"));
    // Revert keeps the placement.
    core.revert_prefab_overrides(b, None, Some(ComponentKind::Transform))
        .unwrap();
    let t = *core.world.get::<Transform>(b).unwrap();
    assert_eq!(
        (t.translation, t.rotation, t.scale),
        (placed.translation, placed.rotation, Vec3::ONE)
    );
    // "Apply all" never writes the placement into the prefab.
    let before = Prefab::from_ron(&read(dir.path(), &path).unwrap()).unwrap();
    let root_t = |p: &Prefab| {
        p.entities
            .iter()
            .find(|r| r.id == p.root)
            .and_then(|r| r.transform)
            .unwrap_or_default()
    };
    core.edit("Scale", |w, _| {
        w.get_mut::<Transform>(b).unwrap().scale = Vec3::splat(3.0);
        Ok(())
    })
    .unwrap();
    assert_eq!(core.apply_prefab_overrides(b, None, None).unwrap(), 1);
    let after = Prefab::from_ron(&read(dir.path(), &path).unwrap()).unwrap();
    assert_eq!(root_t(&after).translation, root_t(&before).translation);
    assert_eq!(root_t(&after).rotation, root_t(&before).rotation);
    assert_eq!(root_t(&after).scale, Vec3::splat(3.0));
    assert_eq!(
        core.world.get::<Transform>(b).unwrap().translation,
        placed.translation
    );
    // The other instance (the original cube) kept its own placement.
    assert!(core.prefab_overrides(b).unwrap().is_empty());
}

#[test]
fn placing_a_prefab_whose_root_has_no_transform_records_no_override() {
    let (dir, mut core) = project();
    std::fs::create_dir_all(dir.path().join("prefabs")).unwrap();
    std::fs::write(
        dir.path().join("prefabs/marker.prefab.ron"),
        r#"(version: 2, root: 1, entities: [(id: 1, name: "Marker"), (id: 2, name: "Flag", parent: 1)])"#,
    )
    .unwrap();
    let m = core
        .instantiate_prefab("prefabs/marker.prefab.ron", None, Some(Vec3::Y))
        .unwrap();
    let list = core.prefab_overrides(m).unwrap();
    assert!(list.is_empty(), "{list:?}");
    let info = rpc(&mut core, "prefab.overrides", json!({"id": m.0})).unwrap();
    assert_eq!(info, json!([]));
}

#[test]
fn a_freshly_placed_instance_shows_no_overrides() {
    let (_dir, mut core) = project();
    let (_cube, path) = lamp(&mut core);
    // Placing on a surface (the Place bar and level.place_prefab): the
    // prefab's root name "Cube" is taken by the original, so the instance
    // is called "Cube (2)", and it stands turned where it was put.
    let placed = core
        .place_prefab(&path, Vec3::new(3.0, 0.0, 1.0), Vec3::Y)
        .unwrap();
    assert_eq!(core.world.name(placed), "Cube (2)");
    assert!(
        core.prefab_visible_overrides(placed).unwrap().is_empty(),
        "{:?}",
        core.prefab_visible_overrides(placed)
    );
    core.edit("Turn", |w, _| {
        w.get_mut::<Transform>(placed).unwrap().rotation = Quat::from_rotation_y(1.0);
        Ok(())
    })
    .unwrap();
    assert!(core.prefab_visible_overrides(placed).unwrap().is_empty());
    let info = rpc(&mut core, "prefab.info", json!({"id": placed.0})).unwrap();
    assert_eq!(info["overrides"], 0);
    // The full listing still has the generated name.
    let all = rpc(
        &mut core,
        "prefab.overrides",
        json!({"id": placed.0, "all": true}),
    )
    .unwrap();
    assert!(
        all.as_array()
            .unwrap()
            .iter()
            .any(|o| o["component"] == "name"),
        "{all}"
    );
    // A name the user types is the instance's own too (as in Unity): not
    // listed, and reverting everything keeps it.
    core.edit("Rename", |w, _| {
        w.insert(placed, Name("Hall lamp".into()))
            .map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    assert!(core.prefab_visible_overrides(placed).unwrap().is_empty());
    let shown = rpc(&mut core, "prefab.overrides", json!({"id": placed.0})).unwrap();
    assert_eq!(shown.as_array().unwrap().len(), 0);
    core.edit("Recolor", |w, _| {
        w.get_mut::<MeshRenderer>(placed)
            .unwrap()
            .material
            .base_color = Vec4::ONE;
        Ok(())
    })
    .unwrap();
    core.revert_prefab_overrides(placed, None, None).unwrap();
    assert_eq!(core.world.name(placed), "Hall lamp");
    assert!(core.prefab_visible_overrides(placed).unwrap().is_empty());
    // Reverting the name itself is still possible.
    core.revert_prefab_overrides(placed, None, Some(ComponentKind::Name))
        .unwrap();
    assert_eq!(core.world.name(placed), "Cube");
}

#[test]
fn numbered_copy_names_are_recognised() {
    assert!(is_numbered_copy("Crate (2)", "Crate"));
    assert!(is_numbered_copy("Crate (17)", "Crate"));
    assert!(!is_numbered_copy("Crate", "Crate"));
    assert!(!is_numbered_copy("Crate (1)", "Crate"));
    assert!(!is_numbered_copy("Crate (x)", "Crate"));
    assert!(!is_numbered_copy("Crate (2) big", "Crate"));
    assert!(!is_numbered_copy("Box (2)", "Crate"));
    assert!(!is_numbered_copy(" (2)", ""));
}

// ------------------------------------------------------------------ relink

#[test]
fn relinking_an_instance_to_a_moved_prefab() {
    let (dir, mut core) = project();
    let (cube, path) = lamp(&mut core);
    recolor(&mut core, cube, Vec4::new(0.0, 1.0, 0.0, 1.0));
    core.save_scene(None).unwrap();
    // Moved by another program: the scene's link dangles.
    std::fs::rename(
        dir.path().join(&path),
        dir.path().join("prefabs/lantern.prefab.ron"),
    )
    .unwrap();
    core.open_scene("scenes/main.scene.ron").unwrap();
    assert!(warned(&core, "lamp.prefab.ron"));
    let out = rpc(
        &mut core,
        "prefab.relink",
        json!({"id": cube.0, "path": "prefabs/lantern.prefab.ron"}),
    )
    .unwrap();
    assert_eq!(out["path"], json!("prefabs/lantern.prefab.ron"));
    assert_eq!(core.world.children(cube).len(), 1);
    assert_eq!(
        core.world
            .get::<MeshRenderer>(cube)
            .unwrap()
            .material
            .base_color,
        Vec4::new(0.0, 1.0, 0.0, 1.0)
    );
    core.undo().unwrap();
    assert_eq!(instance(&core, cube).path, path);
    assert!(
        rpc(
            &mut core,
            "prefab.relink",
            json!({"id": cube.0, "path": "prefabs/none.prefab.ron"})
        )
        .is_err()
    );
}

// ---------------------------------------------------------------- warnings

#[test]
fn stale_overrides_are_logged_when_a_scene_opens() {
    let (dir, mut core) = project();
    let (_cube, path) = lamp(&mut core);
    std::fs::write(
        dir.path().join("scenes/stale.scene.ron"),
        format!(
            r#"(version: 2, entities: [(id: 1, prefab_instance: (path: "{path}", overrides: {{"1": (set: {{"mesh_renderer": {{"no_such_field": 1}}}})}}))])"#
        ),
    )
    .unwrap();
    core.open_scene("scenes/stale.scene.ron").unwrap();
    assert!(warned(&core, "no_such_field"));
}

// ------------------------------------------------------------------- undo

#[test]
fn undo_and_redo_across_apply_revert_and_unpack_restore_every_state() {
    let (dir, mut core) = project();
    let (cube, path) = lamp(&mut core);
    let b = core.instantiate_prefab(&path, None, Some(Vec3::X)).unwrap();
    let state = |core: &mut EditorCore| {
        (
            core.scene_document().to_ron().unwrap(),
            read(dir.path(), &path),
            core.world.len(),
        )
    };
    let mut states = vec![state(&mut core)];
    recolor(&mut core, b, Vec4::new(1.0, 0.0, 0.0, 1.0));
    states.push(state(&mut core));
    core.apply_prefab_overrides(b, None, None).unwrap();
    states.push(state(&mut core));
    recolor(&mut core, cube, Vec4::new(0.0, 0.0, 1.0, 1.0));
    states.push(state(&mut core));
    core.revert_prefab_overrides(cube, None, None).unwrap();
    states.push(state(&mut core));
    recolor(&mut core, b, Vec4::new(0.0, 1.0, 0.0, 1.0));
    states.push(state(&mut core));
    core.unpack_prefab(b, false).unwrap();
    states.push(state(&mut core));
    recolor(&mut core, cube, Vec4::new(0.5, 0.5, 0.0, 1.0));
    states.push(state(&mut core));
    core.apply_prefab_overrides(cube, None, None).unwrap();
    states.push(state(&mut core));
    for i in (0..states.len() - 1).rev() {
        core.undo().unwrap();
        assert_eq!(state(&mut core), states[i], "undo to state {i}");
    }
    for (i, s) in states.iter().enumerate().skip(1) {
        core.redo().unwrap();
        assert_eq!(&state(&mut core), s, "redo to state {i}");
    }
}

// ------------------------------------------------------- script defaults

#[test]
fn a_script_field_set_back_to_the_prefab_value_is_no_override() {
    let (_dir, mut core) = project();
    core.write_asset(
        "scripts/door.spk",
        b"export var swing: bool = true\nexport var degrees: float = 90.0\n\nfn update(dt: float) {\n}\n",
    )
    .unwrap();
    let cube = core.world.find_by_name("Cube").unwrap();
    core.edit("Script", |w, _| {
        w.insert(cube, ember_runtime::core::Script::new("scripts/door.spk"))
            .map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    let path = core.create_prefab(cube, "prefabs/door.prefab.ron").unwrap();
    let id = core.instantiate_prefab(&path, None, None).unwrap();
    let set = |core: &mut EditorCore, name: &str, v: ember_runtime::core::FieldValue| {
        core.begin_edit(crate::history::DESCRIBED_EDIT);
        core.world
            .get_mut::<ember_runtime::core::Script>(id)
            .unwrap()
            .fields
            .insert(name.to_string(), v);
        core.end_edit();
    };
    let script_overrides = |core: &mut EditorCore| {
        core.prefab_visible_overrides(id)
            .unwrap()
            .into_iter()
            .filter(|o| o.component.as_deref() == Some("script"))
            .count()
    };
    assert_eq!(script_overrides(&mut core), 0);
    // Off, then on again: the default the prefab relies on.
    set(
        &mut core,
        "swing",
        ember_runtime::core::FieldValue::Bool(false),
    );
    assert_eq!(script_overrides(&mut core), 1, "a real change");
    set(
        &mut core,
        "swing",
        ember_runtime::core::FieldValue::Bool(true),
    );
    assert_eq!(script_overrides(&mut core), 0, "back to the prefab's value");
    assert!(
        !core
            .world
            .get::<ember_runtime::core::Script>(id)
            .unwrap()
            .fields
            .contains_key("swing"),
        "takes the prefab's form (left to the default)"
    );
    // A typed value equal to the default, never changed before.
    set(
        &mut core,
        "degrees",
        ember_runtime::core::FieldValue::Float(90.0),
    );
    assert_eq!(script_overrides(&mut core), 0);
    set(
        &mut core,
        "degrees",
        ember_runtime::core::FieldValue::Float(45.0),
    );
    assert_eq!(script_overrides(&mut core), 1);
    // The undo step names the field, not the instance's bookkeeping.
    let label = core.history.undo_label().unwrap().to_string();
    assert!(label.ends_with("› Script › Degrees"), "{label}");
    assert!(!label.contains("objects"), "{label}");
}

// ------------------------------------------------ reverting a deleted child

/// Priya's gate: an instance whose "Gate" child's script points at its
/// "Panel" sibling; a lever outside the instance points at the panel too.
#[test]
fn reverting_a_deleted_child_in_the_editor_reconnects_every_reference() {
    use ember_runtime::core::{FieldValue, Script};
    let (_dir, mut core) = project();
    let root = core.create_entity("PlateGate", None, None).unwrap();
    let gate = core.create_entity("Gate", Some(root), None).unwrap();
    let panel = core.create_entity("Panel", Some(root), None).unwrap();
    core.edit("Wire", |w, _| {
        let mut s = Script::new("scripts/gate.spk");
        s.fields.insert("panel".into(), FieldValue::Entity(panel));
        w.insert(gate, s).map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    let path = core
        .create_prefab(root, "prefabs/plate_gate.prefab.ron")
        .unwrap();
    let inst = core.instantiate_prefab(&path, None, None).unwrap();
    let members = instance(&core, inst).entities;
    let find = |core: &EditorCore, name: &str| {
        *members
            .values()
            .find(|id| core.world.name(**id) == name)
            .unwrap()
    };
    let (gate, panel) = (find(&core, "Gate"), find(&core, "Panel"));
    let lever = core.create_entity("Lever", None, None).unwrap();
    core.edit("Wire lever", |w, _| {
        let mut s = Script::new("scripts/lever.spk");
        s.fields.insert("door".into(), FieldValue::Entity(panel));
        w.insert(lever, s).map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    let field = |core: &EditorCore, id: EntityId, name: &str| {
        core.world.get::<Script>(id).unwrap().fields[name].clone()
    };

    core.delete_entities(&[panel]).unwrap();
    let list = core.prefab_visible_overrides(inst).unwrap();
    assert_eq!(list.len(), 1, "only the deletion: {list:?}");
    assert_eq!(list[0].label, "Panel");
    assert_eq!(crate::gui::prefab_ui::describe(&list[0]), "Panel deleted");

    core.revert_prefab_overrides(inst, Some(&list[0].key), None)
        .unwrap();
    assert!(core.world.contains(panel), "the panel is back under its id");
    assert_eq!(field(&core, gate, "panel"), FieldValue::Entity(panel));
    assert_eq!(field(&core, lever, "door"), FieldValue::Entity(panel));
    assert!(
        core.prefab_visible_overrides(inst).unwrap().is_empty(),
        "{:?}",
        core.prefab_visible_overrides(inst)
    );
    // Undo deletes it again, redo restores the same entity.
    core.undo().unwrap();
    assert!(!core.world.contains(panel));
    core.redo().unwrap();
    assert!(core.world.contains(panel));
    assert_eq!(field(&core, gate, "panel"), FieldValue::Entity(panel));
}
