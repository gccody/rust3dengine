//! Regression tests for the ways to lose work that the review of the
//! data-safety round found: a Save As onto another scene, an undo whose file
//! move fails, a prefab reload that brings a new root, a rename while a
//! prefab is open, changes that keep the file's time, script saves over
//! outside changes, restored script buffers, nested cuts and the recovery
//! folder's life cycle.

use super::recovery::{RECOVERY_DIR, UnsavedScript};
use super::*;
use ember_runtime::core::Script;

fn project() -> (tempfile::TempDir, EditorCore) {
    let dir = tempfile::tempdir().unwrap();
    let core = EditorCore::open(dir.path(), true).unwrap();
    (dir, core)
}

fn read(dir: &tempfile::TempDir, path: &str) -> Option<String> {
    std::fs::read_to_string(dir.path().join(path)).ok()
}

/// Writes `text` to a file and puts its old modification time back, as
/// some tools (and coarse file-system clocks) do.
fn write_keeping_mtime(path: &Path, text: &str) {
    let mtime = std::fs::metadata(path).unwrap().modified().unwrap();
    std::fs::write(path, text).unwrap();
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
}

// ------------------------------------------------------------ cut

#[test]
fn cutting_a_parent_with_its_child_keeps_the_child_under_it() {
    let (_d, mut core) = project();
    let p = core.create_entity("P", None, None).unwrap();
    let c = core.create_entity("C", Some(p), None).unwrap();
    let text = core.cut_entities(&[p, c]).unwrap();
    let pasted = core.paste_entities(&text, None).unwrap();
    assert_eq!(pasted, vec![p], "one subtree");
    assert_eq!(
        core.world.parent(c),
        Some(p),
        "child stays under its parent"
    );
    // Copying both makes one copy of the child, not two.
    let copy = core.copy_entities(&[p, c]).unwrap();
    let before = core.world.len();
    core.paste_entities(&copy, None).unwrap();
    assert_eq!(core.world.len(), before + 2);
}

#[test]
fn a_cut_pasted_after_reopening_never_replaces_a_new_entity() {
    let (_d, mut core) = project();
    let a = core.create_entity("A", None, None).unwrap();
    let text = core.cut_entities(&[a]).unwrap();
    core.save_scene(None).unwrap();
    let path = core.scene_path.clone();
    core.open_scene(&path).unwrap();
    let n = core.create_entity("New", None, None).unwrap();
    core.paste_entities(&text, None).unwrap();
    assert_eq!(core.world.name(n), "New");
    assert!(core.world.find_by_name("A").is_some());
}

// ------------------------------------------------------------ save as

#[test]
fn save_as_onto_an_existing_scene_asks_first() {
    let (dir, mut core) = project();
    let precious = "(version: 1, name: \"Precious\", entities: [])";
    core.write_asset_text("scenes/other.scene.ron", precious)
        .unwrap();
    let r = core.save_scene(Some("scenes/other.scene.ron"));
    assert!(matches!(r, Err(EditorError::Conflict(_))), "{r:?}");
    assert_eq!(
        read(&dir, "scenes/other.scene.ron").as_deref(),
        Some(precious)
    );
    assert_ne!(core.scene_path, "scenes/other.scene.ron");
    // Replacing it is a deliberate choice.
    core.save_scene_with(Some("scenes/other.scene.ron"), true)
        .unwrap();
    assert_eq!(core.scene_path, "scenes/other.scene.ron");
    assert!(
        !read(&dir, "scenes/other.scene.ron")
            .unwrap()
            .contains("Precious")
    );
    // A free name needs no confirmation.
    core.save_scene(Some("scenes/third.scene.ron")).unwrap();
}

// ------------------------------------------------------------ undo of a rename

#[cfg(unix)]
#[test]
fn an_undo_whose_move_fails_changes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, mut core) = project();
    core.write_script("x/a.spk", "fn on_start() {\n}\n", false)
        .unwrap();
    let e = core.create_entity("E", None, None).unwrap();
    core.world.insert(e, Script::new("x/a.spk")).unwrap();
    core.save_scene(None).unwrap();
    core.rename_asset("x/a.spk", "y/a.spk").unwrap();
    let ro = std::fs::Permissions::from_mode(0o555);
    std::fs::set_permissions(dir.path().join("x"), ro).unwrap();
    if std::fs::write(dir.path().join("x/probe"), b"").is_ok() {
        // Permissions are not enforced (running as root): nothing to test.
        std::fs::set_permissions(dir.path().join("x"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        return;
    }
    let (undo_len, redo_len) = (core.history.undo_len(), core.history.redo_len());
    let r = core.undo();
    std::fs::set_permissions(dir.path().join("x"), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(r, Err(EditorError::Io(_))), "{r:?}");
    // Nothing changed: the reference, the file and the history agree.
    assert_eq!(core.world.get::<Script>(e).unwrap().path, "y/a.spk");
    assert!(dir.path().join("y/a.spk").exists());
    assert!(!dir.path().join("x/a.spk").exists());
    assert_eq!(core.history.undo_len(), undo_len);
    assert_eq!(core.history.redo_len(), redo_len);
    // Once the move can happen, the undo works.
    assert_eq!(core.undo().unwrap().as_deref(), Some("Rename x/a.spk"));
    assert_eq!(core.world.get::<Script>(e).unwrap().path, "x/a.spk");
    assert!(dir.path().join("x/a.spk").exists());
}

// ------------------------------------------------------------ reload

#[test]
fn undoing_a_prefab_reload_with_a_new_root_brings_the_editors_version_back() {
    let (dir, mut core) = project();
    let e = core.create_entity("Crate", None, None).unwrap();
    core.create_prefab(e, "prefabs/crate.prefab.ron").unwrap();
    let root = core.open_prefab("prefabs/crate.prefab.ron").unwrap();
    core.rename_entity(root, "Mine").unwrap();
    std::fs::write(
        dir.path().join("prefabs/crate.prefab.ron"),
        "(version: 1, root: 77, entities: [(id: 77, name: Some(\"Theirs\"))])",
    )
    .unwrap();
    core.reload_from_disk().unwrap();
    assert!(core.world.find_by_name("Theirs").is_some());
    assert!(!core.dirty);
    assert_eq!(core.undo().unwrap().as_deref(), Some("Reload from disk"));
    assert_eq!(core.world.find_by_name("Mine"), Some(root));
    core.save_prefab_with(true).unwrap();
    let text = read(&dir, "prefabs/crate.prefab.ron").unwrap();
    assert!(text.contains("Mine"), "{text}");
    assert!(!text.contains("Theirs"), "{text}");
    // Redo takes the file's version (and root) again.
    core.redo().unwrap();
    assert!(core.world.find_by_name("Theirs").is_some());
}

#[test]
fn undoing_a_reload_restores_the_scene_name_and_comments() {
    let (dir, mut core) = project();
    core.create_entity("Mine", None, None).unwrap();
    let path = dir.path().join(&core.scene_path);
    let text = std::fs::read_to_string(&path).unwrap();
    let old_name = core.scene_name.clone();
    let theirs = format!(
        "// Their notes\n{}",
        text.replacen(&format!("\"{old_name}\""), "\"Their Name\"", 1)
    );
    std::fs::write(&path, theirs).unwrap();
    let diff = core.disk_diff().unwrap();
    assert!(diff.details_differ && diff.text_differs, "{diff:?}");
    core.reload_from_disk().unwrap();
    assert_eq!(core.scene_name, "Their Name");
    assert!(core.scene_file().name == "Their Name");
    core.undo().unwrap();
    assert_eq!(core.scene_name, old_name);
    assert!(core.world.find_by_name("Mine").is_some());
    assert!(core.dirty);
}

#[test]
fn a_comment_only_difference_is_not_the_same_text() {
    let (dir, mut core) = project();
    let path = dir.path().join(&core.scene_path);
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{text}\n// a note\n")).unwrap();
    let diff = core.disk_diff().unwrap();
    assert!(diff.is_empty());
    assert!(!diff.details_differ);
    assert!(diff.text_differs);
}

// ------------------------------------------------------------ renames in prefab mode

#[test]
fn renaming_an_asset_while_a_prefab_is_open_keeps_the_waiting_scene_consistent() {
    let (dir, mut core) = project();
    core.write_script("scripts/a.spk", "fn on_start() {\n}\n", false)
        .unwrap();
    let e = core.create_entity("E", None, None).unwrap();
    core.world.insert(e, Script::new("scripts/a.spk")).unwrap();
    let c = core.create_entity("Crate", None, None).unwrap();
    core.create_prefab(c, "prefabs/crate.prefab.ron").unwrap();
    core.save_scene(None).unwrap();
    core.create_entity("Unsaved", None, None).unwrap();
    core.open_prefab("prefabs/crate.prefab.ron").unwrap();
    core.rename_asset("scripts/a.spk", "scripts/b.spk").unwrap();
    core.close_prefab(false).unwrap();
    assert_eq!(core.world.get::<Script>(e).unwrap().path, "scripts/b.spk");
    assert!(
        read(&dir, &core.scene_path)
            .unwrap()
            .contains("scripts/b.spk")
    );
    assert!(
        !core.scene_changed_on_disk(),
        "the rewrite is not an outside change"
    );
    assert!(core.dirty, "the unsaved entity is still unsaved");
    core.save_scene(None).unwrap();
    assert!(core.world.find_by_name("Unsaved").is_some());
}

#[test]
fn undoing_a_rename_while_a_prefab_is_open_moves_the_waiting_scene_back_too() {
    let (dir, mut core) = project();
    core.write_script("scripts/a.spk", "fn on_start() {\n}\n", false)
        .unwrap();
    let e = core.create_entity("E", None, None).unwrap();
    core.world.insert(e, Script::new("scripts/a.spk")).unwrap();
    let c = core.create_entity("Crate", None, None).unwrap();
    core.create_prefab(c, "prefabs/crate.prefab.ron").unwrap();
    core.save_scene(None).unwrap();
    core.open_prefab("prefabs/crate.prefab.ron").unwrap();
    core.rename_asset("scripts/a.spk", "scripts/b.spk").unwrap();
    core.undo().unwrap();
    core.close_prefab(false).unwrap();
    assert_eq!(core.world.get::<Script>(e).unwrap().path, "scripts/a.spk");
    assert!(
        read(&dir, &core.scene_path)
            .unwrap()
            .contains("scripts/a.spk")
    );
    assert!(!core.scene_changed_on_disk());
    assert!(!core.dirty, "a clean scene stays clean");
}

// ------------------------------------------------------------ disk checks

#[test]
fn a_change_that_keeps_the_modification_time_is_not_overwritten() {
    let (dir, mut core) = project();
    core.create_entity("Mine", None, None).unwrap();
    core.save_scene(None).unwrap();
    core.create_entity("More", None, None).unwrap();
    let full = dir.path().join(&core.scene_path);
    let theirs = format!("{}\n// theirs\n", std::fs::read_to_string(&full).unwrap());
    write_keeping_mtime(&full, &theirs);
    let r = core.save_scene(None);
    assert!(matches!(r, Err(EditorError::Conflict(_))), "{r:?}");
    assert_eq!(std::fs::read_to_string(&full).unwrap(), theirs);
}

#[test]
fn polling_hashes_an_unchanged_file_once() {
    let (dir, mut core) = project();
    core.create_entity("Mine", None, None).unwrap();
    core.save_scene(None).unwrap();
    let full = dir.path().join(&core.scene_path);
    let text = std::fs::read_to_string(&full).unwrap();
    // Same contents, new time (a touch): not a change.
    std::fs::write(&full, &text).unwrap();
    assert!(!core.scene_changed_on_disk());
    // Polls trust the hash taken for this time and size: an outside edit
    // that keeps both (same length, old time) is not read again by polls...
    let same_len = text.replacen("Mine", "Mind", 1);
    assert_eq!(same_len.len(), text.len());
    write_keeping_mtime(&full, &same_len);
    assert!(!core.scene_changed_on_disk());
    // ...but saving always reads the file.
    core.create_entity("More", None, None).unwrap();
    assert!(matches!(
        core.save_scene(None),
        Err(EditorError::Conflict(_))
    ));
    assert_eq!(std::fs::read_to_string(&full).unwrap(), same_len);
}

// ------------------------------------------------------------ scripts

#[test]
fn saving_a_script_buffer_never_replaces_an_outside_change() {
    let (dir, mut core) = project();
    let original = "fn on_start() {\n}\n";
    core.write_script("scripts/a.spk", original, false).unwrap();
    let theirs = "fn on_start() {\n    print(\"theirs\")\n}\n";
    std::fs::write(dir.path().join("scripts/a.spk"), theirs).unwrap();
    let mine = "fn on_start() {\n    print(\"mine\")\n}\n";
    let r = core.save_script_buffer("scripts/a.spk", mine, true, original);
    assert!(matches!(r, Err(EditorError::Conflict(_))), "{r:?}");
    assert_eq!(read(&dir, "scripts/a.spk").as_deref(), Some(theirs));
    // Based on their version (the user kept theirs in mind), it saves.
    core.save_script_buffer("scripts/a.spk", mine, true, theirs)
        .unwrap();
    assert_eq!(read(&dir, "scripts/a.spk").as_deref(), Some(mine));
    // A deleted file is recreated.
    std::fs::remove_file(dir.path().join("scripts/a.spk")).unwrap();
    core.save_script_buffer("scripts/a.spk", mine, true, mine)
        .unwrap();
    assert_eq!(read(&dir, "scripts/a.spk").as_deref(), Some(mine));
}

// ------------------------------------------------------------ recovery

#[test]
fn restored_scripts_stay_in_the_autosave_until_taken_or_saved() {
    let (dir, mut core) = project();
    core.write_script("scripts/a.spk", "fn on_start() {\n}\n", false)
        .unwrap();
    let unsaved = "fn on_start() {\n    print(\"unsaved\")\n}\n";
    core.autosave(&[UnsavedScript {
        path: "scripts/a.spk".into(),
        text: unsaved.into(),
        base_hash: Some(content_hash(b"fn on_start() {\n}\n")),
    }])
    .unwrap();
    let id = core.recovery_session_id().unwrap().to_string();
    drop(core);

    // Restored over RPC: nobody opens the buffer yet.
    let mut core = EditorCore::open(dir.path(), false).unwrap();
    core.restore_recovery(&id).unwrap();
    assert!(core.has_restored_scripts());
    // The next autosave (a GUI's, with no tabs) still copies it.
    assert_eq!(core.autosave(&[]).unwrap(), 1);
    let own = core.recovery_session_id().unwrap().to_string();
    drop(core);
    let mut core = EditorCore::open(dir.path(), false).unwrap();
    let sessions = core.recovery_sessions();
    assert_eq!(sessions[0].id, own);
    assert_eq!(sessions[0].entries[0].path, "scripts/a.spk");
    core.restore_recovery(&own).unwrap();
    // Saving the script ends its wait.
    core.write_script("scripts/a.spk", unsaved, false).unwrap();
    assert!(!core.has_restored_scripts());
    assert_eq!(core.autosave(&[]).unwrap(), 0);
}

#[test]
fn a_session_being_prepared_is_never_listed_or_removed() {
    let (dir, mut a) = project();
    let b = EditorCore::open(dir.path(), true).unwrap();
    // A folder in the middle of being prepared by another editor.
    let starting = dir.path().join(RECOVERY_DIR).join("starting-1-2-3");
    std::fs::create_dir_all(&starting).unwrap();
    a.create_entity("x", None, None).unwrap();
    a.autosave(&[]).unwrap();
    let id = a.recovery_session_id().unwrap().to_string();
    assert!(
        b.recovery_sessions().is_empty(),
        "running sessions are not offered"
    );
    assert!(
        dir.path()
            .join(RECOVERY_DIR)
            .join(&id)
            .join("lock")
            .is_file()
    );
    assert!(starting.is_dir(), "a fresh starting folder is left alone");
    // A clean exit removes the session even though it held the lock.
    a.clear_recovery();
    assert!(!dir.path().join(RECOVERY_DIR).join(&id).exists());
}

#[test]
fn an_unchanged_document_is_not_serialized_again() {
    let (_dir, mut core) = project();
    core.create_entity("A", None, None).unwrap();
    let key = core.document_key();
    assert_eq!(core.document_key(), key, "stable while nothing changes");
    core.autosave(&[]).unwrap();
    assert_eq!(core.document_key(), key, "autosave changes nothing");
    let a = core.world.find_by_name("A").unwrap();
    core.rename_entity(a, "B").unwrap();
    assert_ne!(core.document_key(), key);
    let key = core.document_key();
    core.undo().unwrap();
    assert_ne!(core.document_key(), key);
}

// ------------------------------------------------------------ missing prefabs

#[test]
fn edits_made_while_a_prefab_was_missing_survive_the_relink() {
    let (dir, mut core) = project();
    let e = core.create_entity("Pickup", None, None).unwrap();
    core.create_entity("Gem", Some(e), None).unwrap();
    core.create_prefab(e, "prefabs/pickup.prefab.ron").unwrap();
    core.save_scene(None).unwrap();
    std::fs::create_dir_all(dir.path().join("prefabs/items")).unwrap();
    std::fs::rename(
        dir.path().join("prefabs/pickup.prefab.ron"),
        dir.path().join("prefabs/items/pickup.prefab.ron"),
    )
    .unwrap();
    core.poll_asset_changes();
    assert_eq!(core.prefab_problems().len(), 1);
    let gem = core.world.find_by_name("Gem").unwrap();
    core.rename_entity(gem, "Gem EDITED").unwrap();
    let root = core.world.find_by_name("Pickup").unwrap();
    core.edit("move", |w, _| {
        let mut t = *w.get::<Transform>(root).unwrap();
        t.translation.x = 42.0;
        w.insert(root, t).map_err(|e| invalid(e.to_string()))?;
        Ok(())
    })
    .unwrap();
    core.relink_prefab_all(
        "prefabs/pickup.prefab.ron",
        "prefabs/items/pickup.prefab.ron",
    )
    .unwrap();
    assert!(core.world.find_by_name("Gem EDITED").is_some());
    let x = core.world.get::<Transform>(root).map(|t| t.translation.x);
    assert_eq!(x, Some(42.0));
    assert!(core.prefab_problems().is_empty());
}

// ------------------------------------------------- merged material saves

/// A fresh project with a texture referenced by a material asset.
fn material_project() -> (tempfile::TempDir, EditorCore) {
    let (d, mut core) = project();
    std::fs::write(d.path().join("t.png"), b"png").unwrap();
    core.create_material(
        "m.material.ron",
        Some(serde_json::json!({"base_color_texture": "t.png", "roughness": 0.5})),
        false,
    )
    .unwrap();
    (d, core)
}

fn texture_of(core: &EditorCore) -> Option<String> {
    core.read_material("m.material.ron")
        .unwrap()
        .base_color_texture
}

#[test]
fn undoing_a_texture_rename_keeps_a_later_outside_edit_of_the_material() {
    let (d, mut core) = material_project();
    core.rename_asset("t.png", "u.png").unwrap();
    assert_eq!(texture_of(&core).as_deref(), Some("u.png"));
    // Another tool edits the rewritten material after the rename.
    let path = d.path().join("m.material.ron");
    let edited = std::fs::read_to_string(&path)
        .unwrap()
        .replace("roughness: 0.5", "roughness: 0.75");
    assert!(edited.contains("0.75"));
    std::fs::write(&path, &edited).unwrap();
    core.undo().unwrap();
    assert!(d.path().join("t.png").is_file());
    let m = core.read_material("m.material.ron").unwrap();
    assert_eq!(m.base_color_texture.as_deref(), Some("t.png"));
    assert_eq!(m.roughness, 0.75, "the newer edit survives the undo");
    core.redo().unwrap();
    let m = core.read_material("m.material.ron").unwrap();
    assert_eq!(m.base_color_texture.as_deref(), Some("u.png"));
    assert_eq!(m.roughness, 0.75);
}

#[test]
fn material_edits_and_texture_renames_undo_and_redo_in_order() {
    let (d, mut core) = material_project();
    core.rename_asset("t.png", "u.png").unwrap();
    core.write_material("m.material.ron", serde_json::json!({"roughness": 0.25}))
        .unwrap();
    core.undo().unwrap();
    let m = core.read_material("m.material.ron").unwrap();
    assert_eq!(
        (m.base_color_texture.as_deref(), m.roughness),
        (Some("u.png"), 0.5)
    );
    core.undo().unwrap();
    assert!(d.path().join("t.png").is_file());
    assert_eq!(texture_of(&core).as_deref(), Some("t.png"));
    core.redo().unwrap();
    core.redo().unwrap();
    let m = core.read_material("m.material.ron").unwrap();
    assert_eq!(
        (m.base_color_texture.as_deref(), m.roughness),
        (Some("u.png"), 0.25)
    );
    assert!(d.path().join("u.png").is_file());
}

#[test]
fn a_material_edit_is_saved_already_and_leaves_the_scene_clean() {
    let (_d, mut core) = material_project();
    assert!(!core.dirty);
    core.write_material("m.material.ron", serde_json::json!({"roughness": 0.25}))
        .unwrap();
    assert!(
        !core.dirty,
        "the material file is written; the scene is unchanged"
    );
    core.undo().unwrap();
    assert!(!core.dirty);
    assert_eq!(core.read_material("m.material.ron").unwrap().roughness, 0.5);
}

#[test]
fn undoing_a_model_rename_moves_its_edited_import_settings_back() {
    let (d, mut core) = project();
    std::fs::write(d.path().join("a.glb"), b"glb").unwrap();
    std::fs::write(d.path().join("a.glb.import.ron"), "(scale: 2.0)").unwrap();
    core.rename_asset("a.glb", "b.glb").unwrap();
    // The settings are edited at their new place after the rename.
    std::fs::write(d.path().join("b.glb.import.ron"), "(scale: 3.0)").unwrap();
    core.undo().unwrap();
    assert!(d.path().join("a.glb").is_file());
    assert_eq!(
        read(&d, "a.glb.import.ron").as_deref(),
        Some("(scale: 3.0)")
    );
    assert!(read(&d, "b.glb.import.ron").is_none());
}
