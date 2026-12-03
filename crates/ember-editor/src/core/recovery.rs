//! Autosave and crash recovery.
//!
//! An editor crash (or a killed process, a power cut) must not take the
//! unsaved work of the last hour with it. The editor therefore writes its
//! unsaved documents now and then to a recovery folder of the project,
//! `<project>/.ember/recovery/<session>/`. The documents never go to their
//! own files: the user decides what to save, and a recovery copy must never
//! replace a file the user saved (or changed elsewhere) in the meantime.
//!
//! Each editor session owns one folder and holds an exclusive lock on its
//! `lock` file for as long as it runs. A folder whose lock can be taken
//! belongs to a session that ended without cleaning up, which is exactly a
//! crash; the next editor offers to restore it. Clean exits and saves
//! remove the session's copies, so nothing is offered after a normal day.
//!
//! What a restore brings back:
//! * the scene opens at its own path as an *unsaved* document that still
//!   knows which version of the file it was based on, so saving it over a
//!   file that changed since asks first (see
//!   [`EditorCore::scene_changed_on_disk`]);
//! * prefabs (and any further scene) are written next to their file as
//!   `name (recovered).prefab.ron`, never over it;
//! * script buffers are handed back to the caller (the GUI opens them as
//!   unsaved tabs).
//!
//! Every file is written with [`atomic_write`], so a crash during an
//! autosave leaves the previous copy intact. The folder is tool state like
//! the rest of `.ember` (hidden from the asset browser and exports).

use std::collections::BTreeSet;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use ember_runtime::core::assets::{AssetSource, normalize_path};
use ember_runtime::core::fsutil::atomic_write;
use serde::{Deserialize, Serialize};

use super::{EditorCore, EditorError, EditorResult, content_hash, invalid};

/// The recovery folder, relative to the project.
pub const RECOVERY_DIR: &str = ".ember/recovery";
/// How often front ends copy unsaved work to the recovery folder.
pub const AUTOSAVE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
/// Crashed sessions kept for recovery; older ones are removed when a new
/// session starts autosaving.
pub const MAX_RECOVERY_SESSIONS: usize = 5;
/// Largest manifest read back.
const MAX_MANIFEST_BYTES: u64 = 1 << 20;
/// Largest recovered document read back (the scene limit).
const MAX_DOCUMENT_BYTES: u64 = ember_runtime::core::scene::MAX_SCENE_BYTES as u64;
/// Most documents in one session.
const MAX_ENTRIES: usize = 256;
/// The manifest's file name.
const MANIFEST: &str = "manifest.json";
/// The lock file's name.
const LOCK: &str = "lock";

/// What kind of document a recovery copy is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecoveredKind {
    /// A scene.
    Scene,
    /// A prefab open for editing.
    Prefab,
    /// A script buffer.
    Script,
}

/// One document of a recovery session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryEntry {
    /// The kind of document.
    pub kind: RecoveredKind,
    /// The document's project path.
    pub path: String,
    /// The copy's file name inside the session folder.
    pub file: String,
    /// Content hash of the file the unsaved document was based on (`None`
    /// for a document that was never saved).
    pub base_hash: Option<u64>,
}

/// A session's manifest, and what [`EditorCore::recovery_sessions`] lists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverySession {
    /// The session id (its folder name).
    pub id: String,
    /// When the copies were written (seconds since the Unix epoch).
    pub updated: u64,
    /// The documents.
    pub entries: Vec<RecoveryEntry>,
}

/// An unsaved script buffer handed to [`EditorCore::autosave`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsavedScript {
    /// The script's project path.
    pub path: String,
    /// The unsaved text.
    pub text: String,
    /// Content hash of the saved text the buffer started from.
    pub base_hash: Option<u64>,
}

/// A script buffer brought back by [`EditorCore::restore_recovery`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RecoveredScript {
    /// The script's project path.
    pub path: String,
    /// The recovered (unsaved) text.
    pub text: String,
    /// The file changed after the buffer was last autosaved: saving the
    /// buffer would replace that change.
    pub changed_on_disk: bool,
}

/// What [`EditorCore::restore_recovery`] brought back.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RestoreReport {
    /// The scene now open as an unsaved document.
    pub scene: Option<String>,
    /// Documents written next to their file: `(original, copy)`.
    pub copies: Vec<(String, String)>,
    /// Script buffers for the caller to open.
    pub scripts: Vec<RecoveredScript>,
    /// Documents that could not be brought back, with the reason.
    pub skipped: Vec<String>,
}

/// The session this editor writes to (created by the first autosave that
/// has something to save).
#[derive(Debug)]
struct OwnSession {
    id: String,
    dir: PathBuf,
    /// Held locked while the session runs (see the module docs).
    _lock: File,
    /// Fingerprint of the last copies written (identical autosaves are
    /// skipped).
    written: Option<u64>,
}

/// Recovery state of an [`EditorCore`].
#[derive(Debug, Default)]
pub(crate) struct RecoveryState {
    own: Option<OwnSession>,
    /// The script buffers of the last autosave, kept when a save refreshes
    /// the copies.
    scripts: Vec<UnsavedScript>,
}

/// A document to copy.
struct Doc {
    kind: RecoveredKind,
    path: String,
    base_hash: Option<u64>,
    text: String,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A fresh session id: time, process and a counter (several editors in one
/// process, as in tests, get distinct ids).
fn new_session_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!(
        "{millis}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// Session ids come from folder names and RPC parameters: digits and dashes
/// only, so they can never name another path.
fn valid_session_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_digit() || b == b'-')
}

/// Is the session in `dir` still running (its lock is held)?
fn session_alive(dir: &Path) -> bool {
    match File::options().read(true).write(true).open(dir.join(LOCK)) {
        Ok(f) => f.try_lock().is_err(),
        // No lock file: an incomplete folder, not a running session.
        Err(_) => false,
    }
}

fn read_bounded(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    std::fs::read(path).ok()
}

fn read_manifest(dir: &Path) -> Option<RecoverySession> {
    let bytes = read_bounded(&dir.join(MANIFEST), MAX_MANIFEST_BYTES)?;
    let session: RecoverySession = serde_json::from_slice(&bytes).ok()?;
    (session.entries.len() <= MAX_ENTRIES).then_some(session)
}

/// `prefabs/crate.prefab.ron` -> `prefabs/crate (recovered).prefab.ron`
/// (`(recovered 2)`, ... if taken).
fn recovered_name(path: &str, n: usize) -> String {
    let (dir, file) = path.rsplit_once('/').map_or(("", path), |(d, f)| (d, f));
    let (stem, ext) = file.split_once('.').map_or((file, ""), |(s, e)| (s, e));
    let tag = if n <= 1 {
        "(recovered)".to_string()
    } else {
        format!("(recovered {n})")
    };
    let name = if ext.is_empty() {
        format!("{stem} {tag}")
    } else {
        format!("{stem} {tag}.{ext}")
    };
    if dir.is_empty() {
        name
    } else {
        format!("{dir}/{name}")
    }
}

impl EditorCore {
    fn recovery_root(&self) -> PathBuf {
        self.project_dir.join(RECOVERY_DIR)
    }

    /// Writes recovery copies of everything unsaved: the open scene or
    /// prefab, the scene waiting behind a prefab, and the given script
    /// buffers (the GUI's unsaved tabs). With nothing unsaved the session's
    /// copies are removed. Never touches the documents' own files. Returns
    /// the number of documents copied.
    pub fn autosave(&mut self, scripts: &[UnsavedScript]) -> EditorResult<usize> {
        let mut docs = Vec::new();
        if self.dirty {
            let (path, text, base_hash) = self.document_text()?;
            let kind = if self.prefab_mode.is_some() {
                RecoveredKind::Prefab
            } else {
                RecoveredKind::Scene
            };
            docs.push(Doc {
                kind,
                path,
                base_hash,
                text,
            });
        }
        if let Some((path, text, base_hash)) = self.waiting_scene_text()? {
            docs.push(Doc {
                kind: RecoveredKind::Scene,
                path,
                base_hash,
                text,
            });
        }
        let mut kept = Vec::new();
        for s in scripts.iter().take(MAX_ENTRIES.saturating_sub(docs.len())) {
            let path = normalize_path(&s.path).map_err(|e| invalid(e.to_string()))?;
            if !path.ends_with(".spk") || s.text.len() as u64 > MAX_DOCUMENT_BYTES {
                return Err(invalid(format!(
                    "`{path}` is not a script buffer to autosave"
                )));
            }
            docs.push(Doc {
                kind: RecoveredKind::Script,
                path: path.clone(),
                base_hash: s.base_hash,
                text: s.text.clone(),
            });
            kept.push(UnsavedScript { path, ..s.clone() });
        }
        self.recovery.scripts = kept;
        self.write_recovery(&docs)?;
        Ok(docs.len())
    }

    /// Rewrites the copies after a save: the saved document drops out, the
    /// rest stays. A no-op while nothing was autosaved. Failures are
    /// logged: the save itself succeeded.
    pub(crate) fn refresh_recovery(&mut self) {
        if self.recovery.own.is_none() {
            return;
        }
        let scripts = std::mem::take(&mut self.recovery.scripts);
        if let Err(e) = self.autosave(&scripts) {
            self.log
                .warn("editor", format!("could not update the autosave: {e}"));
        }
    }

    fn write_recovery(&mut self, docs: &[Doc]) -> EditorResult<()> {
        if docs.is_empty() {
            self.clear_recovery();
            return Ok(());
        }
        let mut fingerprint = Vec::new();
        for d in docs {
            fingerprint.extend_from_slice(d.path.as_bytes());
            fingerprint.push(0);
            fingerprint.extend_from_slice(&d.base_hash.unwrap_or(0).to_le_bytes());
            fingerprint.extend_from_slice(&content_hash(d.text.as_bytes()).to_le_bytes());
        }
        let fingerprint = content_hash(&fingerprint);
        if self
            .recovery
            .own
            .as_ref()
            .is_some_and(|o| o.written == Some(fingerprint) && o.dir.join(MANIFEST).is_file())
        {
            return Ok(());
        }
        if self.recovery.own.is_none() {
            self.recovery.own = Some(self.start_session()?);
            self.prune_recovery_sessions();
        }
        let Some(own) = &mut self.recovery.own else {
            return Ok(());
        };
        let io = |p: &Path, e: std::io::Error| EditorError::Io(format!("{}: {e}", p.display()));
        let mut entries = Vec::with_capacity(docs.len());
        for (i, d) in docs.iter().enumerate() {
            let ext = match d.kind {
                RecoveredKind::Script => "spk",
                RecoveredKind::Scene | RecoveredKind::Prefab => "ron",
            };
            let file = format!("doc-{i}.{ext}");
            let full = own.dir.join(&file);
            atomic_write(&full, d.text.as_bytes()).map_err(|e| io(&full, e))?;
            entries.push(RecoveryEntry {
                kind: d.kind,
                path: d.path.clone(),
                file,
                base_hash: d.base_hash,
            });
        }
        let session = RecoverySession {
            id: own.id.clone(),
            updated: now_secs(),
            entries,
        };
        let json = serde_json::to_vec_pretty(&session).map_err(|e| invalid(e.to_string()))?;
        let manifest = own.dir.join(MANIFEST);
        atomic_write(&manifest, &json).map_err(|e| io(&manifest, e))?;
        // Copies of documents that are saved now.
        let current: BTreeSet<&str> = session.entries.iter().map(|e| e.file.as_str()).collect();
        if let Ok(list) = std::fs::read_dir(&own.dir) {
            for entry in list.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("doc-") && !current.contains(name.as_ref()) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        own.written = Some(fingerprint);
        Ok(())
    }

    fn start_session(&self) -> EditorResult<OwnSession> {
        let id = new_session_id();
        let dir = self.recovery_root().join(&id);
        let io = |e: std::io::Error| EditorError::Io(format!("{}: {e}", dir.display()));
        std::fs::create_dir_all(&dir).map_err(io)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(LOCK))
            .map_err(io)?;
        lock.try_lock()
            .map_err(|e| EditorError::Io(format!("{}: cannot lock: {e}", dir.display())))?;
        Ok(OwnSession {
            id,
            dir,
            _lock: lock,
            written: None,
        })
    }

    /// Removes crashed sessions beyond the newest
    /// [`MAX_RECOVERY_SESSIONS`], and empty leftovers.
    fn prune_recovery_sessions(&self) {
        let sessions = self.recovery_sessions();
        for s in sessions.iter().skip(MAX_RECOVERY_SESSIONS) {
            let _ = std::fs::remove_dir_all(self.recovery_root().join(&s.id));
        }
    }

    /// Removes this session's recovery copies (after a clean exit, or when
    /// the user chose to discard the unsaved changes).
    pub fn clear_recovery(&mut self) {
        if let Some(own) = self.recovery.own.take()
            && let Err(e) = std::fs::remove_dir_all(&own.dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            self.log.warn(
                "editor",
                format!("could not remove {}: {e}", own.dir.display()),
            );
        }
        self.recovery.scripts.clear();
        // Leave no empty `.ember/recovery` behind.
        let _ = std::fs::remove_dir(self.recovery_root());
    }

    /// The id of this editor's own recovery session, once it autosaved.
    pub fn recovery_session_id(&self) -> Option<&str> {
        self.recovery.own.as_ref().map(|o| o.id.as_str())
    }

    /// Sessions that ended without cleaning up (a crash) and left copies
    /// of unsaved work, newest first. Running sessions (another editor on
    /// the same project) are not listed.
    pub fn recovery_sessions(&self) -> Vec<RecoverySession> {
        let own = self.recovery_session_id().map(str::to_string);
        let Ok(list) = std::fs::read_dir(self.recovery_root()) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in list.flatten() {
            let id = entry.file_name().to_string_lossy().into_owned();
            if !valid_session_id(&id) || own.as_deref() == Some(id.as_str()) {
                continue;
            }
            let dir = entry.path();
            if !dir.is_dir() || session_alive(&dir) {
                continue;
            }
            match read_manifest(&dir) {
                Some(mut s) if !s.entries.is_empty() => {
                    s.id = id;
                    out.push(s);
                }
                // Nothing recoverable (an autosave that never finished).
                _ => {
                    let _ = std::fs::remove_dir_all(&dir);
                }
            }
        }
        out.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| b.id.cmp(&a.id)));
        out
    }

    /// The folder of a crashed session, refusing ids that are malformed,
    /// unknown, this editor's own or still running.
    fn crashed_session_dir(&self, id: &str) -> EditorResult<PathBuf> {
        if !valid_session_id(id) {
            return Err(invalid(format!("`{id}` is not a recovery session")));
        }
        if self.recovery_session_id() == Some(id) {
            return Err(invalid("that is this editor's own autosave"));
        }
        let dir = self.recovery_root().join(id);
        if !dir.is_dir() {
            return Err(invalid(format!("no recovery session `{id}`")));
        }
        if session_alive(&dir) {
            return Err(EditorError::State(format!(
                "recovery session `{id}` belongs to an editor that is still running"
            )));
        }
        Ok(dir)
    }

    /// Restores a crashed session (see the module docs for where each kind
    /// of document goes), then removes it. Refuses while the open document
    /// has unsaved changes, since the recovered scene replaces it.
    pub fn restore_recovery(&mut self, id: &str) -> EditorResult<RestoreReport> {
        let dir = self.crashed_session_dir(id)?;
        let session = read_manifest(&dir)
            .ok_or_else(|| invalid(format!("recovery session `{id}` is unreadable")))?;
        let scene_entry = session
            .entries
            .iter()
            .position(|e| e.kind == RecoveredKind::Scene);
        if scene_entry.is_some() && self.has_unsaved_changes() {
            return Err(EditorError::State(
                "save or discard the open changes before restoring the recovered scene".into(),
            ));
        }
        let mut report = RestoreReport::default();
        for (i, entry) in session.entries.iter().enumerate() {
            let Ok(path) = normalize_path(&entry.path) else {
                report
                    .skipped
                    .push(format!("`{}`: not a project path", entry.path));
                continue;
            };
            let text = if entry.file.contains(['/', '\\']) || entry.file.starts_with('.') {
                None
            } else {
                read_bounded(&dir.join(&entry.file), MAX_DOCUMENT_BYTES)
                    .and_then(|b| String::from_utf8(b).ok())
            };
            let Some(text) = text else {
                report
                    .skipped
                    .push(format!("{path}: the copy is missing or unreadable"));
                continue;
            };
            match entry.kind {
                RecoveredKind::Script => {
                    let disk = self.assets.read(&path).ok().map(|b| content_hash(&b));
                    report.scripts.push(RecoveredScript {
                        changed_on_disk: disk != entry.base_hash,
                        path,
                        text,
                    });
                }
                RecoveredKind::Scene if Some(i) == scene_entry => {
                    match self.load_scene_text(&path, &text) {
                        Ok(()) => {
                            // Unsaved, and based on the version it was
                            // edited from: saving over a newer file asks.
                            self.scene_mtime = None;
                            self.scene_hash = entry.base_hash;
                            self.history.mark_unsaved();
                            self.sync_dirty();
                            report.scene = Some(path);
                        }
                        Err(e) => report.skipped.push(format!("{path}: {e}")),
                    }
                }
                RecoveredKind::Scene | RecoveredKind::Prefab => {
                    match self.write_recovered_copy(&path, &text) {
                        Ok(copy) => report.copies.push((path, copy)),
                        Err(e) => report.skipped.push(format!("{path}: {e}")),
                    }
                }
            }
        }
        // The restored work is unsaved again: copy it into this session
        // before the crashed one goes, so a second crash loses nothing.
        let unsaved: Vec<UnsavedScript> = report
            .scripts
            .iter()
            .map(|s| UnsavedScript {
                path: s.path.clone(),
                text: s.text.clone(),
                base_hash: session
                    .entries
                    .iter()
                    .find(|e| e.kind == RecoveredKind::Script && e.path == s.path)
                    .and_then(|e| e.base_hash),
            })
            .collect();
        if let Err(e) = self.autosave(&unsaved) {
            self.log.warn(
                "editor",
                format!("kept recovery session {id}: could not autosave the restored work: {e}"),
            );
            return Ok(report);
        }
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            self.log
                .warn("editor", format!("could not remove {}: {e}", dir.display()));
        }
        let mut restored: Vec<String> = report.scene.iter().cloned().collect();
        restored.extend(report.copies.iter().map(|(_, c)| c.clone()));
        restored.extend(report.scripts.iter().map(|s| s.path.clone()));
        self.log.info(
            "editor",
            format!("restored unsaved work: {}", restored.join(", ")),
        );
        for s in &report.skipped {
            self.log.warn("editor", format!("not restored: {s}"));
        }
        Ok(report)
    }

    /// Writes a recovered document next to its file under a free
    /// `(recovered)` name. Returns the new path.
    fn write_recovered_copy(&mut self, path: &str, text: &str) -> EditorResult<String> {
        for n in 1..=99 {
            let copy = recovered_name(path, n);
            if !self.assets.exists(&copy) {
                super::write_project_file(&self.assets, &copy, text.as_bytes())?;
                return Ok(copy);
            }
        }
        Err(invalid(format!(
            "no free name for a recovered copy of `{path}`"
        )))
    }

    /// Deletes a crashed session's copies.
    pub fn discard_recovery(&mut self, id: &str) -> EditorResult<()> {
        let dir = self.crashed_session_dir(id)?;
        std::fs::remove_dir_all(&dir)
            .map_err(|e| EditorError::Io(format!("{}: {e}", dir.display())))?;
        let _ = std::fs::remove_dir(self.recovery_root());
        self.log
            .info("editor", format!("discarded recovery session {id}"));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovered_names_keep_the_extension() {
        assert_eq!(
            recovered_name("prefabs/crate.prefab.ron", 1),
            "prefabs/crate (recovered).prefab.ron"
        );
        assert_eq!(
            recovered_name("main.scene.ron", 3),
            "main (recovered 3).scene.ron"
        );
        assert_eq!(recovered_name("a/b/notes", 1), "a/b/notes (recovered)");
    }

    #[test]
    fn session_ids_cannot_name_other_paths() {
        assert!(valid_session_id("1700000000000-42-0"));
        for bad in ["", "..", "../x", "a", "1/2", &"1".repeat(65)] {
            assert!(!valid_session_id(bad), "{bad}");
        }
        assert_ne!(new_session_id(), new_session_id());
    }
}
