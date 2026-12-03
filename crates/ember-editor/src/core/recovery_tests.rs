//! Autosave and crash recovery: copies go to the recovery folder only, a
//! crashed session is offered once, and restoring never overwrites a file.

use super::recovery::{
    MAX_RECOVERY_SESSIONS, RECOVERY_DIR, RecoveredKind, RecoverySession, UnsavedScript,
};
use super::*;

fn project() -> (tempfile::TempDir, EditorCore) {
    let dir = tempfile::tempdir().unwrap();
    let core = EditorCore::open(dir.path(), true).unwrap();
    (dir, core)
}

fn scene_on_disk(dir: &tempfile::TempDir, core: &EditorCore) -> String {
    std::fs::read_to_string(dir.path().join(&core.scene_path)).unwrap()
}

#[test]
fn nothing_unsaved_writes_nothing() {
    let (dir, mut core) = project();
    assert_eq!(core.autosave(&[]).unwrap(), 0);
    assert!(!dir.path().join(RECOVERY_DIR).exists());
    assert!(core.recovery_sessions().is_empty());
}

#[test]
fn a_crashed_session_restores_the_unsaved_scene() {
    let (dir, mut core) = project();
    let saved = scene_on_disk(&dir, &core);
    core.create_entity("Unsaved Tower", None, None).unwrap();
    assert_eq!(core.autosave(&[]).unwrap(), 1);
    // Autosave never touches the scene file.
    assert_eq!(scene_on_disk(&dir, &core), saved);
    let id = core.recovery_session_id().unwrap().to_string();
    // The editor crashes: no clean exit, the copies stay.
    drop(core);

    let mut core = EditorCore::open(dir.path(), false).unwrap();
    let sessions = core.recovery_sessions();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, id);
    assert_eq!(sessions[0].entries[0].kind, RecoveredKind::Scene);
    let report = core.restore_recovery(&id).unwrap();
    assert_eq!(report.scene.as_deref(), Some(core.scene_path.as_str()));
    assert!(core.world.find_by_name("Unsaved Tower").is_some());
    assert!(core.dirty, "restored work is unsaved");
    assert_eq!(scene_on_disk(&dir, &core), saved);
    // Offered once: the crashed session is gone (its work is now in this
    // session's autosave).
    assert!(core.recovery_sessions().is_empty());
    assert!(core.recovery_session_id().is_some());
    // The file did not change since: saving needs no confirmation.
    core.save_scene(None).unwrap();
    assert!(scene_on_disk(&dir, &core).contains("Unsaved Tower"));
    assert!(core.recovery_session_id().is_none(), "nothing unsaved left");
    assert!(!dir.path().join(RECOVERY_DIR).exists());
}

#[test]
fn a_restored_scene_asks_before_overwriting_a_newer_file() {
    let (dir, mut core) = project();
    core.create_entity("Mine", None, None).unwrap();
    core.autosave(&[]).unwrap();
    let id = core.recovery_session_id().unwrap().to_string();
    let path = core.scene_path.clone();
    drop(core);
    // Someone changes the scene before the editor comes back.
    let theirs = format!(
        "{}\n// theirs\n",
        std::fs::read_to_string(dir.path().join(&path)).unwrap()
    );
    std::fs::write(dir.path().join(&path), &theirs).unwrap();

    let mut core = EditorCore::open(dir.path(), false).unwrap();
    core.restore_recovery(&id).unwrap();
    assert!(core.scene_changed_on_disk());
    assert!(matches!(
        core.save_scene(None),
        Err(EditorError::Conflict(_))
    ));
    assert_eq!(
        std::fs::read_to_string(dir.path().join(&path)).unwrap(),
        theirs
    );
}

#[test]
fn a_running_session_is_neither_listed_nor_restorable() {
    let (dir, mut a) = project();
    a.create_entity("A's work", None, None).unwrap();
    a.autosave(&[]).unwrap();
    let id = a.recovery_session_id().unwrap().to_string();
    let mut b = EditorCore::open(dir.path(), false).unwrap();
    assert!(b.recovery_sessions().is_empty());
    assert!(matches!(
        b.restore_recovery(&id),
        Err(EditorError::State(_))
    ));
    assert!(matches!(
        b.discard_recovery(&id),
        Err(EditorError::State(_))
    ));
    // A clean exit removes the copies.
    a.clear_recovery();
    assert!(!dir.path().join(RECOVERY_DIR).join(&id).exists());
}

#[test]
fn restoring_refuses_to_replace_unsaved_work() {
    let (dir, mut core) = project();
    core.create_entity("Old", None, None).unwrap();
    core.autosave(&[]).unwrap();
    let id = core.recovery_session_id().unwrap().to_string();
    drop(core);
    let mut core = EditorCore::open(dir.path(), false).unwrap();
    core.create_entity("New", None, None).unwrap();
    assert!(matches!(
        core.restore_recovery(&id),
        Err(EditorError::State(_))
    ));
    assert!(core.world.find_by_name("New").is_some());
    assert_eq!(core.recovery_sessions().len(), 1, "still offered");
    core.discard_recovery(&id).unwrap();
    assert!(core.recovery_sessions().is_empty());
}

#[test]
fn a_recovered_prefab_is_written_next_to_its_file() {
    let (dir, mut core) = project();
    let e = core.create_entity("Crate", None, None).unwrap();
    core.create_prefab(e, "prefabs/crate.prefab.ron").unwrap();
    core.save_scene(None).unwrap();
    let original = std::fs::read_to_string(dir.path().join("prefabs/crate.prefab.ron")).unwrap();
    let root = core.open_prefab("prefabs/crate.prefab.ron").unwrap();
    core.rename_entity(root, "Unsaved Crate").unwrap();
    assert_eq!(core.autosave(&[]).unwrap(), 1);
    let id = core.recovery_session_id().unwrap().to_string();
    drop(core);

    let mut core = EditorCore::open(dir.path(), false).unwrap();
    let report = core.restore_recovery(&id).unwrap();
    assert_eq!(report.scene, None);
    assert_eq!(
        report.copies,
        [(
            "prefabs/crate.prefab.ron".to_string(),
            "prefabs/crate (recovered).prefab.ron".to_string()
        )]
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("prefabs/crate.prefab.ron")).unwrap(),
        original
    );
    let copy =
        std::fs::read_to_string(dir.path().join("prefabs/crate (recovered).prefab.ron")).unwrap();
    assert!(copy.contains("Unsaved Crate"));
}

#[test]
fn script_buffers_come_back_to_the_caller() {
    let (dir, mut core) = project();
    core.write_script("scripts/a.spk", "fn on_start() {\n}\n", false)
        .unwrap();
    let saved = content_hash(b"fn on_start() {\n}\n");
    let buffers = [UnsavedScript {
        path: "scripts/a.spk".into(),
        text: "fn on_start() {\n    print(\"unsaved\")\n}\n".into(),
        base_hash: Some(saved),
    }];
    assert_eq!(core.autosave(&buffers).unwrap(), 1);
    // Saving the scene keeps the script copy.
    core.save_scene(None).unwrap();
    let id = core.recovery_session_id().unwrap().to_string();
    drop(core);

    let mut core = EditorCore::open(dir.path(), false).unwrap();
    assert_eq!(core.recovery_sessions()[0].entries.len(), 1);
    let report = core.restore_recovery(&id).unwrap();
    assert_eq!(report.scripts.len(), 1);
    assert_eq!(report.scripts[0].text, buffers[0].text);
    assert!(!report.scripts[0].changed_on_disk);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("scripts/a.spk")).unwrap(),
        "fn on_start() {\n}\n",
        "never written to the script itself"
    );
    // The buffer waits for a front end, and every autosave copies it
    // meanwhile; a bad buffer is skipped, the rest is still copied.
    assert!(core.has_restored_scripts());
    assert_eq!(
        core.autosave(&[UnsavedScript {
            path: "../escape.spk".into(),
            text: String::new(),
            base_hash: None,
        }])
        .unwrap(),
        1
    );
    let taken = core.take_restored_scripts();
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].text, buffers[0].text);
    assert_eq!(taken[0].base_hash, Some(saved));
    assert!(!core.has_restored_scripts());
}

#[test]
fn malformed_session_ids_are_refused() {
    let (_dir, mut core) = project();
    for bad in ["../../etc", "", "abc", "1/2"] {
        assert!(core.restore_recovery(bad).is_err(), "{bad}");
        assert!(core.discard_recovery(bad).is_err(), "{bad}");
    }
    assert!(core.restore_recovery("123-4-5").is_err(), "unknown");
}

#[test]
fn only_the_newest_crashed_sessions_are_kept() {
    let (dir, mut core) = project();
    let mut ids = Vec::new();
    for i in 0..MAX_RECOVERY_SESSIONS + 2 {
        let mut c = EditorCore::open(dir.path(), false).unwrap();
        c.create_entity(&format!("Work {i}"), None, None).unwrap();
        c.autosave(&[]).unwrap();
        ids.push(c.recovery_session_id().unwrap().to_string());
    }
    // All crashed; a new session starts autosaving.
    core.create_entity("Now", None, None).unwrap();
    core.autosave(&[]).unwrap();
    let left = core.recovery_sessions();
    assert_eq!(left.len(), MAX_RECOVERY_SESSIONS);
}

#[test]
fn identical_autosaves_do_not_rewrite_the_copies() {
    let (dir, mut core) = project();
    core.create_entity("A", None, None).unwrap();
    core.autosave(&[]).unwrap();
    let id = core.recovery_session_id().unwrap().to_string();
    let session = dir.path().join(RECOVERY_DIR).join(&id);
    let copy = || {
        let m: RecoverySession =
            serde_json::from_slice(&std::fs::read(session.join("manifest.json")).unwrap()).unwrap();
        session.join(&m.entries[0].file)
    };
    let first = copy();
    std::fs::write(&first, b"marker").unwrap();
    core.autosave(&[]).unwrap();
    assert_eq!(std::fs::read(&first).unwrap(), b"marker");
    core.create_entity("B", None, None).unwrap();
    core.autosave(&[]).unwrap();
    // A new copy under a new name, written before the manifest named it;
    // the old one goes once nothing names it.
    let second = copy();
    assert_ne!(first, second);
    assert!(std::fs::read_to_string(&second).unwrap().contains("\"B\""));
    assert!(!first.exists());
}
