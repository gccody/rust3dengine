//! Undoable asset deletion through a project-local trash.
//!
//! Deleting a file in the asset browser used to be permanent ("This cannot
//! be undone"), the one destructive operation outside the undo history. A
//! delete is now a *move* into `.ember/trash/<n>/<original path>` recorded
//! like a rename ([`crate::history::Change::file_trash`]): undo moves the
//! file or folder back, redo moves it into the trash again. Unlike a rename,
//! references to the file are left alone in both directions: a scene that
//! used a deleted texture still names it, so restoring the file repairs the
//! scene by itself.
//!
//! The trash lives inside the project (a move is a cheap rename on the same
//! disk, works the same on every OS and never needs a desktop trash
//! service), in the hidden `.ember` folder that the asset browser, the
//! search and exports skip. Undo history does not survive a restart, so
//! entries older than [`TRASH_KEEP_DAYS`] are purged when a project opens;
//! until then a deleted file can still be fetched from the folder by hand.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ember_runtime::core::assets::normalize_path;

use super::import::is_model_path;
use super::{EditorCore, EditorError, EditorResult, invalid};
use crate::history::{Change, Snapshot};

/// The trash folder (project-relative).
pub const TRASH_DIR: &str = ".ember/trash";

/// Days a deleted file stays in the trash after its project was last
/// opened (undo can restore it while the editor runs).
pub const TRASH_KEEP_DAYS: u64 = 7;

/// Is `path` (normalized) inside the trash?
pub fn is_trash_path(path: &str) -> bool {
    path.strip_prefix(TRASH_DIR)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

impl EditorCore {
    /// Deletes an asset file (or a folder and everything in it) by moving
    /// it into the project's trash. Outside play mode this is one undo
    /// step: undo puts it back where it was. A model's import settings go
    /// with it.
    pub fn delete_asset(&mut self, path: &str) -> EditorResult<()> {
        let (normalized, full) = self.checked_asset_path(path)?;
        let meta = std::fs::symlink_metadata(&full)
            .map_err(|_| invalid(format!("`{normalized}` does not exist")))?;
        let slot = self.new_trash_slot()?;
        let to = format!("{slot}/{normalized}");
        let to_full = self.project_dir.join(&to);
        if let Some(dir) = to_full.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| EditorError::Io(format!("{}: {e}", dir.display())))?;
        }
        std::fs::rename(&full, &to_full)
            .map_err(|e| EditorError::Io(format!("{}: {e}", full.display())))?;
        if meta.is_file() && is_model_path(&normalized) {
            self.move_import_settings(&normalized, &to);
        }
        self.prefabs.invalidate(&normalized);
        if self.play.is_none() {
            self.end_edit();
            let snap = Snapshot::capture(&self.world, &self.settings);
            self.history.push(Change::file_trash(
                format!("Delete {normalized}"),
                &snap,
                &normalized,
                &to,
            ));
            self.sync_dirty();
        }
        self.log.info(
            "editor",
            format!("deleted {normalized} (moved to {slot}; undo restores it)"),
        );
        Ok(())
    }

    /// A fresh numbered folder name in the trash (not created yet).
    fn new_trash_slot(&self) -> EditorResult<String> {
        let root = self.project_dir.join(TRASH_DIR);
        let next = std::fs::read_dir(&root)
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|e| e.file_name().to_str()?.parse::<u64>().ok())
                    .max()
                    .map_or(1, |n| n.saturating_add(1))
            })
            .unwrap_or(1);
        let slot = format!("{TRASH_DIR}/{next:06}");
        if self.project_dir.join(&slot).exists() {
            return Err(EditorError::State(format!(
                "the trash folder {slot} already exists"
            )));
        }
        Ok(slot)
    }

    /// The full path of one side of an undo/redo file move: an asset path,
    /// or a path inside the trash (hidden, so asset paths refuse it).
    pub(crate) fn step_full_path(&self, path: &str) -> EditorResult<(String, PathBuf)> {
        let normalized = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        if is_trash_path(&normalized) {
            let full = self
                .assets
                .full_path(&normalized)
                .map_err(|e| invalid(e.to_string()))?;
            return Ok((normalized, full));
        }
        self.checked_asset_path(&normalized)
    }

    /// After the file move of an undo/redo of a delete: caches forget the
    /// file; references are left as they are (see the module docs).
    pub(crate) fn after_trash_move(&mut self, from: &str, to: &str) {
        self.prefabs.invalidate(from);
        self.prefabs.invalidate(to);
        let restored = if is_trash_path(from) { to } else { from };
        self.log.info(
            "editor",
            if is_trash_path(from) {
                format!("restored {restored}")
            } else {
                format!("deleted {restored} again")
            },
        );
    }

    /// Removes trash entries not touched for [`TRASH_KEEP_DAYS`] days
    /// (called when the project opens). Returns how many were removed.
    pub(crate) fn purge_trash(&mut self) -> usize {
        let keep = Duration::from_secs(TRASH_KEEP_DAYS * 24 * 60 * 60);
        let removed = purge_older_than(&self.project_dir.join(TRASH_DIR), keep, SystemTime::now());
        if removed > 0 {
            self.log.info(
                "editor",
                format!("emptied {removed} old item(s) from {TRASH_DIR}"),
            );
        }
        removed
    }
}

/// Removes the numbered trash folders under `root` last modified more than
/// `keep` before `now`. Errors are skipped (the next opening tries again).
fn purge_older_than(root: &Path, keep: Duration, now: SystemTime) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    let mut removed = 0;
    for e in entries.flatten() {
        let numbered = e
            .file_name()
            .to_str()
            .is_some_and(|n| n.parse::<u64>().is_ok());
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age > keep);
        if numbered && old && std::fs::remove_dir_all(e.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::super::import::settings_path;
    use super::*;
    use ember_runtime::core::assets::AssetSource;

    fn core() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core)
    }

    #[test]
    fn delete_is_undoable_and_redoable() {
        let (dir, mut core) = core();
        core.write_script("scripts/a.spk", "fn on_start() {\n}\n", false)
            .unwrap();
        let file = dir.path().join("scripts/a.spk");
        core.delete_asset("scripts/a.spk").unwrap();
        assert!(!file.exists());
        assert!(!core.assets.exists("scripts/a.spk"));
        assert!(
            !core.assets.list().iter().any(|p| p.contains("trash")),
            "the trash is hidden from the project"
        );
        assert_eq!(
            core.undo().unwrap().as_deref(),
            Some("Delete scripts/a.spk")
        );
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "fn on_start() {\n}\n"
        );
        core.redo().unwrap();
        assert!(!file.exists());
        core.undo().unwrap();
        assert!(file.exists());
        assert!(!core.dirty, "deleting a file does not change the scene");
    }

    #[test]
    fn folders_and_model_settings_go_and_come_back_together() {
        let (dir, mut core) = core();
        core.write_asset_text("models/m.glb", "glb").unwrap();
        core.write_asset_text(&settings_path("models/m.glb"), "(scale: 2.0)")
            .unwrap();
        core.write_asset_text("art/sub/t.txt", "t").unwrap();
        core.delete_asset("models/m.glb").unwrap();
        assert!(!dir.path().join(settings_path("models/m.glb")).exists());
        core.delete_asset("art").unwrap();
        assert!(!dir.path().join("art").exists());
        core.undo().unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("art/sub/t.txt")).unwrap(),
            "t"
        );
        core.undo().unwrap();
        assert!(dir.path().join("models/m.glb").is_file());
        assert!(dir.path().join(settings_path("models/m.glb")).is_file());
    }

    #[test]
    fn undo_never_overwrites_a_new_file_at_the_old_path() {
        let (dir, mut core) = core();
        core.write_asset_text("notes.txt", "old").unwrap();
        core.delete_asset("notes.txt").unwrap();
        core.write_asset_text("notes.txt", "new").unwrap();
        let err = core.undo().unwrap_err().to_string();
        assert!(err.contains("something else is there"), "{err}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("notes.txt")).unwrap(),
            "new"
        );
    }

    #[test]
    fn references_are_left_alone_and_work_again_after_undo() {
        let (_dir, mut core) = core();
        core.write_script("scripts/s.spk", "fn on_start() {\n}\n", false)
            .unwrap();
        let id = core.create_entity("E", None, None).unwrap();
        core.edit("script", |w, _| {
            w.insert(id, ember_runtime::core::Script::new("scripts/s.spk"))
                .map_err(|e| EditorError::Invalid(e.to_string()))
        })
        .unwrap();
        core.delete_asset("scripts/s.spk").unwrap();
        let path = |core: &EditorCore| {
            core.active_world()
                .get::<ember_runtime::core::Script>(id)
                .map(|s| s.path.clone())
        };
        assert_eq!(path(&core).as_deref(), Some("scripts/s.spk"));
        core.undo().unwrap();
        assert_eq!(path(&core).as_deref(), Some("scripts/s.spk"));
        assert!(core.assets.exists("scripts/s.spk"));
    }

    #[test]
    fn hidden_paths_cannot_be_deleted_and_old_trash_is_purged() {
        let (dir, mut core) = core();
        assert!(core.delete_asset(".ember/trash").is_err());
        assert!(core.delete_asset("missing.txt").is_err());
        core.write_asset_text("a.txt", "a").unwrap();
        core.delete_asset("a.txt").unwrap();
        let root = dir.path().join(TRASH_DIR);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        // Fresh entries stay; old ones go.
        assert_eq!(core.purge_trash(), 0);
        let later = SystemTime::now() + Duration::from_secs(TRASH_KEEP_DAYS * 86_400 + 60);
        let keep = Duration::from_secs(TRASH_KEEP_DAYS * 86_400);
        assert_eq!(purge_older_than(&root, keep, later), 1);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        assert!(is_trash_path(".ember/trash/000001/a.txt"));
        assert!(!is_trash_path(".ember/trashy"));
        assert!(!is_trash_path("scripts/a.spk"));
    }
}
