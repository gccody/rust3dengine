//! The open document against its file on disk.
//!
//! Another program, a version-control checkout or a teammate can change the
//! scene (or the prefab open for editing) while the editor has it open.
//! Saving must then not silently replace their version
//! ([`EditorCore::save_scene`] refuses with a conflict), and the user needs
//! to see what differs and choose: take the version on disk, or keep theirs
//! and overwrite it.
//!
//! Taking the version on disk is an undoable step ("Reload from disk"), so
//! even that choice never throws the editor's version away: one undo brings
//! it back. After such an undo the file still holds the other version while
//! the editor shows its own, so saving is an ordinary save that replaces
//! it; the editor remembers this until the document is saved, reloaded or
//! the reload redone ([`EditorCore::save_overwrites_reload`]) so the user is
//! told before saving. The comparison is by entity, named the way the
//! hierarchy names them, which is what people can act on.
//!
//! Detecting a change is by content hash, never by modification time
//! alone: a file can change without its time moving (coarse timestamps,
//! tools that restore times), and a time can move without a change (a
//! `touch`, a checkout of the same version). Polling hashes the file only
//! when its time or size differs from the last hash taken, so a large
//! scene is not read every second; saving always hashes it afresh.

use std::collections::BTreeMap;
use std::time::SystemTime;

use ember_runtime::core::EntityId;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::scene::{EntityRecord, Prefab, SceneFile};
use serde::Serialize;

use super::prefabs::prefab_error;
use super::{EditorCore, EditorError, EditorResult, content_hash, invalid};
use crate::history::{Change, DocState, Snapshot};

/// The last hash taken of the open document's file, and the file's path,
/// modification time and size at the time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DiskProbe {
    path: String,
    modified: Option<SystemTime>,
    len: u64,
    hash: u64,
}

/// The undo label of [`EditorCore::reload_from_disk`].
pub const RELOAD_LABEL: &str = "Reload from disk";

/// Most entity names listed per group of [`DiskDiff`].
const MAX_LISTED: usize = 50;

/// How the open document differs from its file on disk.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DiskDiff {
    /// The document's path.
    pub path: String,
    /// The file changed on disk since the editor opened or saved it.
    pub changed_on_disk: bool,
    /// The editor has unsaved changes.
    pub unsaved: bool,
    /// Entities only in the file on disk.
    pub only_on_disk: Vec<String>,
    /// Entities only in the editor.
    pub only_in_editor: Vec<String>,
    /// Entities in both, with different contents.
    pub different: Vec<String>,
    /// Scene settings (environment, physics) differ.
    pub settings_differ: bool,
    /// Entities beyond the listed ones (each list holds at most 50 names).
    pub more: usize,
    /// The document's name or the file's leading comments differ.
    pub details_differ: bool,
    /// The saved text differs at all (also when only formatting or
    /// comments do).
    pub text_differs: bool,
    /// "Reload from disk" was undone: saving replaces the file's version
    /// with the editor's (see [`EditorCore::save_overwrites_reload`]).
    pub overwrites_reloaded: bool,
}

impl DiskDiff {
    /// Do the two versions hold the same entities and settings?
    pub fn is_empty(&self) -> bool {
        self.only_on_disk.is_empty()
            && self.only_in_editor.is_empty()
            && self.different.is_empty()
            && !self.settings_differ
            && self.more == 0
    }
}

fn label(r: &EntityRecord) -> String {
    match r.name.as_ref().map(|n| n.0.trim()) {
        Some(n) if !n.is_empty() => format!("{n} (entity {})", r.id),
        _ => format!("entity {}", r.id),
    }
}

/// Compares two sets of records by id.
fn compare(disk: &[EntityRecord], mine: &[EntityRecord], diff: &mut DiskDiff) {
    let disk: BTreeMap<EntityId, &EntityRecord> = disk.iter().map(|r| (r.id, r)).collect();
    let mine: BTreeMap<EntityId, &EntityRecord> = mine.iter().map(|r| (r.id, r)).collect();
    let push = |list: &mut Vec<String>, r: &EntityRecord, more: &mut usize| {
        if list.len() < MAX_LISTED {
            list.push(label(r));
        } else {
            *more += 1;
        }
    };
    for (id, r) in &disk {
        match mine.get(id) {
            None => push(&mut diff.only_on_disk, r, &mut diff.more),
            Some(m) if m != r => {
                if diff.different.len() < MAX_LISTED && m.name != r.name {
                    // The same id holds another entity in each version.
                    diff.different
                        .push(format!("{} (on disk: {})", label(m), label(r)));
                } else {
                    push(&mut diff.different, m, &mut diff.more);
                }
            }
            Some(_) => {}
        }
    }
    for (id, r) in &mine {
        if !disk.contains_key(id) {
            push(&mut diff.only_in_editor, r, &mut diff.more);
        }
    }
}

impl EditorCore {
    /// Content hash of the open document's file now (`Ok(None)`: there is
    /// no file). With `fresh` the file is always read; otherwise the last
    /// hash is reused while the file's modification time and size are
    /// unchanged.
    fn disk_hash(&self, fresh: bool) -> std::io::Result<Option<u64>> {
        let full = self
            .assets
            .full_path(&self.scene_path)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        let meta = match std::fs::metadata(&full) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let (modified, len) = (meta.modified().ok(), meta.len());
        if !fresh
            && let Some(p) = self.disk_probe.borrow().as_ref()
            && p.path == self.scene_path
            && p.modified == modified
            && p.len == len
            && modified.is_some()
        {
            return Ok(Some(p.hash));
        }
        let hash = content_hash(&std::fs::read(&full)?);
        *self.disk_probe.borrow_mut() = Some(DiskProbe {
            path: self.scene_path.clone(),
            modified,
            len,
            hash,
        });
        Ok(Some(hash))
    }

    /// Content hash of the open document's file now (`None`: no file, or
    /// it cannot be read), cheap while the file is unchanged.
    pub fn scene_file_hash(&self) -> Option<u64> {
        self.disk_hash(false).ok().flatten()
    }

    /// Records the open document's file as the editor last saw it, the
    /// reference for [`EditorCore::scene_changed_on_disk`].
    pub(crate) fn remember_scene_on_disk(&mut self) {
        self.scene_hash = self.disk_hash(true).ok().flatten();
        self.reload_undone = None;
    }

    /// Has the user undone a "Reload from disk" of the open document (and
    /// not saved, reloaded or redone it since)? The file still holds the
    /// version the reload took, and saving replaces it with the editor's.
    pub fn save_overwrites_reload(&self) -> bool {
        self.reload_undone.as_deref() == Some(self.scene_path.as_str())
    }

    /// Notes an undo (`undone`) or redo of the step labelled `label`.
    pub(crate) fn note_reload_step(&mut self, label: Option<&str>, undone: bool) {
        if label == Some(RELOAD_LABEL) {
            self.reload_undone = undone.then(|| self.scene_path.clone());
        }
    }

    /// Has the open document's file (the scene, or the prefab open for
    /// editing) been changed on disk by something other than this editor
    /// since it was opened or saved? Only a change of contents counts: a
    /// newer modification time with the same bytes (a `touch`, a checkout of
    /// the same version) is not a change. A deleted file is not one either
    /// (saving recreates it).
    ///
    /// A file the editor never saw (a new scene saved over an existing
    /// file) counts as changed, and so does a recovered document whose file
    /// no longer has the contents the recovered version was based on.
    ///
    /// This is the cheap check for polling (see the module docs): a file
    /// that cannot be read is not reported here; saving checks thoroughly
    /// ([`EditorCore::check_unchanged_on_disk`]).
    pub fn scene_changed_on_disk(&self) -> bool {
        match self.disk_hash(false) {
            Ok(Some(hash)) => self.scene_hash != Some(hash),
            Ok(None) | Err(_) => false,
        }
    }

    /// The check before saving over the open document's file: reads and
    /// hashes the file whatever its time says, and refuses with
    /// [`EditorError::Conflict`] when it changed (or with an I/O error when
    /// it cannot be read, since then nobody knows what saving would
    /// replace).
    pub(crate) fn check_unchanged_on_disk(&self) -> EditorResult<()> {
        match self.disk_hash(true) {
            Ok(None) => Ok(()),
            Ok(Some(hash)) if self.scene_hash == Some(hash) => Ok(()),
            Ok(Some(_)) => Err(self.disk_conflict()),
            Err(e) => Err(EditorError::Io(format!(
                "{}: cannot read the file to check it for outside changes: {e}",
                self.scene_path
            ))),
        }
    }

    /// The open document's name, leading comments and prefab root.
    pub(crate) fn doc_state(&self) -> DocState {
        match &self.prefab_mode {
            Some(mode) => DocState {
                name: self.scene_name.clone(),
                header: mode.header.clone(),
                root: Some(mode.root),
            },
            None => DocState {
                name: self.scene_name.clone(),
                header: self.scene_header.clone(),
                root: None,
            },
        }
    }

    /// Applies a [`DocState`] (from an undo/redo step).
    pub(crate) fn set_doc_state(&mut self, doc: DocState) {
        self.scene_name = doc.name;
        match &mut self.prefab_mode {
            Some(mode) => {
                mode.header = doc.header;
                if let Some(root) = doc.root {
                    mode.root = root;
                }
            }
            None => self.scene_header = doc.header,
        }
    }

    /// Compares the open document (scene, or prefab open for editing) with
    /// its file on disk, entity by entity.
    pub fn disk_diff(&mut self) -> EditorResult<DiskDiff> {
        self.end_edit();
        let path = self.scene_path.clone();
        let text = self
            .assets
            .read_string(&path)
            .map_err(|e| EditorError::Io(format!("{path}: {e}")))?;
        let mut diff = DiskDiff {
            path: path.clone(),
            changed_on_disk: self.scene_changed_on_disk(),
            unsaved: self.dirty,
            overwrites_reloaded: self.save_overwrites_reload(),
            ..DiskDiff::default()
        };
        let (_, mine_text, _) = self.document_text()?;
        diff.text_differs = mine_text != text;
        if self.prefab_mode.is_some() {
            let disk = Prefab::from_ron(&text).map_err(|e| invalid(format!("{path}: {e}")))?;
            let mine = Prefab::from_ron(&mine_text).map_err(|e| invalid(e.to_string()))?;
            compare(&disk.entities, &mine.entities, &mut diff);
            diff.details_differ = disk.header != mine.header;
        } else {
            let disk = SceneFile::from_ron(&text).map_err(|e| invalid(format!("{path}: {e}")))?;
            let mine = SceneFile::from_ron(&mine_text).map_err(|e| invalid(e.to_string()))?;
            compare(&disk.entities, &mine.entities, &mut diff);
            diff.settings_differ = disk.settings != mine.settings;
            diff.details_differ = disk.name != mine.name || disk.header != mine.header;
        }
        Ok(diff)
    }

    /// Replaces the open document with its file on disk as one undoable
    /// step: undo brings the editor's version back. The document is clean
    /// afterwards (it matches the file). Returns the path.
    pub fn reload_from_disk(&mut self) -> EditorResult<String> {
        if self.play.is_some() {
            return Err(EditorError::State(
                "stop play mode before reloading from disk".into(),
            ));
        }
        self.end_edit();
        let path = self.scene_path.clone();
        let doc_before = self.doc_state();
        let (world, settings, doc_after) = if self.prefab_mode.is_some() {
            self.prefabs.invalidate(&path);
            // The waiting scene's instances follow the file when it returns.
            self.note_prefabs_written(std::iter::once(path.as_str()));
            let (world, root, warnings) = self.prefabs.edit_world(&path).map_err(prefab_error)?;
            for w in warnings.into_iter().chain(self.prefabs.take_warnings()) {
                self.log.warn("editor", format!("{path}: {w}"));
            }
            let header = self
                .prefabs
                .load(&path)
                .map(|p| p.header.clone())
                .unwrap_or_default();
            let doc = DocState {
                name: world.name(root),
                header,
                root: Some(root),
            };
            (world, self.settings.clone(), doc)
        } else {
            let text = ember_runtime::core::scene::read_scene_text(self.assets.as_ref(), &path)
                .map_err(|e| EditorError::Io(format!("{path}: {e}")))?;
            let (scene, warnings) = SceneFile::from_ron_with_warnings(&text)
                .map_err(|e| invalid(format!("{path}: {e}")))?;
            let mut world = scene.to_world().map_err(|e| invalid(e.to_string()))?;
            for changed in self.prefabs.changed_paths() {
                self.prefabs.invalidate(&changed);
            }
            for (root, e) in self.prefabs.materialize_instances(&mut world) {
                self.log
                    .warn("editor", format!("{path}: prefab instance {root}: {e}"));
            }
            for w in warnings.into_iter().chain(self.prefabs.take_warnings()) {
                self.log.warn("editor", format!("{path}: {w}"));
            }
            let doc = DocState {
                name: scene.name.clone(),
                header: scene.header.clone(),
                root: None,
            };
            (world, scene.settings, doc)
        };
        // One step for everything the file brings: entities, settings, the
        // name and comments and (for a prefab) its root, which can be
        // another entity now. Undo brings all of the editor's version back.
        let before = Snapshot::capture(&self.world, &self.settings);
        let after = Snapshot::capture(&world, &settings);
        self.world = world;
        self.settings = settings;
        self.set_doc_state(doc_after.clone());
        self.world.update_global_transforms();
        if let Some(change) =
            Change::diff_with_doc(RELOAD_LABEL, &before, &after, doc_before, doc_after)
        {
            self.history.push(change);
        }
        self.history.mark_saved();
        self.sync_dirty();
        self.remember_scene_on_disk();
        self.prune_selection();
        self.refresh_prefab_problems();
        self.refresh_recovery();
        self.log
            .info("editor", format!("reloaded {path} from disk"));
        Ok(path)
    }
}
