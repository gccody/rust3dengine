//! Shared particle effects in the editor: saving an emitter as an effect asset
//! (`*.vfx.ron`), linking entities to one, applying an instance's changes to the
//! asset, reverting overrides, and keeping every linked emitter up to date when the
//! asset changes (on Apply, on undo/redo, or on disk while the editor runs).
//!
//! The data model is [`ember_runtime::core::effect_asset`]: a linked emitter carries
//! every value plus the names of the fields it keeps for itself. The editor
//! maintains that list on every edit (an edit that makes a field differ from the
//! asset makes it an override; setting it back removes the override), so the
//! inspector can show and revert overrides and an asset change reaches exactly the
//! fields nobody customised. Every operation is one undo step, including the asset
//! file it writes.

use std::collections::BTreeMap;
use std::time::SystemTime;

use ember_runtime::core::assets::{AssetSource, FsAssetSource, normalize_path};
use ember_runtime::core::effect_asset::{
    EFFECT_EXT, EffectAsset, effect_name, is_effect_path, refresh_overrides, resolve,
};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{EntityId, ParticleEmitter, Transform, World};

use super::{EditorCore, EditorError, EditorResult, invalid};
use crate::history::{Change, Snapshot};

/// The folder new effect assets are saved in.
pub const EFFECTS_DIR: &str = "effects";

/// One effect asset as last read.
#[derive(Debug)]
struct Cached {
    modified: Option<SystemTime>,
    hash: Option<u64>,
    emitter: Result<ParticleEmitter, String>,
}

/// Effect assets read by the editor, by path. Reading checks the file's contents
/// every time (they are small), so a file restored by undo or written by another
/// program is never served stale; [`EffectCache::changed_paths`] finds the assets
/// that changed on disk since they were read.
#[derive(Debug, Default)]
pub(crate) struct EffectCache {
    docs: BTreeMap<String, Cached>,
}

fn load(assets: &FsAssetSource, path: &str) -> Cached {
    let modified = assets.modified(path);
    match assets.read(path) {
        Ok(bytes) => Cached {
            modified,
            hash: Some(ember_runtime::core::pak::fnv1a64(&bytes)),
            emitter: EffectAsset::parse(&bytes)
                .map(|a| a.emitter)
                .map_err(|e| format!("{path}: {e}")),
        },
        Err(e) => Cached {
            modified,
            hash: None,
            emitter: Err(format!("{path}: {e}")),
        },
    }
}

impl EffectCache {
    /// The emitter of the effect asset at `path`.
    pub(crate) fn get(
        &mut self,
        assets: &FsAssetSource,
        path: &str,
    ) -> Result<ParticleEmitter, String> {
        let hash = assets
            .read(path)
            .ok()
            .map(|b| ember_runtime::core::pak::fnv1a64(&b));
        if let Some(c) = self.docs.get(path)
            && c.hash == hash
            && hash.is_some()
        {
            return c.emitter.clone();
        }
        let c = load(assets, path);
        let out = c.emitter.clone();
        self.docs.insert(path.to_string(), c);
        out
    }

    /// The assets read before whose contents changed since (sorted); they are read
    /// again.
    pub(crate) fn changed_paths(&mut self, assets: &FsAssetSource) -> Vec<String> {
        let mut changed = Vec::new();
        for (path, c) in &mut self.docs {
            let now = assets.modified(path);
            if now == c.modified && c.hash.is_some() == assets.exists(path) {
                continue;
            }
            let fresh = load(assets, path);
            if fresh.hash != c.hash {
                changed.push(path.clone());
            }
            *c = fresh;
        }
        changed
    }
}

/// The linked emitter (`effect` path) of `id`, if any.
fn link_of(world: &World, id: EntityId) -> Option<String> {
    world
        .get::<ParticleEmitter>(id)
        .and_then(|e| e.effect.clone())
}

/// After an edit: linked emitters among the entities that changed between
/// `before` and `after` record what now differs from their asset as overrides, and
/// `after` is patched so the same undo step holds them.
pub(crate) fn sync_touched(
    cache: &mut EffectCache,
    assets: &FsAssetSource,
    world: &mut World,
    before: &Snapshot,
    after: &mut Snapshot,
) {
    for id in super::prefabs::changed_entities(before, after) {
        let Some(path) = link_of(world, id) else {
            continue;
        };
        let Ok(asset) = cache.get(assets, &path) else {
            continue;
        };
        let changed = world
            .get_mut::<ParticleEmitter>(id)
            .is_some_and(|mut e| refresh_overrides(&mut e, &asset));
        if changed && let Ok(rec) = world.record(id) {
            after.records.insert(id, rec);
        }
    }
}

/// Makes every emitter of `world` linked to `path` follow `asset` (keeping its
/// overrides). Returns the emitters that changed, ascending.
pub(crate) fn follow_asset(
    world: &mut World,
    path: &str,
    asset: &ParticleEmitter,
) -> Vec<EntityId> {
    let mut changed = Vec::new();
    for id in world.entities() {
        if link_of(world, id).as_deref() != Some(path) {
            continue;
        }
        if let Some(mut e) = world.get_mut::<ParticleEmitter>(id) {
            let r = resolve(&e, asset);
            if r != *e {
                *e = r;
                changed.push(id);
            }
        }
    }
    changed
}

/// A file-name stem made of the safe characters of `name` (`effect` when none).
fn file_stem(name: &str) -> String {
    let stem: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    let stem = stem.trim_matches('_').to_string();
    if stem.is_empty() {
        "effect".into()
    } else {
        stem
    }
}

/// The effect asset paths of the project, sorted.
pub(crate) fn project_effects(assets: &FsAssetSource) -> Vec<String> {
    let mut out: Vec<String> = assets
        .list()
        .into_iter()
        .filter(|p| is_effect_path(p))
        .collect();
    out.sort();
    out
}

impl EditorCore {
    /// The project's effect assets (`*.vfx.ron`), sorted.
    pub fn effect_assets(&self) -> Vec<String> {
        project_effects(&self.assets)
    }

    /// The emitter settings of the effect asset at `path`.
    ///
    /// # Errors
    /// Invalid path, missing file or unreadable asset.
    pub fn effect_asset(&mut self, path: &str) -> EditorResult<ParticleEmitter> {
        let path = effect_path(path)?;
        self.effects.get(&self.assets, &path).map_err(invalid)
    }

    /// The entities of the active world whose emitters follow the effect at `path`,
    /// ascending.
    pub fn effect_instances(&self, path: &str) -> Vec<EntityId> {
        let world = self.active_world();
        world
            .entities()
            .into_iter()
            .filter(|&id| link_of(world, id).as_deref() == Some(path))
            .collect()
    }

    /// A free path for a new effect asset named after `name`
    /// (`effects/<name>.vfx.ron`, numbered when taken).
    pub fn free_effect_path(&self, name: &str) -> String {
        let stem = file_stem(name);
        let mut n = 1;
        loop {
            let p = if n == 1 {
                format!("{EFFECTS_DIR}/{stem}{EFFECT_EXT}")
            } else {
                format!("{EFFECTS_DIR}/{stem}_{n}{EFFECT_EXT}")
            };
            if !self.assets.exists(&p) {
                return p;
            }
            n += 1;
        }
    }

    /// Saves `id`'s particle emitter as a new effect asset at `path` (default: a free
    /// path named after the entity under `effects/`) and links the emitter to it
    /// (no overrides). The file is part of the undo step. Returns the path.
    ///
    /// # Errors
    /// Play mode, no emitter, a path that is not a free `*.vfx.ron` project path.
    pub fn save_effect_asset(&mut self, id: EntityId, path: Option<&str>) -> EditorResult<String> {
        let emitter = self.emitter_of(id)?;
        let path = match path {
            Some(p) => {
                let p = effect_path(p)?;
                if self.assets.exists(&p) {
                    return Err(invalid(format!(
                        "{p} already exists; pick another name, or use Apply to update it from a linked emitter"
                    )));
                }
                p
            }
            None => self.free_effect_path(&self.world.name(id)),
        };
        let text = EffectAsset::from_emitter(&emitter)
            .to_ron()
            .map_err(|e| invalid(e.to_string()))?;
        let label = format!("Save effect {}", effect_name(&path));
        let p = path.clone();
        self.edit_assets(&label, move |w, _, files| {
            files.write(&p, text.as_bytes())?;
            if let Some(mut e) = w.get_mut::<ParticleEmitter>(id) {
                e.effect = Some(p.clone());
                e.overrides.clear();
            }
            Ok(())
        })?;
        self.log.info(
            "editor",
            format!(
                "saved effect {path}; {} now follows it",
                self.world.name(id)
            ),
        );
        Ok(path)
    }

    /// Makes `id` use the effect asset at `path`: its emitter (added when missing)
    /// takes every setting of the asset and follows it from now on. One undo step.
    ///
    /// # Errors
    /// Missing entity, invalid or unreadable asset.
    pub fn link_effect(&mut self, id: EntityId, path: &str) -> EditorResult<()> {
        if !self.active_world().contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        let path = effect_path(path)?;
        let mut emitter = self.effects.get(&self.assets, &path).map_err(invalid)?;
        emitter.effect = Some(path.clone());
        self.edit(&format!("Use effect {}", effect_name(&path)), |w, _| {
            w.insert(id, emitter).map_err(|e| invalid(e.to_string()))
        })
    }

    /// Creates an entity named after the effect asset at `path`, following it, at
    /// `position` (world space; under `parent` when given). One undo step.
    ///
    /// # Errors
    /// Non-finite position, missing parent, invalid or unreadable asset.
    pub fn create_effect_from_asset(
        &mut self,
        path: &str,
        position: Vec3,
        parent: Option<EntityId>,
    ) -> EditorResult<EntityId> {
        if !position.is_finite() {
            return Err(invalid(format!("position must be finite, got {position}")));
        }
        if let Some(p) = parent
            && !self.active_world().contains(p)
        {
            return Err(invalid(format!("entity {p} does not exist")));
        }
        let path = effect_path(path)?;
        let mut emitter = self.effects.get(&self.assets, &path).map_err(invalid)?;
        emitter.effect = Some(path.clone());
        let name = display_name(effect_name(&path));
        self.edit(&format!("Create {name}"), |w, _| {
            let id = w.spawn_named(&name);
            w.insert(id, Transform::from_translation(position))
                .map_err(|e| invalid(e.to_string()))?;
            w.insert(id, emitter).map_err(|e| invalid(e.to_string()))?;
            if let Some(p) = parent {
                w.set_parent_keep_world(id, Some(p))
                    .map_err(|e| invalid(e.to_string()))?;
            }
            Ok(id)
        })
    }

    /// Stops `id`'s emitter following its effect asset; it keeps its current values.
    /// One undo step.
    ///
    /// # Errors
    /// No emitter, or not linked.
    pub fn unlink_effect(&mut self, id: EntityId) -> EditorResult<()> {
        self.linked_path(id)?;
        self.edit("Unlink effect", |w, _| {
            if let Some(mut e) = w.get_mut::<ParticleEmitter>(id) {
                e.effect = None;
                e.overrides.clear();
            }
            Ok(())
        })
    }

    /// Writes `id`'s emitter (overrides included) to its effect asset, clears its
    /// overrides, and updates every other emitter following the asset (keeping
    /// their own overrides). One undo step with the file. Returns the other
    /// emitters that changed.
    ///
    /// # Errors
    /// Play mode, no emitter, not linked, or the file cannot be written.
    pub fn apply_effect(&mut self, id: EntityId) -> EditorResult<Vec<EntityId>> {
        let path = self.linked_path(id)?;
        let emitter = self.emitter_of(id)?;
        let asset = EffectAsset::from_emitter(&emitter);
        let text = asset.to_ron().map_err(|e| invalid(e.to_string()))?;
        let label = format!("Apply to effect {}", effect_name(&path));
        let p = path.clone();
        let others = self.edit_assets(&label, move |w, _, files| {
            files.write(&p, text.as_bytes())?;
            if let Some(mut e) = w.get_mut::<ParticleEmitter>(id) {
                e.overrides.clear();
            }
            let mut changed = follow_asset(w, &p, &asset.emitter);
            changed.retain(|c| *c != id);
            Ok(changed)
        })?;
        self.log.info(
            "editor",
            format!(
                "applied to {path}: {} other emitter(s) updated",
                others.len()
            ),
        );
        Ok(others)
    }

    /// Gives `id`'s emitter the asset's value back for `field` (every override when
    /// `None`). One undo step.
    ///
    /// # Errors
    /// No emitter, not linked, unreadable asset, or `field` is not overridden.
    pub fn revert_effect(&mut self, id: EntityId, field: Option<&str>) -> EditorResult<()> {
        let path = self.linked_path(id)?;
        let emitter = self.emitter_of(id)?;
        if let Some(f) = field
            && !emitter.overrides.iter().any(|o| o == f)
        {
            return Err(invalid(format!(
                "`{f}` is not overridden on {} (overrides: {})",
                self.active_world().name(id),
                if emitter.overrides.is_empty() {
                    "none".to_string()
                } else {
                    emitter.overrides.join(", ")
                }
            )));
        }
        let asset = self.effects.get(&self.assets, &path).map_err(invalid)?;
        let label = match field {
            Some(f) => format!("Revert {f} to effect"),
            None => "Revert to effect".to_string(),
        };
        self.edit(&label, |w, _| {
            if let Some(mut e) = w.get_mut::<ParticleEmitter>(id) {
                match field {
                    Some(f) => e.overrides.retain(|o| o != f),
                    None => e.overrides.clear(),
                }
                *e = resolve(&e, &asset);
            }
            Ok(())
        })
    }

    /// After opening a scene: linked emitters take the current version of their
    /// assets (changed while the scene was closed). Not an undo step; the scene
    /// is marked unsaved when anything changed. Missing assets are reported and
    /// their emitters keep their values.
    pub(crate) fn refresh_effect_instances(&mut self) {
        let mut paths: Vec<String> = self
            .world
            .entities()
            .into_iter()
            .filter_map(|id| link_of(&self.world, id))
            .collect();
        paths.sort();
        paths.dedup();
        let mut changed = 0;
        for path in paths {
            match self.effects.get(&self.assets, &path) {
                Ok(asset) => changed += follow_asset(&mut self.world, &path, &asset).len(),
                Err(e) => {
                    self.log.warn(
                        "editor",
                        format!("{e}; the emitters using it keep their last settings"),
                    );
                }
            }
        }
        if changed > 0 {
            self.history.mark_unsaved();
            self.sync_dirty();
            self.log.info(
                "editor",
                format!("{changed} particle emitter(s) updated to their changed effect assets"),
            );
        }
    }

    /// Hot reload of effect assets (edit mode): emitters following an asset that
    /// changed on disk take its new settings, as one undo step. Returns the changed
    /// asset paths.
    pub(crate) fn poll_effect_changes(&mut self) -> Vec<String> {
        if self.play.is_some() {
            return Vec::new();
        }
        let changed = self.effects.changed_paths(&self.assets);
        if changed.is_empty() {
            return changed;
        }
        self.end_edit();
        let before = Snapshot::capture(&self.world, &self.settings);
        for path in &changed {
            match self.effects.get(&self.assets, path) {
                Ok(asset) => {
                    follow_asset(&mut self.world, path, &asset);
                }
                Err(e) => {
                    self.log.warn(
                        "editor",
                        format!("{e}; the emitters using it keep their last settings"),
                    );
                }
            }
        }
        let after = Snapshot::capture(&self.world, &self.settings);
        let label = format!("Reload {} (changed on disk)", changed.join(", "));
        if let Some(change) = Change::diff(label, &before, &after) {
            self.history.push(change);
            self.sync_dirty();
            self.log.info(
                "editor",
                format!(
                    "{}: emitters updated (Undo shows their previous settings)",
                    changed.join(", ")
                ),
            );
        }
        changed
    }

    /// A copy of `id`'s particle emitter in the active world.
    fn emitter_of(&self, id: EntityId) -> EditorResult<ParticleEmitter> {
        let world = self.active_world();
        if !world.contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        world
            .get::<ParticleEmitter>(id)
            .map(|e| (*e).clone())
            .ok_or_else(|| invalid(format!("{} has no particle emitter", world.name(id))))
    }

    /// The effect asset `id`'s emitter follows.
    fn linked_path(&self, id: EntityId) -> EditorResult<String> {
        self.emitter_of(id)?.effect.ok_or_else(|| {
            EditorError::State(format!(
                "{}'s particle emitter does not use a shared effect",
                self.active_world().name(id)
            ))
        })
    }
}

/// `path` normalized, required to name an effect asset.
fn effect_path(path: &str) -> EditorResult<String> {
    let p = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
    if !is_effect_path(&p) {
        return Err(invalid(format!(
            "`{p}` is not an effect asset (the name must end in {EFFECT_EXT})"
        )));
    }
    Ok(p)
}

/// `camp_fire` → `Camp Fire`.
fn display_name(stem: &str) -> String {
    let words: Vec<String> = stem
        .split(['_', '-', ' '])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect())
                .unwrap_or_default()
        })
        .collect();
    if words.is_empty() {
        "Effect".into()
    } else {
        words.join(" ")
    }
}

#[cfg(test)]
#[path = "effect_assets_tests.rs"]
mod tests;
