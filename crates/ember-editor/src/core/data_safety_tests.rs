//! Regression tests for the editor's data-safety guarantees: undo/redo of
//! file operations never discards newer contents, saving never silently
//! overwrites an outside change, cut + paste is a move, and the dirty
//! indicator follows the history's save point.

use super::*;
use ember_runtime::core::Joint;

fn project() -> (tempfile::TempDir, EditorCore) {
    let dir = tempfile::tempdir().unwrap();
    let core = EditorCore::open(dir.path(), true).unwrap();
    (dir, core)
}

fn read(dir: &tempfile::TempDir, path: &str) -> Option<String> {
    std::fs::read_to_string(dir.path().join(path)).ok()
}

// ------------------------------------------------------------ renames

#[test]
fn undoing_a_rename_keeps_edits_made_after_it() {
    let (dir, mut core) = project();
    core.write_script("scripts/a.spk", "fn on_start() {\n}\n", false)
        .unwrap();
    core.rename_asset("scripts/a.spk", "scripts/b.spk").unwrap();
    // The user keeps working on the renamed file.
    let edited = "fn on_start() {\n    print(\"edited\")\n}\n";
    core.write_script("scripts/b.spk", edited, false).unwrap();

    assert_eq!(
        core.undo().unwrap().as_deref(),
        Some("Rename scripts/a.spk")
    );
    assert_eq!(read(&dir, "scripts/a.spk").as_deref(), Some(edited));
    assert!(read(&dir, "scripts/b.spk").is_none());

    // More edits at the old name survive the redo too.
    let again = "fn on_start() {\n    print(\"again\")\n}\n";
    core.write_script("scripts/a.spk", again, false).unwrap();
    assert_eq!(
        core.redo().unwrap().as_deref(),
        Some("Rename scripts/a.spk")
    );
    assert_eq!(read(&dir, "scripts/b.spk").as_deref(), Some(again));
    assert!(read(&dir, "scripts/a.spk").is_none());
}

#[test]
fn undoing_a_rename_refuses_to_replace_a_file_at_the_old_name() {
    let (dir, mut core) = project();
    core.write_script("scripts/a.spk", "fn on_start() {\n}\n", false)
        .unwrap();
    core.rename_asset("scripts/a.spk", "scripts/b.spk").unwrap();
    let other = "fn on_start() {\n    print(\"new a\")\n}\n";
    core.write_script("scripts/a.spk", other, false).unwrap();
    let err = core.undo().unwrap_err().to_string();
    assert!(err.contains("something else is there now"), "{err}");
    // Nothing moved, nothing lost, and the step can still be undone later.
    assert_eq!(read(&dir, "scripts/a.spk").as_deref(), Some(other));
    assert!(read(&dir, "scripts/b.spk").is_some());
    assert_eq!(core.history.undo_label(), Some("Rename scripts/a.spk"));
    std::fs::remove_file(dir.path().join("scripts/a.spk")).unwrap();
    core.undo().unwrap();
    assert!(read(&dir, "scripts/a.spk").is_some());
}

#[test]
fn renaming_a_folder_and_undoing_moves_everything_back_with_new_contents() {
    let (dir, mut core) = project();
    core.write_asset_text("assets/data/one.txt", "1").unwrap();
    core.write_asset_text("assets/data/sub/two.txt", "2")
        .unwrap();
    core.rename_asset("assets/data", "assets/info").unwrap();
    core.write_asset_text("assets/info/sub/two.txt", "two, edited")
        .unwrap();
    core.write_asset_text("assets/info/three.txt", "3").unwrap();
    core.undo().unwrap();
    assert_eq!(read(&dir, "assets/data/one.txt").as_deref(), Some("1"));
    assert_eq!(
        read(&dir, "assets/data/sub/two.txt").as_deref(),
        Some("two, edited")
    );
    assert_eq!(read(&dir, "assets/data/three.txt").as_deref(), Some("3"));
    assert!(!dir.path().join("assets/info").exists());
}

#[test]
fn renames_tell_open_documents_where_their_files_went() {
    let (_dir, mut core) = project();
    core.write_script("scripts/a.spk", "fn on_start() {\n}\n", false)
        .unwrap();
    core.take_file_moves();
    core.rename_asset("scripts/a.spk", "scripts/b.spk").unwrap();
    assert_eq!(
        core.take_file_moves(),
        [("scripts/a.spk".to_string(), "scripts/b.spk".to_string())]
    );
    core.undo().unwrap();
    assert_eq!(
        core.take_file_moves(),
        [("scripts/b.spk".to_string(), "scripts/a.spk".to_string())]
    );
    assert!(core.take_file_moves().is_empty());
}

#[test]
fn undoing_a_prefab_edit_keeps_a_prefab_file_changed_afterwards() {
    let (dir, mut core) = project();
    let e = core.create_entity("Crate", None, None).unwrap();
    core.create_prefab(e, "prefabs/crate.prefab.ron").unwrap();
    let root = core.open_prefab("prefabs/crate.prefab.ron").unwrap();
    core.rename_entity(root, "Big Crate").unwrap();
    core.save_prefab().unwrap();
    core.close_prefab(false).unwrap();
    // Someone edits the prefab file after the step.
    let path = "prefabs/crate.prefab.ron";
    let outside = read(&dir, path)
        .unwrap()
        .replace("Big Crate", "Outside Crate");
    std::fs::write(dir.path().join(path), &outside).unwrap();
    let seq = core.log.since(0).last().map_or(0, |l| l.seq);
    assert!(core.undo().unwrap().is_some());
    assert_eq!(read(&dir, path).as_deref(), Some(outside.as_str()));
    let warned = core
        .log
        .since(seq)
        .into_iter()
        .any(|l| l.message.contains("never replaces newer contents"));
    assert!(warned, "{:?}", core.log.since(seq));
}

// ------------------------------------------------------------ outside changes

#[test]
fn saving_over_a_scene_changed_on_disk_asks_first() {
    let (dir, mut core) = project();
    core.create_entity("Mine", None, None).unwrap();
    let path = core.scene_path.clone();
    let theirs = format!("{}\n// changed outside\n", read(&dir, &path).unwrap());
    std::fs::write(dir.path().join(&path), &theirs).unwrap();
    let err = core.save_scene(None).unwrap_err();
    assert!(matches!(err, EditorError::Conflict(_)), "{err}");
    assert!(err.to_string().contains("changed on disk"), "{err}");
    assert_eq!(read(&dir, &path).as_deref(), Some(theirs.as_str()));
    assert!(core.dirty);
    // The user chooses to overwrite: the editor's version is written.
    core.save_scene_with(None, true).unwrap();
    assert!(read(&dir, &path).unwrap().contains("Mine"));
    assert!(!core.dirty);
    // Saving again needs no confirmation: the editor wrote that file.
    core.create_entity("More", None, None).unwrap();
    core.save_scene(None).unwrap();
}

#[test]
fn touching_a_scene_without_changing_it_is_not_a_conflict() {
    let (dir, mut core) = project();
    core.create_entity("Mine", None, None).unwrap();
    let path = dir.path().join(&core.scene_path);
    let same = std::fs::read(&path).unwrap();
    // Rewrite identical bytes (new mtime).
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, same).unwrap();
    core.save_scene(None).unwrap();
}

#[test]
fn saving_a_prefab_changed_on_disk_asks_first() {
    let (dir, mut core) = project();
    let e = core.create_entity("Crate", None, None).unwrap();
    core.create_prefab(e, "prefabs/crate.prefab.ron").unwrap();
    let root = core.open_prefab("prefabs/crate.prefab.ron").unwrap();
    core.rename_entity(root, "Mine").unwrap();
    let path = "prefabs/crate.prefab.ron";
    let theirs = format!("{}\n// outside\n", read(&dir, path).unwrap());
    std::fs::write(dir.path().join(path), &theirs).unwrap();
    assert!(matches!(core.save_prefab(), Err(EditorError::Conflict(_))));
    assert!(matches!(core.save_all(), Err(EditorError::Conflict(_))));
    assert_eq!(read(&dir, path).as_deref(), Some(theirs.as_str()));
    core.save_prefab_with(true).unwrap();
    assert!(read(&dir, path).unwrap().contains("Mine"));
}

// ------------------------------------------------------------ cut and paste

#[test]
fn cut_and_paste_moves_entities_with_their_ids() {
    let (_dir, mut core) = project();
    let arm = core.create_entity("Arm", None, None).unwrap();
    let hand = core.create_entity("Hand", Some(arm), None).unwrap();
    let anchor = core.create_entity("Anchor", None, None).unwrap();
    let holder = core.create_entity("Holder", None, None).unwrap();
    core.world
        .insert(
            anchor,
            Joint {
                target: hand,
                ..Joint::default()
            },
        )
        .unwrap();

    let text = core.cut_entities(&[arm]).unwrap();
    assert!(!core.world.contains(arm) && !core.world.contains(hand));
    assert_eq!(core.history.undo_label(), Some("Delete Arm"));

    let pasted = core.paste_entities(&text, Some(holder)).unwrap();
    assert_eq!(pasted, [arm], "a move keeps the id");
    assert_eq!(core.world.parent(arm), Some(holder));
    assert_eq!(core.world.parent(hand), Some(arm));
    assert_eq!(core.world.name(hand), "Hand");
    assert_eq!(core.world.get::<Joint>(anchor).unwrap().target, hand);

    // The ids exist again: a second paste is a copy with new ids.
    let copies = core.paste_entities(&text, None).unwrap();
    assert_eq!(copies.len(), 1);
    assert_ne!(copies[0], arm);
    assert_eq!(core.world.children(copies[0]).len(), 1);

    // Undo and redo the move like any edit.
    core.undo().unwrap();
    core.undo().unwrap();
    assert!(!core.world.contains(arm));
    core.redo().unwrap();
    assert_eq!(core.world.parent(arm), Some(holder));
}

#[test]
fn cut_entities_pasted_into_another_scene_are_copies() {
    let (_dir, mut core) = project();
    let a = core.create_entity("A", None, None).unwrap();
    let text = core.cut_entities(&[a]).unwrap();
    core.save_scene(None).unwrap();
    core.new_scene("scenes/other.scene.ron", "Other").unwrap();
    let ids = core.paste_entities(&text, None).unwrap();
    assert_eq!(ids.len(), 1);
    assert_eq!(core.world.name(ids[0]), "A");
}

#[test]
fn a_tampered_cut_clipboard_falls_back_to_a_copy() {
    let (_dir, mut core) = project();
    let a = core.create_entity("A", None, None).unwrap();
    let b = core.create_entity("B", Some(a), None).unwrap();
    let text = core.cut_entities(&[a]).unwrap();
    let mut clip: ClipboardEntities = ron::from_str(&text).unwrap();
    // The child claims a parent outside the cut set.
    let cut = clip.cut.as_mut().unwrap();
    for r in &mut cut.records {
        if r.id == b {
            r.parent = Some(ember_runtime::core::Parent(EntityId(424_242)));
        }
    }
    let text = ron::to_string(&clip).unwrap();
    let ids = core.paste_entities(&text, None).unwrap();
    assert_eq!(ids.len(), 1);
    assert_ne!(ids[0], a);
    assert!(!core.world.contains(EntityId(424_242)));

    // A cycle in the cut records is refused too.
    let c = core.create_entity("C", None, None).unwrap();
    let d = core.create_entity("D", Some(c), None).unwrap();
    let text = core.cut_entities(&[c]).unwrap();
    let mut clip: ClipboardEntities = ron::from_str(&text).unwrap();
    for r in &mut clip.cut.as_mut().unwrap().records {
        if r.id == d {
            r.parent = Some(ember_runtime::core::Parent(d));
        }
    }
    let text = ron::to_string(&clip).unwrap();
    let ids = core.paste_entities(&text, None).unwrap();
    assert_ne!(ids[0], c);
}

#[test]
fn pasting_a_cut_into_its_own_subtree_is_impossible() {
    let (_dir, mut core) = project();
    let a = core.create_entity("A", None, None).unwrap();
    let text = core.cut_entities(&[a]).unwrap();
    // The parent does not exist any more: the paste is refused like any
    // paste under a missing parent, and nothing is created.
    let n = core.world.len();
    assert!(core.paste_entities(&text, Some(a)).is_err());
    assert_eq!(core.world.len(), n);
}

// ------------------------------------------------------------ save point

#[test]
fn undoing_back_to_the_saved_state_clears_the_dirty_flag() {
    let (_dir, mut core) = project();
    assert!(!core.dirty);
    let a = core.create_entity("A", None, None).unwrap();
    assert!(core.dirty);
    core.undo().unwrap();
    assert!(!core.dirty, "back at the state on disk");
    core.redo().unwrap();
    assert!(core.dirty);
    core.save_scene(None).unwrap();
    assert!(!core.dirty);
    core.rename_entity(a, "B").unwrap();
    assert!(core.dirty);
    core.undo().unwrap();
    assert!(!core.dirty);
    // Undoing past the save point is a change again.
    core.undo().unwrap();
    assert!(core.dirty);
    core.redo().unwrap();
    assert!(!core.dirty);
}

#[test]
fn file_steps_do_not_touch_the_dirty_flag() {
    let (_dir, mut core) = project();
    core.write_script("scripts/a.spk", "fn on_start() {\n}\n", false)
        .unwrap();
    core.rename_asset("scripts/a.spk", "scripts/b.spk").unwrap();
    assert!(!core.dirty, "a rename does not change the scene");
    core.undo().unwrap();
    assert!(!core.dirty);
}

#[test]
fn a_new_scene_is_unsaved_until_saved() {
    let (_dir, mut core) = project();
    core.new_scene("scenes/fresh.scene.ron", "Fresh").unwrap();
    assert!(core.dirty);
    let a = core.create_entity("A", None, None).unwrap();
    core.undo().unwrap();
    assert!(core.dirty, "never saved");
    let _ = a;
    core.save_scene(None).unwrap();
    assert!(!core.dirty);
}

// ------------------------------------------------------------ missing prefabs

/// A scene with two instances of `prefabs/pickup.prefab.ron`, saved.
fn scene_with_pickups(core: &mut EditorCore) -> (EntityId, EntityId) {
    let e = core.create_entity("Pickup", None, None).unwrap();
    core.create_prefab(e, "prefabs/pickup.prefab.ron").unwrap();
    let a = core.prefab_info(e).unwrap().root;
    let b = core
        .instantiate_prefab("prefabs/pickup.prefab.ron", None, None)
        .unwrap();
    core.save_scene(None).unwrap();
    (a, b)
}

#[test]
fn a_prefab_moved_outside_the_editor_is_flagged_and_can_be_relinked() {
    let (dir, mut core) = project();
    let (a, b) = scene_with_pickups(&mut core);
    assert!(core.prefab_problems().is_empty());
    std::fs::create_dir_all(dir.path().join("prefabs/items")).unwrap();
    std::fs::rename(
        dir.path().join("prefabs/pickup.prefab.ron"),
        dir.path().join("prefabs/items/pickup.prefab.ron"),
    )
    .unwrap();
    let seq = core.log.since(0).last().map_or(0, |l| l.seq);
    let changed = core.poll_asset_changes();
    assert_eq!(changed, ["prefabs/pickup.prefab.ron"]);
    let logged: Vec<String> = core.log.since(seq).into_iter().map(|l| l.message).collect();
    assert!(
        logged.iter().any(|m| m.contains("is missing"))
            && !logged.iter().any(|m| m.starts_with("reloaded")),
        "{logged:?}"
    );
    let problem = core.prefab_problem(a).unwrap().clone();
    assert!(problem.missing);
    assert_eq!(problem.path, "prefabs/pickup.prefab.ron");
    assert!(core.prefab_problem(b).is_some());
    // The instances keep what they showed.
    assert_eq!(core.world.name(a), "Pickup");

    let candidates = core.relink_candidates(&problem.path);
    assert_eq!(candidates[0], "prefabs/items/pickup.prefab.ron");
    let relinked = core
        .relink_prefab_all(&problem.path, &candidates[0])
        .unwrap();
    assert_eq!(relinked, [a, b]);
    assert!(core.prefab_problems().is_empty());
    assert_eq!(
        core.prefab_info(b).unwrap().path,
        "prefabs/items/pickup.prefab.ron"
    );
    // One undo step brings the broken links back (and their flags).
    core.undo().unwrap();
    assert_eq!(core.prefab_problems().len(), 2);
    core.redo().unwrap();
    assert!(core.prefab_problems().is_empty());
    assert!(
        core.relink_prefab_all("prefabs/nothing.prefab.ron", &candidates[0])
            .is_err()
    );
}

#[test]
fn unpacking_an_instance_of_a_missing_prefab_clears_its_flag() {
    let (dir, mut core) = project();
    let (a, b) = scene_with_pickups(&mut core);
    std::fs::remove_file(dir.path().join("prefabs/pickup.prefab.ron")).unwrap();
    core.poll_asset_changes();
    assert_eq!(core.prefab_problems().len(), 2);
    core.unpack_prefab(a, false).unwrap();
    assert!(core.prefab_problem(a).is_none());
    assert!(core.prefab_problem(b).is_some());
    assert!(core.world.contains(a), "unpacked, not deleted");
    // Reopening the scene notices the missing prefab right away.
    core.save_scene(None).unwrap();
    let path = core.scene_path.clone();
    core.open_scene(&path).unwrap();
    assert_eq!(core.prefab_problems().len(), 1);
}

// ------------------------------------------------------------ compare and reload

/// Writes a version of the open scene "from another program": the saved
/// scene plus an entity named `Theirs`.
fn change_scene_outside(dir: &tempfile::TempDir, core: &mut EditorCore) {
    let path = core.scene_path.clone();
    let mut other = EditorCore::open(dir.path(), false).unwrap();
    // Ids are per editor: skip the one this editor gave its new entity.
    let spacer = other.create_entity("Spacer", None, None).unwrap();
    other.create_entity("Theirs", None, None).unwrap();
    other.delete_entity(spacer).unwrap();
    other.save_scene_with(Some(&path), true).unwrap();
}

#[test]
fn the_comparison_names_what_differs() {
    let (dir, mut core) = project();
    core.save_scene(None).unwrap();
    core.create_entity("Mine", None, None).unwrap();
    change_scene_outside(&dir, &mut core);
    let diff = core.disk_diff().unwrap();
    assert!(diff.changed_on_disk && diff.unsaved);
    assert!(
        diff.only_on_disk.iter().any(|n| n.starts_with("Theirs")),
        "{diff:?}"
    );
    assert!(
        diff.only_in_editor.iter().any(|n| n.starts_with("Mine")),
        "{diff:?}"
    );
    assert!(!diff.is_empty());
}

#[test]
fn reloading_from_disk_is_undoable() {
    let (dir, mut core) = project();
    core.save_scene(None).unwrap();
    core.create_entity("Mine", None, None).unwrap();
    change_scene_outside(&dir, &mut core);
    assert!(core.scene_changed_on_disk());

    core.reload_from_disk().unwrap();
    assert!(core.world.find_by_name("Theirs").is_some());
    assert!(core.world.find_by_name("Mine").is_none());
    assert!(!core.dirty, "matches the file");
    assert!(!core.scene_changed_on_disk());
    assert!(core.disk_diff().unwrap().is_empty());

    // The editor's version is one undo away.
    assert_eq!(core.undo().unwrap().as_deref(), Some("Reload from disk"));
    assert!(core.world.find_by_name("Mine").is_some());
    assert!(core.world.find_by_name("Theirs").is_none());
    assert!(core.dirty);
    // Saving now replaces the file's version: the editor says so first.
    assert!(core.save_overwrites_reload());
    assert!(core.disk_diff().unwrap().overwrites_reloaded);
    core.redo().unwrap();
    assert!(!core.save_overwrites_reload(), "the reload is redone");
    core.undo().unwrap();
    core.create_entity("More", None, None).unwrap();
    assert!(core.save_overwrites_reload(), "still true after more edits");
    // Saving it is an ordinary save: the editor knows the file.
    core.save_scene(None).unwrap();
    assert!(!core.save_overwrites_reload());
    let text = std::fs::read_to_string(dir.path().join(&core.scene_path)).unwrap();
    assert!(text.contains("Mine") && !text.contains("Theirs"));
}

#[test]
fn reloading_a_prefab_open_for_editing() {
    let (dir, mut core) = project();
    let e = core.create_entity("Crate", None, None).unwrap();
    core.create_prefab(e, "prefabs/crate.prefab.ron").unwrap();
    let root = core.open_prefab("prefabs/crate.prefab.ron").unwrap();
    core.rename_entity(root, "Mine").unwrap();
    let path = dir.path().join("prefabs/crate.prefab.ron");
    let theirs = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\"Crate\"", "\"Theirs\"");
    std::fs::write(&path, &theirs).unwrap();
    let diff = core.disk_diff().unwrap();
    assert_eq!(diff.different.len(), 1, "{diff:?}");
    core.reload_from_disk().unwrap();
    assert_eq!(core.world.name(root), "Theirs");
    assert!(!core.dirty);
    core.undo().unwrap();
    assert_eq!(core.world.name(root), "Mine");
    // Back in the scene, the instance shows the file's version.
    core.close_prefab(false).unwrap();
    assert!(core.world.find_by_name("Theirs").is_some());
}

#[test]
fn reloading_needs_edit_mode() {
    let (_dir, mut core) = project();
    core.save_scene(None).unwrap();
    core.start_play().unwrap();
    assert!(matches!(
        core.reload_from_disk(),
        Err(EditorError::State(_))
    ));
    core.stop_play();
}
