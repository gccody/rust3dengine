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
//! it back. The comparison is by entity, named the way the hierarchy names
//! them, which is what people can act on.

use std::collections::BTreeMap;

use ember_runtime::core::EntityId;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::scene::{EntityRecord, Prefab, SceneFile};
use serde::Serialize;

use super::prefabs::prefab_error;
use super::{EditorCore, EditorError, EditorResult, invalid};
use crate::history::{Change, Snapshot};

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
            ..DiskDiff::default()
        };
        if self.prefab_mode.is_some() {
            let disk = Prefab::from_ron(&text).map_err(|e| invalid(format!("{path}: {e}")))?;
            let (_, mine, _) = self.document_text()?;
            let mine = Prefab::from_ron(&mine).map_err(|e| invalid(e.to_string()))?;
            compare(&disk.entities, &mine.entities, &mut diff);
        } else {
            let disk = SceneFile::from_ron(&text).map_err(|e| invalid(format!("{path}: {e}")))?;
            let mine = self.scene_document();
            compare(&disk.entities, &mine.entities, &mut diff);
            diff.settings_differ = disk.settings != mine.settings;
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
        let (world, settings, root) = if self.prefab_mode.is_some() {
            self.prefabs.invalidate(&path);
            // The waiting scene's instances follow the file when it returns.
            self.note_prefabs_written(std::iter::once(path.as_str()));
            let (world, root, warnings) = self.prefabs.edit_world(&path).map_err(prefab_error)?;
            for w in warnings.into_iter().chain(self.prefabs.take_warnings()) {
                self.log.warn("editor", format!("{path}: {w}"));
            }
            (world, self.settings.clone(), Some(root))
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
            self.scene_name = scene.name.clone();
            self.scene_header = scene.header.clone();
            (world, scene.settings, None)
        };
        if let (Some(mode), Some(root)) = (&mut self.prefab_mode, root)
            && mode.root != root
        {
            // The file's prefab has another root entity: the edited world
            // cannot be diffed against it, so this reload starts over.
            mode.root = root;
            self.history.clear();
        }
        let before = Snapshot::capture(&self.world, &self.settings);
        let after = Snapshot::capture(&world, &settings);
        self.world = world;
        self.settings = settings;
        self.world.update_global_transforms();
        if let Some(change) = Change::diff("Reload from disk", &before, &after) {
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
