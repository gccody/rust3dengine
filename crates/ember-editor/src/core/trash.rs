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
//!
//! Projects come from other people (downloads, clones), and `.ember` is
//! just a folder in them: a crafted project could make `.ember` or
//! `.ember/trash` a link to somewhere else on the disk, and purging old
//! "trash" would then delete that place. So the trash is used only when
//! both are real folders inside the project ([`EditorCore::trash_root`]):
//! a link is refused with a message, never followed, purging removes only
//! real numbered folders (never through a link), and undo/redo moves only
//! through real folders.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ember_runtime::core::assets::normalize_path;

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
        let root = self
            .trash_root(true)?
            .ok_or_else(|| EditorError::State(format!("cannot make {TRASH_DIR}")))?;
        let slot = new_trash_slot(&root)?;
        let to = format!("{TRASH_DIR}/{slot}/{normalized}");
        // Below the fresh slot every folder is new: nothing to follow.
        let to_full = root.join(&slot).join(&normalized);
        if let Some(dir) = to_full.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| EditorError::Io(format!("{}: {e}", dir.display())))?;
        }
        std::fs::rename(&full, &to_full)
            .map_err(|e| EditorError::Io(format!("{}: {e}", full.display())))?;
        if meta.is_file() {
            // Model and texture import settings go with their asset.
            self.move_import_settings(&normalized, &to);
        }
        self.prefabs.invalidate(&normalized);
        // Also in play mode: the step only moves a file, and undo is there
        // after Stop (like every other file operation).
        if self.play.is_none() {
            self.end_edit();
        }
        let snap = Snapshot::capture(&self.world, &self.settings);
        self.history.push(Change::file_trash(
            format!("Delete {normalized}"),
            &snap,
            &normalized,
            &to,
        ));
        self.sync_dirty();
        self.log.info(
            "editor",
            format!("deleted {normalized} (moved to {TRASH_DIR}/{slot}; undo restores it)"),
        );
        Ok(())
    }

    /// The trash folder, checked: `.ember` and `.ember/trash` must be real
    /// folders (not links) inside the project. With `create`, missing ones
    /// are made; without, `Ok(None)` means there is no trash yet.
    ///
    /// # Errors
    /// Either is a link or not a folder (the message says what to do), or
    /// it cannot be created.
    pub(crate) fn trash_root(&self, create: bool) -> EditorResult<Option<PathBuf>> {
        let ember = self.project_dir.join(".ember");
        let root = ember.join("trash");
        for dir in [&ember, &root] {
            match std::fs::symlink_metadata(dir) {
                Ok(m) if m.file_type().is_dir() => {}
                Ok(_) => {
                    return Err(EditorError::State(format!(
                        "{} is a link or a file, not a folder: the editor does not delete into it or empty it; remove it to use the trash",
                        dir.display()
                    )));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if !create {
                        return Ok(None);
                    }
                    // `create_dir` (not `_all`) never follows a link made
                    // in between: it fails if anything is there.
                    std::fs::create_dir(dir)
                        .map_err(|e| EditorError::Io(format!("{}: {e}", dir.display())))?;
                }
                Err(e) => return Err(EditorError::Io(format!("{}: {e}", dir.display()))),
            }
        }
        let canon = |p: &Path| {
            std::fs::canonicalize(p).map_err(|e| EditorError::Io(format!("{}: {e}", p.display())))
        };
        if !canon(&root)?.starts_with(canon(&self.project_dir)?) {
            return Err(EditorError::State(format!(
                "{} is outside the project; the editor does not use it",
                root.display()
            )));
        }
        Ok(Some(root))
    }

    /// The full path of one side of an undo/redo file move: an asset path,
    /// or a path inside the (checked) trash, reached through real folders
    /// only.
    pub(crate) fn step_full_path(&self, path: &str) -> EditorResult<(String, PathBuf)> {
        let normalized = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        if is_trash_path(&normalized) {
            let root = self
                .trash_root(false)?
                .ok_or_else(|| EditorError::State(format!("{TRASH_DIR} is gone")))?;
            let rest = normalized
                .strip_prefix(TRASH_DIR)
                .unwrap_or_default()
                .trim_start_matches('/');
            let mut full = root;
            let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
            for (i, part) in parts.iter().enumerate() {
                full.push(part);
                // Every folder on the way is real (the item itself may be
                // anything: it is moved, never followed).
                if i + 1 < parts.len()
                    && std::fs::symlink_metadata(&full).is_ok_and(|m| !m.file_type().is_dir())
                {
                    return Err(EditorError::State(format!(
                        "{} is not a real folder; the editor does not move files through it",
                        full.display()
                    )));
                }
            }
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
        let root = match self.trash_root(false) {
            Ok(Some(root)) => root,
            Ok(None) => return 0,
            Err(e) => {
                self.log
                    .warn("editor", format!("not emptying the trash: {e}"));
                return 0;
            }
        };
        let keep = Duration::from_secs(TRASH_KEEP_DAYS * 24 * 60 * 60);
        let removed = purge_older_than(&root, keep, SystemTime::now());
        if removed > 0 {
            self.log.info(
                "editor",
                format!("emptied {removed} old item(s) from {TRASH_DIR}"),
            );
        }
        removed
    }
}

/// A fresh numbered folder in the trash `root`, created (so two deletes
/// never share one). Returns its name.
fn new_trash_slot(root: &Path) -> EditorResult<String> {
    let next = std::fs::read_dir(root)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| e.file_name().to_str()?.parse::<u64>().ok())
                .max()
                .map_or(1, |n| n.saturating_add(1))
        })
        .unwrap_or(1);
    let slot = format!("{next:06}");
    std::fs::create_dir(root.join(&slot)).map_err(|e| {
        EditorError::State(format!(
            "cannot make the trash folder {TRASH_DIR}/{slot}: {e}"
        ))
    })?;
    Ok(slot)
}

/// Removes the numbered trash folders under `root` (a checked real
/// folder) last modified more than `keep` before `now`. Only real folders
/// are removed: a link is skipped, never followed (`remove_dir_all` does
/// not follow links inside either). Errors are skipped (the next opening
/// tries again).
fn purge_older_than(root: &Path, keep: Duration, now: SystemTime) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    let mut removed = 0;
    for e in entries.flatten() {
        let real_dir = e.file_type().is_ok_and(|t| t.is_dir());
        let numbered = e
            .file_name()
            .to_str()
            .is_some_and(|n| n.parse::<u64>().is_ok());
        let old = std::fs::symlink_metadata(e.path())
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age > keep);
        if real_dir && numbered && old && std::fs::remove_dir_all(e.path()).is_ok() {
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
        assert!(err.contains("something new is at"), "{err}");
        assert!(
            err.contains(".ember/trash/000001/notes.txt"),
            "says where it is: {err}"
        );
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

    #[cfg(unix)]
    #[test]
    fn a_linked_trash_is_never_followed() {
        use std::os::unix::fs::symlink;
        let outside = tempfile::tempdir().unwrap();
        let precious = outside.path().join("2019");
        std::fs::create_dir_all(&precious).unwrap();
        std::fs::write(precious.join("photo.jpg"), b"irreplaceable").unwrap();
        let old = SystemTime::now() - Duration::from_secs(30 * 86_400);
        std::fs::File::open(&precious)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let project = tempfile::tempdir().unwrap();
        drop(EditorCore::open(project.path(), true).unwrap());
        std::fs::create_dir_all(project.path().join(".ember")).unwrap();
        let _ = std::fs::remove_dir_all(project.path().join(".ember/trash"));
        symlink(outside.path(), project.path().join(".ember/trash")).unwrap();
        // Opening the project purges nothing through the link.
        let mut core = EditorCore::open(project.path(), true).unwrap();
        assert!(precious.join("photo.jpg").is_file());
        // Deleting refuses rather than moving project files through it.
        core.write_asset_text("a.txt", "a").unwrap();
        let err = core.delete_asset("a.txt").unwrap_err().to_string();
        assert!(err.contains("link"), "{err}");
        assert!(project.path().join("a.txt").is_file());
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 1);
        // `.ember` itself as a link is refused the same way.
        let p2 = tempfile::tempdir().unwrap();
        drop(EditorCore::open(p2.path(), true).unwrap());
        let _ = std::fs::remove_dir_all(p2.path().join(".ember"));
        symlink(outside.path(), p2.path().join(".ember")).unwrap();
        let mut core = EditorCore::open(p2.path(), true).unwrap();
        core.write_asset_text("b.txt", "b").unwrap();
        assert!(core.delete_asset("b.txt").is_err());
        assert!(precious.join("photo.jpg").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn purging_skips_links_inside_the_trash() {
        use std::os::unix::fs::symlink;
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("keep.txt"), b"k").unwrap();
        let (dir, mut core) = core();
        core.write_asset_text("a.txt", "a").unwrap();
        core.delete_asset("a.txt").unwrap();
        let root = dir.path().join(TRASH_DIR);
        symlink(outside.path(), root.join("000099")).unwrap();
        let later = SystemTime::now() + Duration::from_secs(TRASH_KEEP_DAYS * 86_400 + 60);
        let keep = Duration::from_secs(TRASH_KEEP_DAYS * 86_400);
        assert_eq!(
            purge_older_than(&root, keep, later),
            1,
            "only the real slot"
        );
        assert!(outside.path().join("keep.txt").is_file());
    }

    #[test]
    fn deleting_in_play_mode_is_undoable_after_stop() {
        let (dir, mut core) = core();
        core.write_asset_text("a.txt", "a").unwrap();
        core.start_play().unwrap();
        core.delete_asset("a.txt").unwrap();
        core.stop_play();
        assert_eq!(core.undo().unwrap().as_deref(), Some("Delete a.txt"));
        assert!(dir.path().join("a.txt").is_file());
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
