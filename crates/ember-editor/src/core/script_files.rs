//! Says in the console when a script appears or disappears outside the
//! editor.
//!
//! A script written in VS Code, pulled in with `git checkout` or deleted in
//! the file manager used to show up (or vanish) in the asset browser
//! without a word: nothing told the user the editor had noticed, whether the
//! new file compiles, or that entities in the scene still use a script that
//! is gone. Godot and Unity both answer that in their console or file
//! panel. The project watcher ([`super::watcher`]) reports changed paths;
//! [`EditorCore::note_script_files`] compares the project's scripts with the
//! ones it knew and logs each addition (with its first compile error, if
//! any) and each removal (with the entities that still use it).
//!
//! The watcher also sees the editor's own writes, which must not be
//! reported as made "outside the editor". Every editor operation that
//! creates, moves or deletes a project file resolves the path through one
//! of a few helpers (`writable_path`, `checked_asset_path`), which record it
//! here for a short while ([`note_editor_touch`]); a script whose file (or a
//! folder above it) the editor touched recently is taken in silently. The
//! record is process-wide but keyed by absolute path, so several editors
//! (or tests) in one process never hide each other's notes.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::EditorCore;
use super::watcher::FileChanges;

/// How long an editor write keeps the watcher's echo of it quiet.
const ECHO_WINDOW: Duration = Duration::from_secs(10);

/// Paths remembered at most (the oldest are forgotten first).
const MAX_TOUCHED: usize = 512;

/// Entities named at most in a removal note.
const MAX_NAMED_USERS: usize = 5;

/// Absolute paths the editor itself wrote, moved or deleted lately.
static EDITOR_TOUCHED: Mutex<Vec<(PathBuf, Instant)>> = Mutex::new(Vec::new());

/// Records that the editor is about to create, change, move or delete the
/// file or folder at `full` (an absolute path inside a project).
pub(crate) fn note_editor_touch(full: &Path) {
    let now = Instant::now();
    let mut touched = EDITOR_TOUCHED
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    touched.retain(|(_, at)| now.duration_since(*at) < ECHO_WINDOW);
    if touched.len() >= MAX_TOUCHED {
        touched.remove(0);
    }
    touched.push((full.to_path_buf(), now));
}

/// Did the editor touch `full`, or a folder above it, within the last
/// [`ECHO_WINDOW`]?
fn touched_by_editor(full: &Path) -> bool {
    let now = Instant::now();
    EDITOR_TOUCHED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|(p, at)| now.duration_since(*at) < ECHO_WINDOW && full.starts_with(p))
}

/// One script that appeared or disappeared outside the editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptFileNote {
    /// A new script (project path).
    Added(String),
    /// A script that is gone (project path).
    Removed(String),
}

impl EditorCore {
    /// Compares the project's scripts with the ones known before `changes`
    /// (the disk watcher's report) and logs the scripts other programs
    /// added or removed (see the module docs). The first call only learns
    /// the scripts. Returns what was logged, in path order.
    pub fn note_script_files(&mut self, changes: &FileChanges) -> Vec<ScriptFileNote> {
        let Some(known) = &self.known_scripts else {
            self.known_scripts = Some(self.script_paths().into_iter().collect());
            return Vec::new();
        };
        if !changes.everything && !changes.paths.iter().any(|p| may_hold_scripts(p, known)) {
            return Vec::new();
        }
        let current: BTreeSet<String> = self.script_paths().into_iter().collect();
        let outside = |path: &str| {
            self.assets
                .full_path(path)
                .is_ok_and(|full| !touched_by_editor(&full))
        };
        let mut notes: Vec<ScriptFileNote> = current
            .difference(known)
            .filter(|p| outside(p))
            .map(|p| ScriptFileNote::Added(p.clone()))
            .collect();
        notes.extend(
            known
                .difference(&current)
                .filter(|p| outside(p))
                .map(|p| ScriptFileNote::Removed(p.clone())),
        );
        self.known_scripts = Some(current);
        for note in &notes {
            match note {
                ScriptFileNote::Added(path) => self.log_added_script(path),
                ScriptFileNote::Removed(path) => self.log_removed_script(path),
            }
        }
        notes
    }

    fn log_added_script(&mut self, path: &str) {
        let source = match self.read_script_bounded(path) {
            Ok(s) => s,
            Err(e) => {
                self.log.warn(
                    "editor",
                    format!("New script {path} (added outside the editor) cannot be read: {e}"),
                );
                return;
            }
        };
        let diags = self.check_script_source(path, &source);
        let errors: Vec<_> = diags.iter().filter(|d| d.is_error()).collect();
        match errors.first() {
            None => self.log.info(
                "editor",
                format!("New script {path} (added outside the editor): no problems"),
            ),
            Some(first) => self.log.warn(
                "editor",
                format!(
                    "New script {path} (added outside the editor) has {} error{}: {}:{}:{}: {}",
                    errors.len(),
                    if errors.len() == 1 { "" } else { "s" },
                    path,
                    first.line,
                    first.col,
                    first.message
                ),
            ),
        };
    }

    fn log_removed_script(&mut self, path: &str) {
        let users: Vec<String> = self
            .world
            .entities()
            .into_iter()
            .filter(|&id| {
                self.world
                    .get::<ember_runtime::core::Script>(id)
                    .is_some_and(|s| s.entries().iter().any(|e| e.path == path))
            })
            .map(|id| self.world.name(id))
            .collect();
        if users.is_empty() {
            self.log.info(
                "editor",
                format!("Script {path} was deleted outside the editor"),
            );
            return;
        }
        let mut named = users
            .iter()
            .take(MAX_NAMED_USERS)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if users.len() > MAX_NAMED_USERS {
            named.push_str(&format!(" and {} more", users.len() - MAX_NAMED_USERS));
        }
        self.log.warn(
            "editor",
            format!(
                "Script {path} was deleted outside the editor, but {} still use{} it: {named}",
                if users.len() == 1 {
                    "1 entity".to_string()
                } else {
                    format!("{} entities", users.len())
                },
                if users.len() == 1 { "s" } else { "" },
            ),
        );
    }
}

/// Can a change to `path` add or remove a script: a `.spk` file, or a
/// folder (a new folder may hold scripts; a removed one held some we knew)?
fn may_hold_scripts(path: &str, known: &BTreeSet<String>) -> bool {
    if path.ends_with(".spk") {
        return true;
    }
    let last = path.rsplit('/').next().unwrap_or(path);
    if !last.contains('.') {
        return true;
    }
    let prefix = format!("{path}/");
    known.iter().any(|k| k.starts_with(&prefix))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn changes(paths: &[&str]) -> FileChanges {
        FileChanges {
            paths: paths.iter().map(|p| (*p).to_string()).collect(),
            everything: false,
        }
    }

    fn project() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core)
    }

    #[test]
    fn scripts_made_and_removed_by_other_programs_are_reported() {
        let (dir, mut core) = project();
        std::fs::create_dir_all(dir.path().join("scripts")).unwrap();
        std::fs::write(dir.path().join("scripts/old.spk"), "fn on_start() {}\n").unwrap();
        // The first report only learns what is there.
        assert!(core.note_script_files(&changes(&[])).is_empty());

        // VS Code writes a new script; a broken one says where it breaks.
        std::fs::write(
            dir.path().join("scripts/pickup.spk"),
            "fn on_start() {\n    let x: int = \"no\"\n}\n",
        )
        .unwrap();
        let notes = core.note_script_files(&changes(&["scripts/pickup.spk"]));
        assert_eq!(
            notes,
            vec![ScriptFileNote::Added("scripts/pickup.spk".into())]
        );
        let last = core.log.entries().last().unwrap().clone();
        assert!(
            last.message
                .starts_with("New script scripts/pickup.spk (added outside the editor) has 1 error: scripts/pickup.spk:2:"),
            "{}",
            last.message
        );

        // The file manager deletes a script an entity uses.
        let e = core.create_entity("Player", None, None).unwrap();
        core.world
            .insert(e, ember_runtime::core::Script::new("scripts/old.spk"))
            .unwrap();
        std::fs::remove_file(dir.path().join("scripts/old.spk")).unwrap();
        let notes = core.note_script_files(&changes(&["scripts/old.spk"]));
        assert_eq!(
            notes,
            vec![ScriptFileNote::Removed("scripts/old.spk".into())]
        );
        let last = core.log.entries().last().unwrap().clone();
        assert_eq!(last.level, ember_runtime::LogLevel::Warn);
        assert_eq!(
            last.message,
            "Script scripts/old.spk was deleted outside the editor, but 1 entity still uses it: Player"
        );

        // A whole folder of scripts appears at once (git checkout).
        std::fs::create_dir_all(dir.path().join("ai")).unwrap();
        std::fs::write(dir.path().join("ai/brain.spk"), "fn on_start() {}\n").unwrap();
        let notes = core.note_script_files(&changes(&["ai"]));
        assert_eq!(notes, vec![ScriptFileNote::Added("ai/brain.spk".into())]);
        assert!(
            core.log
                .entries()
                .last()
                .unwrap()
                .message
                .ends_with("(added outside the editor): no problems")
        );
        // Changes to other files cost nothing and say nothing.
        assert!(
            core.note_script_files(&changes(&["textures/a.png"]))
                .is_empty()
        );
    }

    #[test]
    fn the_editors_own_script_files_are_not_reported() {
        let (_dir, mut core) = project();
        assert!(core.note_script_files(&changes(&[])).is_empty());
        core.write_asset_text("scripts/mine.spk", "fn on_start() {}\n")
            .unwrap();
        assert!(
            core.note_script_files(&changes(&["scripts/mine.spk"]))
                .is_empty()
        );
        core.rename_asset("scripts/mine.spk", "scripts/ours.spk")
            .unwrap();
        assert!(
            core.note_script_files(&changes(&["scripts/mine.spk", "scripts/ours.spk"]))
                .is_empty()
        );
        core.delete_asset("scripts/ours.spk").unwrap();
        assert!(
            core.note_script_files(&FileChanges {
                paths: BTreeSet::new(),
                everything: true
            })
            .is_empty()
        );
    }
}
