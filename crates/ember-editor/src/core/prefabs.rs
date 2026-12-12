//! Prefab workflows of the editor: linked instances (create, instantiate,
//! overrides, apply, revert, unpack, find), prefab edit mode and asset hot
//! reload.
//!
//! The data model and the algorithms live in [`ember_runtime::core::prefab`];
//! this module adds what an editor needs on top: every operation is one undo
//! step, including the prefab files it writes (see [`crate::history`]), and
//! a prefab opened for editing replaces the scene in the viewport while the
//! scene waits, with its own undo history, until the prefab is closed.
//! Saving the prefab propagates the change to the waiting scene's instances
//! as an undoable step of that scene. The viewport camera is part of what
//! waits: closing the prefab returns to the scene exactly as it was framed
//! (opening one frames the prefab, and testers lost their place in the level
//! every time they came back), and a prefab reopened in the same session
//! shows the view it was left with.

use std::collections::BTreeSet;

use ember_runtime::core::assets::{AssetSource, FsAssetSource, normalize_path};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::prefab::{
    OverrideFilter, OverrideInfo, PrefabCache, PrefabMembership, instances_touching, membership_of,
};
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{ComponentKind, EntityId, World};

use super::{
    EditorCore, EditorError, EditorResult, invalid, remove_project_file, write_project_file,
};
use crate::camera::EditorCamera;
use crate::history::{Change, FileChange, History, Snapshot};
use crate::selection::Selection;

/// A prefab opened for editing, and the scene waiting behind it.
#[derive(Debug)]
pub(crate) struct PrefabMode {
    /// The prefab's path.
    pub(crate) path: String,
    /// The prefab's root entity in the edited world.
    pub(crate) root: EntityId,
    /// The prefab file's leading comments.
    pub(crate) header: String,
    /// The scene, as it was when the prefab was opened.
    scene: StashedScene,
    /// Prefabs that changed on disk while the scene was waiting.
    changed: BTreeSet<String>,
}

impl PrefabMode {
    /// Follows a file or folder move (see `EditorCore::follow_move`): the
    /// prefab and the waiting scene keep their documents.
    pub(crate) fn follow_move(&mut self, from: &str, to: &str) {
        if let Some(n) = super::remap_path(&self.path, from, to) {
            self.path = n;
        }
        if let Some(n) = super::remap_path(&self.scene.path, from, to) {
            self.scene.path = n;
        }
    }
}

#[derive(Debug)]
struct StashedScene {
    world: World,
    settings: SceneSettings,
    path: String,
    name: String,
    header: String,
    selection: Selection,
    history: History,
    dirty: bool,
    /// Content hash of the scene file when the editor last saw it.
    hash: Option<u64>,
    /// The viewport camera looking at the scene.
    camera: EditorCamera,
}

/// Records the files an edit writes so that the edit can be undone (and
/// rolled back if it fails).
pub(crate) struct FileRecorder<'a> {
    assets: &'a FsAssetSource,
    changes: Vec<FileChange>,
}

impl<'a> FileRecorder<'a> {
    fn new(assets: &'a FsAssetSource) -> Self {
        Self {
            assets,
            changes: Vec::new(),
        }
    }

    /// Writes a project file now, remembering what it contained before.
    pub(crate) fn write(&mut self, path: &str, bytes: &[u8]) -> EditorResult<()> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        if !self.changes.iter().any(|c| c.path == path) {
            let before = self.assets.read(&path).ok();
            self.changes.push(FileChange {
                path: path.clone(),
                before,
                after: None,
            });
        }
        write_project_file(self.assets, &path, bytes)?;
        if let Some(c) = self.changes.iter_mut().find(|c| c.path == path) {
            c.after = Some(bytes.to_vec());
        }
        Ok(())
    }

    /// Puts every written file back as it was (a failed edit).
    fn roll_back(self) -> Vec<String> {
        let mut paths = Vec::new();
        for c in self.changes.into_iter().rev() {
            let _ = match &c.before {
                Some(b) => write_project_file(self.assets, &c.path, b),
                None => remove_project_file(self.assets, &c.path),
            };
            paths.push(c.path);
        }
        paths
    }
}

pub(crate) fn prefab_error(e: ember_runtime::core::prefab::PrefabError) -> EditorError {
    invalid(e.to_string())
}

/// Syncs the linked instances an edit touched (the entities that differ
/// between `before` and `after`) instead of every instance, and patches
/// `after` with the instance roots whose overrides changed, so the undo
/// step records them.
pub(crate) fn sync_touched(
    prefabs: &mut PrefabCache,
    world: &mut World,
    before: &Snapshot,
    after: &mut Snapshot,
) {
    let changed = changed_entities(before, after);
    if changed.is_empty() {
        return;
    }
    let roots = instances_touching(world, &changed);
    for r in prefabs.sync_roots(world, &roots) {
        if let Ok(rec) = world.record(r) {
            after.records.insert(r, rec);
        }
    }
}

/// The entities whose records differ between two snapshots (added ones
/// included).
pub(crate) fn changed_entities(before: &Snapshot, after: &Snapshot) -> BTreeSet<EntityId> {
    let mut changed: BTreeSet<EntityId> = before
        .records
        .iter()
        .filter(|(id, rec)| after.records.get(id) != Some(rec))
        .map(|(id, _)| *id)
        .collect();
    changed.extend(
        after
            .records
            .keys()
            .filter(|id| !before.records.contains_key(id)),
    );
    changed
}

/// Script fields of one script entry (`{ path, fields }`): the export
/// defaults of `path` filled in where the entry has no value.
fn effective_script_fields(
    entry: &serde_json::Value,
    defaults: &[(String, serde_json::Value)],
) -> serde_json::Map<String, serde_json::Value> {
    let mut out = entry
        .get("fields")
        .and_then(|f| f.as_object())
        .cloned()
        .unwrap_or_default();
    for (name, v) in defaults {
        out.entry(name.clone()).or_insert_with(|| v.clone());
    }
    out
}

/// Makes the script fields of `inst` (an instance's script entry) that
/// have the same value as in `base` (the prefab's entry for the same
/// script) also have the same representation: a value the prefab leaves
/// to the script's default is removed, a default the prefab spells out is
/// spelled out. Diffing then reports no override for a field the user set
/// back to the prefab's value. Returns whether `inst` changed.
pub(crate) fn align_script_entry(
    inst: &mut serde_json::Value,
    base: &serde_json::Value,
    defaults: &[(String, serde_json::Value)],
) -> bool {
    let same_script = inst.get("path").is_some() && inst.get("path") == base.get("path");
    if !same_script {
        return false;
    }
    let inst_eff = effective_script_fields(inst, defaults);
    let base_eff = effective_script_fields(base, defaults);
    let base_fields = base.get("fields").and_then(|f| f.as_object()).cloned();
    let Some(obj) = inst.as_object_mut() else {
        return false;
    };
    let fields = obj
        .entry("fields")
        .or_insert_with(|| serde_json::Value::Object(Default::default()));
    let Some(fields) = fields.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    for (name, v) in &base_eff {
        if inst_eff.get(name) != Some(v) {
            continue;
        }
        match base_fields.as_ref().and_then(|b| b.get(name)) {
            Some(bv) => {
                if fields.get(name) != Some(bv) {
                    fields.insert(name.clone(), bv.clone());
                    changed = true;
                }
            }
            None => changed |= fields.remove(name).is_some(),
        }
    }
    changed
}

/// Renames `root` to `Name (2)`, `Name (3)`, ... if an entity outside the
/// new instance already has its name (members of the instance sharing the
/// root's name do not count). The new name is a root-name override, which
/// applying never writes into the prefab.
fn name_uniquely(world: &mut World, root: EntityId) -> EditorResult<()> {
    let name = world.name(root);
    let own: BTreeSet<EntityId> = std::iter::once(root)
        .chain(world.descendants(root))
        .collect();
    let clash = !name.is_empty()
        && world
            .entities()
            .into_iter()
            .any(|e| !own.contains(&e) && world.name(e) == name);
    if clash {
        let renamed = super::unique_copy_name(world, &name);
        world
            .insert(root, ember_runtime::core::Name(renamed))
            .map_err(|e| invalid(e.to_string()))?;
    }
    Ok(())
}

/// Is `name` the prefab root's own name `base` with a copy number
/// (`Crate (2)`), as placing a second instance names it?
pub fn is_numbered_copy(name: &str, base: &str) -> bool {
    !base.is_empty()
        && name
            .strip_prefix(base)
            .and_then(|rest| rest.strip_prefix(" ("))
            .and_then(|rest| rest.strip_suffix(')'))
            .is_some_and(|n| n.parse::<u32>().is_ok_and(|n| n >= 2))
}

/// Filters out what every placed instance differs in, so a freshly placed
/// instance shows no overrides: where it stands (its root's position and
/// rotation; a root transform the prefab does not have is only a change
/// when it scales) and its root's name (the numbered `Crate (2)` placement
/// gives it, or one the user typed: each instance names itself, as in
/// Unity). As in other engines, "apply/revert all" leave these alone.
pub fn visible_overrides(
    list: Vec<OverrideInfo>,
    root: EntityId,
    world: &World,
) -> Vec<OverrideInfo> {
    use ember_runtime::core::prefab::OverrideKind;
    list.into_iter()
        .filter_map(|mut o| {
            if o.entity != Some(root) {
                return Some(o);
            }
            match o.component.as_deref() {
                // The root's name is the instance's own, like its placement
                // (Unity's default overrides): never listed, never reverted.
                Some("name") => return None,
                Some("transform") => {}
                _ => return Some(o),
            }
            match &mut o.kind {
                // The prefab root has no transform of its own: only a
                // non-unit scale is a real change.
                OverrideKind::Added => world
                    .get::<ember_runtime::core::Transform>(root)
                    .filter(|t| t.scale != Vec3::ONE)
                    .map(|_| OverrideInfo {
                        kind: OverrideKind::Modified {
                            fields: vec!["scale".to_string()],
                        },
                        ..o
                    }),
                OverrideKind::Modified { fields } => {
                    fields.retain(|f| f != "translation" && f != "rotation");
                    (!fields.is_empty()).then_some(o)
                }
                _ => Some(o),
            }
        })
        .collect()
}

impl EditorCore {
    /// The prefab cache (documents, expansions) used by the editor.
    pub fn prefab_cache(&mut self) -> &mut PrefabCache {
        &mut self.prefabs
    }

    /// Moves warnings collected by the prefab cache (stale overrides,
    /// detached members, nested prefab problems) to the editor log.
    pub(crate) fn log_prefab_warnings(&mut self) {
        for w in self.prefabs.take_warnings() {
            self.log.warn("editor", w);
        }
    }

    /// Refuses to move members of linked prefab instances to another
    /// parent (edit mode only): prefab entities keep the place the prefab
    /// gives them, as in Unity. Moving an instance root, or entities an
    /// instance added, is fine, and so is reordering members among their
    /// siblings. A member moved anyway by a raw world edit is detached from
    /// its instance (see [`ember_runtime::core::prefab`]).
    pub(crate) fn check_prefab_structure(
        &self,
        ids: &[EntityId],
        parent: Option<EntityId>,
    ) -> EditorResult<()> {
        if self.play.is_some() {
            return Ok(());
        }
        for &id in ids {
            if !self.world.contains(id) || self.world.parent(id) == parent {
                continue;
            }
            if let Some(m) = membership_of(&self.world, id)
                && !m.is_root
            {
                return Err(invalid(format!(
                    "`{}` (entity {id}) is part of the prefab instance {} of `{}` and keeps the place the prefab gives it; to restructure it, unpack the instance or open the prefab and edit it there",
                    self.world.name(id),
                    m.root,
                    m.path
                )));
            }
        }
        Ok(())
    }

    /// Runs an edit that may write prefab files as one undo step. Only in
    /// edit mode. On error the world and every written file are restored.
    pub(crate) fn edit_assets<T>(
        &mut self,
        label: &str,
        f: impl FnOnce(&mut World, &mut PrefabCache, &mut FileRecorder<'_>) -> EditorResult<T>,
    ) -> EditorResult<T> {
        if self.play.is_some() {
            return Err(EditorError::State(
                "stop play mode before changing prefabs".into(),
            ));
        }
        self.end_edit();
        let before = Snapshot::capture(&self.world, &self.settings);
        let mut files = FileRecorder::new(&self.assets);
        let result = f(&mut self.world, &mut self.prefabs, &mut files);
        match &result {
            Ok(_) => {
                let changes = files.changes;
                self.note_prefabs_written(changes.iter().map(|c| c.path.as_str()));
                self.prefabs.sync_all(&mut self.world);
                self.log_prefab_warnings();
                let after = Snapshot::capture(&self.world, &self.settings);
                if let Some(change) = Change::diff_with_files(label, &before, &after, changes) {
                    self.history.push(change);
                    self.sync_dirty();
                }
            }
            Err(_) => {
                for path in files.roll_back() {
                    self.prefabs.invalidate(&path);
                }
                let after = Snapshot::capture(&self.world, &self.settings);
                if let Some(change) = Change::diff(label, &before, &after) {
                    change.revert(&mut self.world, &mut self.settings);
                }
            }
        }
        self.world.update_global_transforms();
        self.prune_selection();
        self.refresh_prefab_problems();
        result
    }

    /// While a prefab is open for editing, prefabs written by edits (or
    /// restored by undo) are remembered so that the waiting scene's
    /// instances follow them when it comes back.
    pub(crate) fn note_prefabs_written<'p>(&mut self, paths: impl Iterator<Item = &'p str>) {
        if let Some(mode) = &mut self.prefab_mode {
            mode.changed.extend(
                paths
                    .filter(|p| p.ends_with(".prefab.ron"))
                    .map(str::to_string),
            );
        }
    }

    /// Where an entity sits relative to linked prefab instances (in the
    /// active world).
    pub fn prefab_info(&self, id: EntityId) -> Option<PrefabMembership> {
        membership_of(self.active_world(), id)
    }

    /// The instance root of `id` (the entity itself or the instance it is
    /// part of), in edit mode.
    fn instance_root(&self, id: EntityId) -> EditorResult<EntityId> {
        if self.play.is_some() {
            return Err(EditorError::State(
                "prefab overrides are edited outside play mode".into(),
            ));
        }
        if !self.world.contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        membership_of(&self.world, id)
            .map(|m| m.root)
            .ok_or_else(|| {
                invalid(format!(
                    "entity {id} is not part of a linked prefab instance"
                ))
            })
    }

    /// Saves an entity subtree as a new prefab asset. In edit mode the
    /// subtree becomes a linked instance of the new prefab (one undo step
    /// that also restores the file); prefab instances inside it become
    /// nested prefabs. In play mode the file is written without linking.
    /// Refuses to replace an existing file (see
    /// [`EditorCore::create_prefab_with`]).
    pub fn create_prefab(&mut self, id: EntityId, path: &str) -> EditorResult<String> {
        self.create_prefab_with(id, path, false)
    }

    /// Creates a *prefab variant* of the prefab at `base`, saved at `path`:
    /// a prefab whose root is a linked instance of the base (Unity's Prefab
    /// Variant, Godot's inherited scene). The variant starts identical;
    /// what is changed in it is stored as overrides of the base, so later
    /// edits of the base flow into the variant and every instance of it.
    /// The variant's root is named `<base root> Variant`. Without a `path`
    /// it is saved next to the base as `<base>_variant.prefab.ron` (with a
    /// number when that is taken). One undo step (the file is removed again
    /// on undo). Returns the variant's path.
    ///
    /// To make a variant from an instance in the scene (keeping its
    /// overrides), use [`EditorCore::create_prefab`] on the instance root.
    pub fn create_prefab_variant(
        &mut self,
        base: &str,
        path: Option<&str>,
    ) -> EditorResult<String> {
        let base = normalize_path(base).map_err(|e| invalid(e.to_string()))?;
        let path = match path {
            Some(p) => normalize_path(p).map_err(|e| invalid(e.to_string()))?,
            None => {
                let (dir, file) = base.rsplit_once('/').unwrap_or(("", &base));
                let stem = file.strip_suffix(".prefab.ron").unwrap_or(file);
                super::import::free_path(
                    self,
                    dir,
                    &format!("{stem}_variant.prefab.ron"),
                    &BTreeSet::new(),
                )?
            }
        };
        if !base.ends_with(".prefab.ron") || !path.ends_with(".prefab.ron") {
            return Err(invalid("prefab paths must end with .prefab.ron"));
        }
        if base == path {
            return Err(invalid("a variant needs a path of its own"));
        }
        if !self.assets.exists(&base) {
            return Err(EditorError::Io(format!("asset `{base}` not found")));
        }
        if self.assets.exists(&path) {
            return Err(invalid(format!(
                "`{path}` already exists; choose another path"
            )));
        }
        self.prefabs.expand(&base).map_err(prefab_error)?;
        let title = crate::gui::commands::file_title(&base);
        self.edit_assets(
            &format!("Create variant of {title}"),
            |_, prefabs, files| {
                // Built in a scratch world: the scene is untouched.
                let mut scratch = World::new();
                let root = prefabs
                    .instantiate(&mut scratch, &base, None, None, true)
                    .map_err(prefab_error)?;
                let name = scratch.name(root);
                let name = if name.is_empty() { title.clone() } else { name };
                scratch
                    .insert(root, ember_runtime::core::Name(format!("{name} Variant")))
                    .map_err(|e| invalid(e.to_string()))?;
                let created = prefabs
                    .create_prefab(&mut scratch, root, &path)
                    .map_err(prefab_error)?;
                files.write(&path, created.text.as_bytes())?;
                prefabs.store(&path, created.prefab.clone(), &created.text);
                Ok(path.clone())
            },
        )
    }

    /// The prefab a variant derives from: the prefab its root is a linked
    /// instance of, or `None` for a prefab that is not a variant.
    pub fn prefab_base(&mut self, path: &str) -> EditorResult<Option<String>> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        let prefab = self.prefabs.load(&path).map_err(prefab_error)?;
        Ok(prefab
            .entities
            .iter()
            .find(|r| r.id == prefab.root)
            .and_then(|r| r.prefab_instance.as_ref())
            .map(|i| i.path.clone()))
    }

    /// [`EditorCore::create_prefab`]; with `overwrite` an existing file at
    /// `path` is replaced (instances of the old prefab in this scene follow
    /// the new one; other scenes keep their stored keys and overrides,
    /// which may no longer match).
    pub fn create_prefab_with(
        &mut self,
        id: EntityId,
        path: &str,
        overwrite: bool,
    ) -> EditorResult<String> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        if !path.ends_with(".prefab.ron") {
            return Err(invalid("prefab paths must end with .prefab.ron"));
        }
        if !overwrite && self.assets.exists(&path) {
            return Err(invalid(format!(
                "`{path}` already exists; choose another path or confirm that it should be overwritten"
            )));
        }
        if !self.active_world().contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        if self.prefab_mode.as_ref().is_some_and(|m| m.path == path) {
            return Err(invalid(
                "cannot overwrite the prefab that is open for editing",
            ));
        }
        if let Some(play) = &mut self.play {
            let created = self
                .prefabs
                .create_prefab(&mut play.sim.state.world, id, &path)
                .map_err(prefab_error)?;
            write_project_file(&self.assets, &path, created.text.as_bytes())?;
            self.prefabs.invalidate(&path);
            return Ok(path);
        }
        let name = self.world.name(id);
        let (path, warnings) =
            self.edit_assets(&format!("Create prefab {name}"), |w, prefabs, files| {
                let created = prefabs.create_prefab(w, id, &path).map_err(prefab_error)?;
                files.write(&path, created.text.as_bytes())?;
                prefabs.store(&path, created.prefab.clone(), &created.text);
                prefabs
                    .link_created(w, id, &created)
                    .map_err(prefab_error)?;
                // Other instances of a prefab that was overwritten follow it.
                prefabs.rebuild_dependents(w, &path).map_err(prefab_error)?;
                Ok((path.clone(), created.warnings))
            })?;
        for w in warnings {
            self.log.warn("editor", format!("{path}: {w}"));
        }
        self.log.info("editor", format!("created prefab {path}"));
        Ok(path)
    }

    /// Instantiates a prefab asset into the active world: a linked instance
    /// in edit mode (undoable), a plain copy in play mode. `position`
    /// replaces only the root's translation: the prefab's saved rotation and
    /// scale are kept.
    pub fn instantiate_prefab(
        &mut self,
        path: &str,
        parent: Option<EntityId>,
        position: Option<Vec3>,
    ) -> EditorResult<EntityId> {
        self.instantiate_prefab_named(path, parent, position, false)
    }

    /// Instantiates the prefab at `path` with its root at the world
    /// placement `transform`, nested at `nest` (see
    /// [`super::placement::Nest`]) and named uniquely: what the Place bar
    /// does. One undo step (a plain copy in play mode). Returns the root.
    pub fn instantiate_prefab_placed(
        &mut self,
        path: &str,
        transform: ember_runtime::core::Transform,
        nest: super::placement::Nest,
    ) -> EditorResult<EntityId> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        if !(transform.translation.is_finite()
            && transform.rotation.is_finite()
            && transform.scale.is_finite())
        {
            return Err(invalid("the placement must be finite"));
        }
        if !self.assets.exists(&path) {
            return Err(EditorError::Io(format!("asset `{path}` not found")));
        }
        self.check_nest(nest)?;
        let exp = self.prefabs.expand(&path).map_err(prefab_error)?;
        for w in &exp.warnings {
            self.log.warn("editor", format!("{path}: {w}"));
        }
        let place = |w: &mut World, root: EntityId| -> EditorResult<()> {
            name_uniquely(w, root)?;
            super::placement::apply_nest(w, root, nest).map_err(|e| invalid(e.to_string()))
        };
        if let Some(play) = &mut self.play {
            let world = &mut play.sim.state.world;
            let root = self
                .prefabs
                .instantiate(world, &path, None, Some(transform), false)
                .map_err(prefab_error)?;
            place(world, root)?;
            return Ok(root);
        }
        self.edit_assets(&format!("Place {path}"), |w, prefabs, _| {
            let root = prefabs
                .instantiate(w, &path, None, Some(transform), true)
                .map_err(prefab_error)?;
            place(w, root)?;
            Ok(root)
        })
    }

    /// Like [`EditorCore::instantiate_prefab`]; with `unique_name` the
    /// instance is renamed `Name (2)`, `Name (3)`, ... when another entity
    /// already has the prefab root's name (same undo step).
    pub fn instantiate_prefab_named(
        &mut self,
        path: &str,
        parent: Option<EntityId>,
        position: Option<Vec3>,
        unique_name: bool,
    ) -> EditorResult<EntityId> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        if let Some(p) = position
            && !p.is_finite()
        {
            return Err(invalid("position must be finite"));
        }
        if !self.assets.exists(&path) {
            return Err(EditorError::Io(format!("asset `{path}` not found")));
        }
        if let Some(p) = parent
            && !self.active_world().contains(p)
        {
            return Err(invalid(format!("entity {p} does not exist")));
        }
        let exp = self.prefabs.expand(&path).map_err(prefab_error)?;
        let transform = position.map(|p| {
            let mut t = exp
                .root()
                .and_then(|r| r.record.transform)
                .unwrap_or_default();
            t.translation = p;
            t
        });
        for w in &exp.warnings {
            self.log.warn("editor", format!("{path}: {w}"));
        }
        if let Some(play) = &mut self.play {
            let world = &mut play.sim.state.world;
            let root = self
                .prefabs
                .instantiate(world, &path, parent, transform, false)
                .map_err(prefab_error)?;
            if unique_name {
                name_uniquely(world, root)?;
            }
            return Ok(root);
        }
        self.edit_assets(&format!("Instantiate {path}"), |w, prefabs, _| {
            let root = prefabs
                .instantiate(w, &path, parent, transform, true)
                .map_err(prefab_error)?;
            if unique_name {
                name_uniquely(w, root)?;
            }
            Ok(root)
        })
    }

    /// After an edit (`before` → `after`): script fields of prefab-instance
    /// members set back to the prefab's value take the prefab's form (see
    /// [`align_script_entry`]), so they stop counting as overrides. Records
    /// of `after` are updated.
    pub(crate) fn align_instance_scripts(&mut self, before: &Snapshot, after: &mut Snapshot) {
        let kind = ComponentKind::Script;
        for id in changed_entities(before, after) {
            if !self.world.contains(id) || !self.world.has_component(id, kind) {
                continue;
            }
            let Some(m) = membership_of(&self.world, id) else {
                continue;
            };
            let Some(base) = self
                .prefabs
                .expand(&m.path)
                .ok()
                .and_then(|exp| exp.get(&m.key).and_then(|e| e.record.get_json(kind)))
                .and_then(Result::ok)
            else {
                continue;
            };
            let Ok(mut inst) = self.world.get_component_json(id, kind) else {
                continue;
            };
            let defaults = |entry: &serde_json::Value| -> Vec<(String, serde_json::Value)> {
                let Some(path) = entry.get("path").and_then(|p| p.as_str()) else {
                    return Vec::new();
                };
                self.script_exports(path)
                    .into_iter()
                    .filter_map(|e| {
                        let f = ember_runtime::bindings::value_to_field(&e.default)?;
                        Some((e.name, serde_json::to_value(f).ok()?))
                    })
                    .collect()
            };
            let main_defaults = defaults(&inst);
            let mut changed = align_script_entry(&mut inst, &base, &main_defaults);
            let more_base = base.get("more").and_then(|m| m.as_array()).cloned();
            if let (Some(more), Some(more_base)) = (
                inst.get_mut("more").and_then(|m| m.as_array_mut()),
                more_base,
            ) {
                for (e, b) in more.iter_mut().zip(&more_base) {
                    let d = defaults(e);
                    changed |= align_script_entry(e, b, &d);
                }
            }
            if changed
                && self.world.set_component_json(id, kind, inst).is_ok()
                && let Ok(rec) = self.world.record(id)
            {
                after.records.insert(id, rec);
            }
        }
    }

    /// The overrides of the instance `id` belongs to.
    pub fn prefab_overrides(&mut self, id: EntityId) -> EditorResult<Vec<OverrideInfo>> {
        let root = self.instance_root(id)?;
        self.prefabs
            .list_overrides(&mut self.world, root)
            .map_err(prefab_error)
    }

    /// The overrides of the instance `id` belongs to as the user sees them:
    /// without what merely placing the instance changes (see
    /// [`visible_overrides`]). The inspector's count, "Apply all" and the
    /// RPC listing use this.
    pub fn prefab_visible_overrides(&mut self, id: EntityId) -> EditorResult<Vec<OverrideInfo>> {
        let root = self.instance_root(id)?;
        let list = self
            .prefabs
            .list_overrides(&mut self.world, root)
            .map_err(prefab_error)?;
        Ok(visible_overrides(list, root, &self.world))
    }

    /// Writes overrides of the instance `id` belongs to into its prefab (all
    /// of them, those of one prefab entity `key`, and/or of one
    /// `component`) and updates every instance of the prefab in the scene.
    /// One undo step, prefab file included. Returns the number applied.
    pub fn apply_prefab_overrides(
        &mut self,
        id: EntityId,
        key: Option<&str>,
        component: Option<ComponentKind>,
    ) -> EditorResult<usize> {
        self.apply_prefab_field(id, key, component, None)
    }

    /// [`EditorCore::apply_prefab_overrides`] narrowed to one overridden
    /// `field` of the component (an override path such as `range` or
    /// `fields/speed`, see [`OverrideFilter::field`]) when given.
    pub fn apply_prefab_field(
        &mut self,
        id: EntityId,
        key: Option<&str>,
        component: Option<ComponentKind>,
        field: Option<&str>,
    ) -> EditorResult<usize> {
        let root = self.instance_root(id)?;
        let filter = OverrideFilter {
            key: key.map(str::to_string),
            component,
            field: field.map(str::to_string),
        };
        if self
            .prefab_mode
            .as_ref()
            .zip(membership_of(&self.world, root))
            .is_some_and(|(m, i)| m.path == i.path)
        {
            return Err(invalid(
                "cannot apply to the prefab that is open for editing",
            ));
        }
        let (count, path, warnings) =
            self.edit_assets("Apply prefab overrides", |w, prefabs, files| {
                let applied = prefabs
                    .apply_to_prefab(w, root, &filter)
                    .map_err(prefab_error)?;
                files.write(&applied.path, applied.text.as_bytes())?;
                prefabs
                    .finish_apply(w, root, &applied)
                    .map_err(prefab_error)?;
                Ok((applied.applied, applied.path, applied.warnings))
            })?;
        for w in warnings {
            self.log.warn("editor", format!("{path}: {w}"));
        }
        self.log
            .info("editor", format!("applied {count} override(s) to {path}"));
        Ok(count)
    }

    /// Reverts overrides of the instance `id` belongs to (same selection as
    /// [`EditorCore::apply_prefab_overrides`]). Undoable. Returns the number
    /// reverted.
    pub fn revert_prefab_overrides(
        &mut self,
        id: EntityId,
        key: Option<&str>,
        component: Option<ComponentKind>,
    ) -> EditorResult<usize> {
        self.revert_prefab_field(id, key, component, None)
    }

    /// [`EditorCore::revert_prefab_overrides`] narrowed to one overridden
    /// `field` when given (see [`EditorCore::apply_prefab_field`]).
    pub fn revert_prefab_field(
        &mut self,
        id: EntityId,
        key: Option<&str>,
        component: Option<ComponentKind>,
        field: Option<&str>,
    ) -> EditorResult<usize> {
        let root = self.instance_root(id)?;
        let filter = OverrideFilter {
            key: key.map(str::to_string),
            component,
            field: field.map(str::to_string),
        };
        // The root's name belongs to the instance, like its placement (as
        // in Unity): reverting keeps it unless the name itself is reverted.
        let keep_name = component != Some(ComponentKind::Name);
        self.edit_assets("Revert prefab overrides", |w, prefabs, _| {
            let name = w
                .get::<ember_runtime::core::Name>(root)
                .map(|n| ember_runtime::core::Name(n.0.clone()));
            let n = prefabs.revert(w, root, &filter).map_err(prefab_error)?;
            if keep_name && let Some(name) = name {
                w.insert(root, name).map_err(|e| invalid(e.to_string()))?;
                prefabs.sync_instance(w, root).map_err(prefab_error)?;
            }
            Ok(n)
        })
    }

    /// Points the instance `id` belongs to at another prefab file (e.g. a
    /// prefab that was renamed or moved outside the editor while the scene
    /// referenced the old path) and rebuilds it; overrides carry over by
    /// key. Undoable. Returns the instance root.
    pub fn relink_prefab(&mut self, id: EntityId, path: &str) -> EditorResult<EntityId> {
        let root = self.instance_root(id)?;
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        if !path.ends_with(".prefab.ron") {
            return Err(invalid("prefab paths must end with .prefab.ron"));
        }
        let warnings = self.edit_assets("Relink prefab", |w, prefabs, _| {
            prefabs.relink(w, root, &path).map_err(prefab_error)
        })?;
        for w in warnings {
            self.log.warn("editor", format!("{path}: {w}"));
        }
        self.log
            .info("editor", format!("instance {root} now links to {path}"));
        Ok(root)
    }

    /// Breaks the link of the instance rooted at `id`. Unless `completely`,
    /// prefabs nested in it stay linked instances of their own prefab.
    /// Undoable. Returns the remaining nested instance roots.
    pub fn unpack_prefab(&mut self, id: EntityId, completely: bool) -> EditorResult<Vec<EntityId>> {
        let root = self.instance_root(id)?;
        if root != id {
            return Err(invalid(format!(
                "entity {id} is inside the instance {root}; unpack the instance root"
            )));
        }
        self.edit_assets("Unpack prefab", |w, prefabs, _| {
            prefabs.unpack(w, root, completely).map_err(prefab_error)
        })
    }

    /// Locks (`true`) or unlocks the children of the instance `id` belongs
    /// to: Godot's Editable Children turned off or on (see
    /// [`ember_runtime::core::PrefabInstance::children_locked`]). A locked
    /// instance is picked and listed as one piece; selected parts of it
    /// give way to its root. Undoable; never an override.
    pub fn set_prefab_children_locked(&mut self, id: EntityId, locked: bool) -> EditorResult<()> {
        let root = self.instance_root(id)?;
        let Some(mut inst) = self
            .world
            .get::<ember_runtime::core::PrefabInstance>(root)
            .map(|i| (*i).clone())
        else {
            return Err(invalid(format!("entity {root} is not an instance root")));
        };
        if inst.children_locked == locked {
            return Ok(());
        }
        inst.children_locked = locked;
        let label = if locked {
            "Lock Prefab Children"
        } else {
            "Editable Children"
        };
        self.edit(label, |w, _| {
            w.insert(root, inst).map_err(|e| invalid(e.to_string()))
        })?;
        if locked {
            let world = &self.world;
            let ids: Vec<EntityId> = self
                .selection
                .ids()
                .iter()
                .map(|&e| ember_runtime::core::prefab::locked_owner(world, e).unwrap_or(e))
                .collect();
            if ids.as_slice() != self.selection.ids() {
                let mut seen = BTreeSet::new();
                let ids: Vec<EntityId> = ids.into_iter().filter(|e| seen.insert(*e)).collect();
                self.selection.set_many(ids);
            }
        }
        Ok(())
    }

    /// Instance roots in the edited world that use the prefab at `path`,
    /// directly (`true`) or through nested prefabs (`false`).
    pub fn prefab_instances(&mut self, path: &str) -> EditorResult<Vec<(EntityId, bool)>> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        let roots = self.prefabs.instances_depending_on(&self.world, &path);
        Ok(roots
            .into_iter()
            .map(|r| {
                let direct = self
                    .world
                    .get::<ember_runtime::core::PrefabInstance>(r)
                    .is_some_and(|i| i.path == path);
                (r, direct)
            })
            .collect())
    }

    // ------------------------------------------------------------ prefab mode

    /// The open document as it would be saved, for autosave: `(path, text,
    /// hash of the file it is based on)`. The prefab open for editing, or
    /// the scene. Nothing is logged (autosave runs often).
    pub(crate) fn document_text(&mut self) -> EditorResult<(String, String, Option<u64>)> {
        if let Some(mode) = &self.prefab_mode {
            let (_, text) = self
                .prefabs
                .document_from_edit_world(&mut self.world, &mode.path, mode.root, &mode.header)
                .map_err(prefab_error)?;
            return Ok((mode.path.clone(), text, self.scene_hash));
        }
        self.prefabs.sync_all(&mut self.world);
        let (records, _) = self.prefabs.document_records(&self.world, None);
        let mut scene =
            SceneFile::from_records(self.scene_name.clone(), self.settings.clone(), records);
        scene.header = self.scene_header.clone();
        let text = scene.to_ron().map_err(|e| invalid(e.to_string()))?;
        Ok((self.scene_path.clone(), text, self.scene_hash))
    }

    /// Identifies the state of the documents autosave copies (the open
    /// document and the scene waiting behind a prefab): it changes with
    /// every edit, undo, redo, save and reload (see
    /// [`History::revision`]), so an autosave that finds it unchanged
    /// reuses the copies it made last time instead of serializing again.
    pub(crate) fn document_key(&self) -> u64 {
        let mut b = Vec::new();
        let mut put = |bytes: &[u8]| {
            b.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            b.extend_from_slice(bytes);
        };
        put(&self.history.revision().to_le_bytes());
        put(&[u8::from(self.dirty)]);
        put(self.scene_path.as_bytes());
        put(self.scene_name.as_bytes());
        put(self.scene_header.as_bytes());
        put(&self.scene_hash.unwrap_or(0).to_le_bytes());
        if let Some(mode) = &self.prefab_mode {
            put(mode.path.as_bytes());
            put(&mode.root.0.to_le_bytes());
            put(mode.header.as_bytes());
            let s = &mode.scene;
            put(s.path.as_bytes());
            put(&s.history.revision().to_le_bytes());
            put(&[u8::from(s.dirty)]);
            put(&s.hash.unwrap_or(0).to_le_bytes());
        }
        super::content_hash(&b)
    }

    /// The path of the scene waiting behind a prefab open for editing.
    pub(crate) fn waiting_scene_path(&self) -> Option<String> {
        self.prefab_mode.as_ref().map(|m| m.scene.path.clone())
    }

    /// An asset moved from `from` to `to` while a prefab is open for
    /// editing (a rename, or undoing one): the waiting scene's references
    /// follow in memory, and in its file (`pairs` are the quoted spellings
    /// to replace, see `rewrite_references_on_disk`). When the file held
    /// the version the scene was based on, the scene now is based on the
    /// rewritten file, so the rewrite is not taken for an outside change
    /// and a clean scene stays clean. Returns the file's path if it was
    /// rewritten.
    pub(crate) fn waiting_scene_follows_rename(
        &mut self,
        from: &str,
        to: &str,
        pairs: &[(String, String)],
    ) -> Option<String> {
        let mode = self.prefab_mode.as_mut()?;
        let stash = &mut mode.scene;
        let in_memory =
            super::remap_world_references(&mut stash.world, &mut stash.settings, from, to);
        let mut written = None;
        let mut failed = false;
        if let Ok(bytes) = self.assets.read(&stash.path) {
            let based_on_it = stash.hash == Some(super::content_hash(&bytes));
            if let Some(new) = std::str::from_utf8(&bytes)
                .ok()
                .and_then(|t| super::replace_references(t, pairs))
            {
                match write_project_file(&self.assets, &stash.path, new.as_bytes()) {
                    Ok(()) => {
                        if based_on_it {
                            stash.hash = Some(super::content_hash(new.as_bytes()));
                        }
                        written = Some(stash.path.clone());
                    }
                    Err(e) => {
                        failed = true;
                        self.log.warn(
                            "editor",
                            format!("could not update references in {}: {e}", stash.path),
                        );
                    }
                }
            }
        }
        if in_memory && failed {
            // The file keeps the old path: only saving the scene fixes it.
            stash.dirty = true;
            stash.history.mark_unsaved();
        }
        written
    }

    /// The scene waiting behind a prefab open for editing, if it has
    /// unsaved changes, as [`EditorCore::document_text`] gives it.
    pub(crate) fn waiting_scene_text(
        &mut self,
    ) -> EditorResult<Option<(String, String, Option<u64>)>> {
        let Some(mode) = &mut self.prefab_mode else {
            return Ok(None);
        };
        let stash = &mut mode.scene;
        if !stash.dirty {
            return Ok(None);
        }
        self.prefabs.sync_all(&mut stash.world);
        let (records, _) = self.prefabs.document_records(&stash.world, None);
        let mut scene =
            SceneFile::from_records(stash.name.clone(), stash.settings.clone(), records);
        scene.header = stash.header.clone();
        let text = scene.to_ron().map_err(|e| invalid(e.to_string()))?;
        Ok(Some((stash.path.clone(), text, stash.hash)))
    }

    /// The prefab open for editing, if any.
    pub fn prefab_mode(&self) -> Option<&str> {
        self.prefab_mode.as_ref().map(|m| m.path.as_str())
    }

    /// Documents with unsaved changes: the edited scene or prefab, and the
    /// scene waiting behind a prefab open for editing.
    pub fn unsaved_documents(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.dirty {
            out.push(self.scene_path.clone());
        }
        if let Some(m) = &self.prefab_mode
            && m.scene.dirty
        {
            out.push(m.scene.path.clone());
        }
        out
    }

    /// `true` if any document has unsaved changes (see
    /// [`EditorCore::unsaved_documents`]).
    pub fn has_unsaved_changes(&self) -> bool {
        self.dirty || self.prefab_mode.as_ref().is_some_and(|m| m.scene.dirty)
    }

    /// Saves everything: a prefab open for editing (which is then closed)
    /// and the scene. Returns the saved paths.
    pub fn save_all(&mut self) -> EditorResult<Vec<String>> {
        let mut saved = Vec::new();
        if self.prefab_mode.is_some() {
            saved.push(self.save_prefab()?);
            self.close_prefab(false)?;
        }
        saved.push(self.save_scene(None)?);
        Ok(saved)
    }

    /// Opens a prefab for editing: the scene waits (with its selection and
    /// undo history) and the prefab becomes the edited document, with
    /// prefabs nested in it as linked instances. `scene.save` (or
    /// [`EditorCore::save_prefab`]) writes the prefab and updates the
    /// scene's instances; [`EditorCore::close_prefab`] returns to the scene.
    /// Returns the prefab's root entity.
    pub fn open_prefab(&mut self, path: &str) -> EditorResult<EntityId> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        if self.play.is_some() {
            return Err(EditorError::State(
                "stop play mode before editing a prefab".into(),
            ));
        }
        if let Some(m) = &self.prefab_mode {
            if m.path == path {
                return Ok(m.root);
            }
            if self.dirty {
                return Err(EditorError::State(format!(
                    "save or close `{}` before opening another prefab",
                    m.path
                )));
            }
            self.close_prefab(false)?;
        }
        self.end_edit();
        let (mut world, root, warnings) = self.prefabs.edit_world(&path).map_err(prefab_error)?;
        let repaired = super::blockout::repair_pieces(&mut world);
        let header = self
            .prefabs
            .load(&path)
            .map(|p| p.header.clone())
            .unwrap_or_default();
        for w in warnings
            .into_iter()
            .chain(self.prefabs.take_warnings())
            .chain(repaired)
        {
            self.log.warn("editor", format!("{path}: {w}"));
        }
        // Instances in the scene record their overrides before it waits.
        self.prefabs.sync_all(&mut self.world);
        let name = world.name(root);
        self.reset_lod_previews();
        let scene = StashedScene {
            world: std::mem::replace(&mut self.world, world),
            settings: self.settings.clone(),
            path: std::mem::replace(&mut self.scene_path, path.clone()),
            name: std::mem::replace(&mut self.scene_name, name),
            header: std::mem::take(&mut self.scene_header),
            selection: std::mem::take(&mut self.selection),
            history: std::mem::replace(&mut self.history, History::new(256)),
            dirty: std::mem::replace(&mut self.dirty, false),
            hash: self.scene_hash.take(),
            camera: self.editor_camera,
        };
        if let Some(view) = self.prefab_views.get(&path) {
            self.editor_camera = *view;
        }
        self.selection.set(Some(root));
        self.prefab_mode = Some(PrefabMode {
            path: path.clone(),
            root,
            header,
            scene,
            changed: BTreeSet::new(),
        });
        // The prefab file is the open document now: a change on disk while
        // it is edited is noticed like a scene's.
        self.remember_scene_on_disk();
        self.refresh_prefab_problems();
        self.log.info("editor", format!("editing prefab {path}"));
        Ok(root)
    }

    /// Was `path` open for editing earlier in this session (reopening it
    /// shows the view it was left with instead of framing it)?
    pub fn has_prefab_view(&self, path: &str) -> bool {
        normalize_path(path).is_ok_and(|p| self.prefab_views.contains_key(&p))
    }

    /// Saves the prefab open for editing and updates the instances of the
    /// waiting scene (an undoable step of the scene that also restores the
    /// prefab file). Returns the prefab path. Refuses with
    /// [`EditorError::Conflict`] when the prefab file changed on disk since
    /// it was opened (see [`EditorCore::save_prefab_with`]).
    pub fn save_prefab(&mut self) -> EditorResult<String> {
        self.save_prefab_with(false)
    }

    /// [`EditorCore::save_prefab`]; with `overwrite` a prefab file that
    /// changed on disk meanwhile is replaced by the edited version.
    pub fn save_prefab_with(&mut self, overwrite: bool) -> EditorResult<String> {
        self.end_edit();
        if self.prefab_mode.is_none() {
            return Err(EditorError::State("no prefab is open for editing".into()));
        }
        if !overwrite {
            self.check_unchanged_on_disk()?;
        }
        let Some(mode) = &mut self.prefab_mode else {
            return Err(EditorError::State("no prefab is open for editing".into()));
        };
        let path = mode.path.clone();
        let (prefab, text) = self
            .prefabs
            .document_from_edit_world(&mut self.world, &path, mode.root, &mode.header)
            .map_err(prefab_error)?;
        let stash = &mut mode.scene;
        // The scene's instances record their overrides against the old
        // prefab, then follow the new one.
        self.prefabs.sync_all(&mut stash.world);
        let before = Snapshot::capture(&stash.world, &stash.settings);
        let old = self.assets.read(&path).ok();
        write_project_file(&self.assets, &path, text.as_bytes())?;
        self.prefabs.store(&path, prefab, &text);
        let _ = self.prefabs.rebuild_dependents(&mut stash.world, &path);
        self.prefabs.sync_all(&mut stash.world);
        let after = Snapshot::capture(&stash.world, &stash.settings);
        for w in self.prefabs.take_warnings() {
            self.log.warn("editor", w);
        }
        let file = FileChange {
            path: path.clone(),
            before: old,
            after: Some(text.into_bytes()),
        };
        if let Some(change) =
            Change::diff_with_files(format!("Edit prefab {path}"), &before, &after, vec![file])
        {
            // The scene stores instances as their root and overrides, so
            // following the prefab does not change what it saves.
            stash.history.push(change.non_document());
        }
        self.history.mark_saved();
        self.sync_dirty();
        self.remember_scene_on_disk();
        self.refresh_recovery();
        self.log.info("editor", format!("saved prefab {path}"));
        Ok(path)
    }

    /// Leaves prefab edit mode (saving first if `save`; unsaved changes are
    /// discarded otherwise) and returns to the scene.
    pub fn close_prefab(&mut self, save: bool) -> EditorResult<()> {
        if self.prefab_mode.is_none() {
            return Err(EditorError::State("no prefab is open for editing".into()));
        }
        if save {
            self.save_prefab()?;
        }
        let Some(mode) = self.prefab_mode.take() else {
            return Ok(());
        };
        let s = mode.scene;
        self.prefab_views
            .insert(mode.path.clone(), self.editor_camera);
        self.editor_camera = s.camera;
        self.reset_lod_previews();
        self.world = s.world;
        self.settings = s.settings;
        self.scene_path = s.path;
        self.scene_name = s.name;
        self.scene_header = s.header;
        self.selection = s.selection;
        self.history = s.history;
        self.dirty = s.dirty;
        self.scene_hash = s.hash;
        self.pending = None;
        // Prefabs that changed while the scene waited (on disk, or written by
        // edits inside the prefab): its instances follow. Their overrides
        // were recorded when the prefab was opened. The update is a step of
        // the scene's history, so the earlier steps stay undoable.
        if !mode.changed.is_empty() {
            let paths = mode.changed.iter().cloned().collect::<Vec<_>>().join(", ");
            self.push_prefab_reload(&mode.changed, format!("Update instances of {paths}"));
        }
        self.prune_selection();
        self.refresh_prefab_problems();
        self.log
            .info("editor", format!("closed prefab {}", mode.path));
        Ok(())
    }

    // ------------------------------------------------------------ hot reload

    /// Hot reload: notices changed asset files and reloads them. Prefabs
    /// that changed on disk update their instances in the edited world as
    /// one undo step (see [`EditorCore::push_prefab_reload`]), and so do
    /// particle emitters following a changed effect asset; in play mode
    /// the running game reloads its scripts, sounds, models and prefabs.
    /// Textures and models shown in the viewport reload in the renderer by
    /// themselves, and the snapping geometry forgets changed models.
    /// Returns the changed paths.
    pub fn poll_asset_changes(&mut self) -> Vec<String> {
        self.level.refresh();
        if let Some(play) = &mut self.play {
            let changed = play.sim.poll_asset_changes();
            self.pump_play_log();
            return changed;
        }
        let effects = self.poll_effect_changes();
        let changed = self.prefabs.changed_paths();
        if changed.is_empty() {
            return effects;
        }
        // Overrides are recorded against the old versions first.
        self.prefabs.sync_all(&mut self.world);
        if let Some(mode) = &mut self.prefab_mode {
            mode.changed.extend(changed.iter().cloned());
        }
        for p in &changed {
            self.prefabs.invalidate(p);
        }
        self.end_edit();
        let set: BTreeSet<String> = changed.iter().cloned().collect();
        self.push_prefab_reload(
            &set,
            format!("Reload {} (changed on disk)", changed.join(", ")),
        );
        for p in &changed {
            if self.assets.exists(p) {
                self.log.info("editor", format!("reloaded {p}"));
            } else {
                self.log.warn(
                    "editor",
                    format!("{p} is missing (moved or deleted outside the editor); its instances keep their last version until you relink or unpack them"),
                );
            }
        }
        self.log_prefab_warnings();
        self.prune_selection();
        self.refresh_prefab_problems();
        let mut changed = changed;
        changed.extend(effects);
        changed
    }

    /// Rebuilds the edited world's instances of the prefabs `paths` (whose
    /// documents changed) and records the result as one undo step labelled
    /// `label`, instead of clearing the history: earlier steps stay
    /// undoable. The step never touches the prefab files (another program
    /// may own them). Undoing it shows the instances as they were, on top
    /// of the prefab's current version: what differs from that version
    /// becomes overrides of the instances (see
    /// [`EditorCore::rebase_stale_instances`]), so what the editor shows
    /// is what saving stores and reopening shows. Redo returns to the
    /// file's version.
    pub(crate) fn push_prefab_reload(&mut self, paths: &BTreeSet<String>, label: String) {
        let before = Snapshot::capture(&self.world, &self.settings);
        for path in paths {
            let _ = self.prefabs.rebuild_dependents(&mut self.world, path);
        }
        self.prefabs.sync_all(&mut self.world);
        let after = Snapshot::capture(&self.world, &self.settings);
        if let Some(change) = Change::diff(label, &before, &after) {
            let label = change.label.clone();
            // Instances are saved as their root and overrides: following
            // the prefab does not change the scene file.
            self.history.push(change.non_document());
            self.log.info(
                "editor",
                format!("{label}: instances updated (Undo shows their previous version)"),
            );
        }
    }

    /// After undo/redo: instances restored as built from a version of
    /// their prefab other than the current one get the current version as
    /// their baseline, with what they show recorded as overrides. Returns
    /// whether any instance was rebased.
    pub(crate) fn rebase_stale_instances(&mut self) -> bool {
        let stale = self.prefabs.stale_instances(&self.world);
        if stale.is_empty() {
            return false;
        }
        self.prefabs.rebase_instances(&mut self.world, &stale);
        self.log_prefab_warnings();
        true
    }

    /// Writes a project file for an automation client. Writing a prefab
    /// used in the edited world updates its instances as one undoable step
    /// (the file included); any other file is written as is.
    pub fn write_asset(&mut self, path: &str, bytes: &[u8]) -> EditorResult<()> {
        let normalized = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        let used = normalized.ends_with(".prefab.ron")
            && self.play.is_none()
            && !self
                .prefabs
                .instances_depending_on(&self.world, &normalized)
                .is_empty();
        if !used {
            self.write_asset_bytes(&normalized, bytes)?;
            self.prefabs.invalidate(&normalized);
            return Ok(());
        }
        self.edit_assets(&format!("Edit prefab {normalized}"), |w, prefabs, files| {
            prefabs.sync_all(w);
            files.write(&normalized, bytes)?;
            prefabs.invalidate(&normalized);
            prefabs
                .rebuild_dependents(w, &normalized)
                .map_err(prefab_error)?;
            Ok(())
        })
    }
}
