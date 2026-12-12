//! Editor side of the lighting features: baking irradiance volumes and editing the
//! scene's volumetric fog and screen-space reflections.
//!
//! A bake needs the GPU, which lives in the hosts (the GUI viewport's renderer, the
//! headless loop's screenshot renderer), not in the editor model. So a bake is a queue
//! here: [`EditorCore::bake_irradiance_volumes`] queues volume entities, and the host's
//! frame loop runs [`crate::lighting_bake::drive`] every frame, which takes the next
//! entity, advances the renderer's bake by a few probes and reports back. The status
//! (queued, running with progress, finished, failed, cancelled) is what the inspector's
//! progress bar and `lighting.bake_status` show.
//!
//! **Where a bake goes.** Finished probes are always written to the volume's own file
//! next to the scene, `scenes/level.<entity>.irradiance`
//! ([`lighting::default_irradiance_path`]; with a lighting scenario active,
//! `scenes/level.<scenario>.<entity>.irradiance`, [`lighting::scenario_irradiance_path`],
//! so every scenario keeps a bake of its own), never to whatever `data` path the volume
//! carries: a duplicated or pasted volume, a prefab instance or a scene saved under
//! another name carries the `data` of the volume it came from, and baking it must not
//! overwrite that volume's light. The write and the repointed `data` are one undo step
//! that records the file's previous contents, so undoing a re-bake brings the previous
//! bake back (written only while the file still holds this bake, like every file the
//! history restores).
//!
//! **Surfaces.** A bake of a dynamic volume also brings back what every probe sees (its
//! surface captures, tens of megabytes on a large level), saved next to the volume file
//! ([`lighting::irradiance_surfaces_path`]) so the volume relights as soon as the game
//! loads it. That file stays out of the undo history (too large to keep copies of): it
//! records the fingerprint of the volume file it belongs to, so after an undo the game
//! sees it belongs to another bake and captures the probes itself. A bake without
//! surfaces (a static volume) deletes the file of an earlier one.
//!
//! **When a bake stops.** Bakes capture the edit-mode world: they are refused while
//! playing and cancelled when play starts (the game runs on a copy of the scene that
//! must not receive the result). Loading another scene cancels a bake (its entity ids
//! would point into the wrong world), and deleting, deactivating or removing the
//! component of the volume being baked fails it at the next frame.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use ember_runtime::core::assets::{AssetSource, normalize_path};
use ember_runtime::core::lighting::{
    self, GiUpdate, IRRADIANCE_EXTENSION, IrradianceVolume, ScreenSpaceGiSettings,
    ScreenSpaceReflectionSettings, VolumetricFogSettings,
};
use ember_runtime::core::{EntityId, World};
use ember_runtime::renderer::{BakeProgress, IrradianceSurfaceData, IrradianceVolumeData};
use serde::Serialize;

use super::{EditorCore, EditorResult, invalid};
use crate::history::{Change, FileChange, Snapshot};

/// Where an irradiance bake stands.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum BakeState {
    /// Nothing baked yet in this session.
    #[default]
    Idle,
    /// Waiting for a renderer to pick the bake up (the next frame).
    Queued {
        /// The volume entity.
        entity: EntityId,
    },
    /// Capturing probes.
    Running {
        /// The volume entity.
        entity: EntityId,
        /// Probe captures done.
        done: u32,
        /// Probe captures of the whole bake.
        total: u32,
    },
    /// The last bake finished and was saved.
    Finished {
        /// The volume entity.
        entity: EntityId,
        /// The `.irradiance` file written.
        path: String,
    },
    /// The last bake failed.
    Failed {
        /// The volume entity.
        entity: EntityId,
        /// Why.
        message: String,
    },
    /// The last bake was cancelled.
    Cancelled {
        /// The volume entity.
        entity: EntityId,
    },
}

impl BakeState {
    /// Whether a bake is queued or running.
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Queued { .. } | Self::Running { .. })
    }

    /// Fraction done of a running bake (`None` otherwise).
    #[must_use]
    pub fn fraction(&self) -> Option<f32> {
        match self {
            Self::Running { done, total, .. } => Some(if *total == 0 {
                1.0
            } else {
                *done as f32 / *total as f32
            }),
            Self::Queued { .. } => Some(0.0),
            _ => None,
        }
    }
}

/// The editor's irradiance bake queue (see the module docs).
#[derive(Debug, Default)]
pub struct LightBake {
    state: BakeState,
    /// Volumes waiting after the current one.
    queue: VecDeque<EntityId>,
    /// The world the queued bakes belong to (see [`World::generation`]).
    world_generation: u64,
    /// A cancel the renderer has not seen yet.
    cancel: bool,
    /// When the current volume's captures started (for [`EditorCore::irradiance_bake_eta`]).
    started: Option<Instant>,
}

/// What a host's bake driver should do this frame (see [`EditorCore::bake_step`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BakeStep {
    /// Nothing to bake.
    Idle,
    /// Stop the renderer's bake (cancelled, or its scene is gone).
    Cancel,
    /// Start baking this volume entity.
    Start(EntityId),
    /// Keep stepping the running bake of this entity.
    Continue(EntityId),
}

impl EditorCore {
    /// Queues irradiance bakes: of `id`, or of every active volume of the scene when
    /// `None` (in entity order). Replaces a queue in progress. Returns the queued entities.
    pub fn bake_irradiance_volumes(&mut self, id: Option<EntityId>) -> EditorResult<Vec<EntityId>> {
        if self.play.is_some() {
            return Err(invalid("stop play mode before baking lighting"));
        }
        let ids = match id {
            Some(id) => {
                check_volume(&self.world, id)?;
                vec![id]
            }
            None => {
                let ids = active_volumes(&self.world);
                if ids.is_empty() {
                    return Err(invalid("the scene has no active irradiance volume to bake"));
                }
                ids
            }
        };
        if self.light_bake.state.is_active() {
            self.light_bake.cancel = true;
        }
        self.light_bake.queue = ids.iter().copied().collect();
        self.light_bake.world_generation = self.world.generation();
        self.light_bake.started = None;
        let first = self.light_bake.queue[0];
        self.light_bake.state = BakeState::Queued { entity: first };
        self.log.info("lighting", bake_count_text(ids.len()));
        Ok(ids)
    }

    /// Estimated time left of the running volume's bake, from the captures so far (`None`
    /// before the first ones finished).
    pub fn irradiance_bake_eta(&self) -> Option<Duration> {
        let BakeState::Running { done, total, .. } = self.light_bake.state else {
            return None;
        };
        let started = self.light_bake.started?;
        if done == 0 || total < done {
            return None;
        }
        let per_capture = started.elapsed().as_secs_f64() / f64::from(done);
        Some(Duration::from_secs_f64(
            per_capture * f64::from(total - done),
        ))
    }

    /// The bake status.
    pub fn irradiance_bake_state(&self) -> &BakeState {
        &self.light_bake.state
    }

    /// Volumes queued after the current bake.
    pub fn queued_irradiance_bakes(&self) -> Vec<EntityId> {
        self.light_bake.queue.iter().skip(1).copied().collect()
    }

    /// Cancels the running bake and the queue. Returns `false` when nothing was baking.
    pub fn cancel_irradiance_bake(&mut self) -> bool {
        self.cancel_irradiance_bake_for("")
    }

    /// [`Self::cancel_irradiance_bake`], logging `reason` (when not empty).
    pub(crate) fn cancel_irradiance_bake_for(&mut self, reason: &str) -> bool {
        let entity = match self.light_bake.state {
            BakeState::Queued { entity } | BakeState::Running { entity, .. } => entity,
            _ => return false,
        };
        self.light_bake.queue.clear();
        self.light_bake.cancel = true;
        self.light_bake.started = None;
        self.light_bake.state = BakeState::Cancelled { entity };
        if reason.is_empty() {
            self.log.info("lighting", "irradiance bake cancelled");
        } else {
            self.log
                .warn("lighting", format!("irradiance bake cancelled: {reason}"));
        }
        true
    }

    /// What the host's bake driver does this frame, given the entity its renderer is
    /// baking (`renderer`). Called once per frame by [`crate::lighting_bake::drive`].
    pub fn bake_step(&mut self, renderer: Option<EntityId>) -> BakeStep {
        if std::mem::take(&mut self.light_bake.cancel) && renderer.is_some() {
            return BakeStep::Cancel;
        }
        let stop = |renderer: Option<EntityId>| {
            if renderer.is_some() {
                BakeStep::Cancel
            } else {
                BakeStep::Idle
            }
        };
        if let BakeState::Queued { entity } | BakeState::Running { entity, .. } =
            self.light_bake.state
        {
            // Never bake into a game: play mode runs on a copy of the scene.
            if self.play.is_some() {
                self.cancel_irradiance_bake_for("play mode started");
                self.light_bake.cancel = false;
                return stop(renderer);
            }
            if self.light_bake.world_generation != self.world.generation() {
                self.cancel_irradiance_bake_for("another scene was loaded");
                self.light_bake.cancel = false;
                return stop(renderer);
            }
            // The volume was deleted, deactivated or lost its component: drop it now
            // rather than finish a bake nobody can use.
            if let Err(e) = check_volume(&self.world, entity) {
                self.fail_irradiance_bake(entity, e.to_string());
                return stop(renderer);
            }
        }
        match (&self.light_bake.state, renderer) {
            (BakeState::Running { entity, .. }, Some(r)) if *entity == r => BakeStep::Continue(r),
            // The renderer bakes something the editor no longer wants.
            (_, Some(_)) => BakeStep::Cancel,
            (BakeState::Queued { entity }, None) => BakeStep::Start(*entity),
            // A running bake whose renderer lost it (recreated): start it again.
            (BakeState::Running { entity, .. }, None) => BakeStep::Start(*entity),
            _ => BakeStep::Idle,
        }
    }

    /// Records the progress of the bake of `entity`.
    pub fn report_irradiance_bake(&mut self, entity: EntityId, progress: BakeProgress) {
        if self.light_bake.queue.front() == Some(&entity) {
            if progress.done == 0 || !matches!(self.light_bake.state, BakeState::Running { .. }) {
                self.light_bake.started = Some(Instant::now());
            }
            self.light_bake.state = BakeState::Running {
                entity,
                done: progress.done,
                total: progress.total,
            };
        }
    }

    /// Ends the bake of `entity` with an error and moves on to the next queued volume.
    pub fn fail_irradiance_bake(&mut self, entity: EntityId, message: String) {
        if self.light_bake.queue.front() != Some(&entity) {
            return;
        }
        self.log.error(
            "lighting",
            format!("baking irradiance volume {entity} failed: {message}"),
        );
        self.light_bake.queue.pop_front();
        self.light_bake.started = None;
        self.light_bake.state = BakeState::Failed { entity, message };
        self.queue_next_bake();
    }

    /// Saves the probes baked for `entity` and, for a dynamic volume, its probes' surface
    /// captures (see the module docs), and moves on to the next queued volume. Returns the
    /// volume file written.
    pub fn complete_irradiance_bake(
        &mut self,
        entity: EntityId,
        data: &IrradianceVolumeData,
        surfaces: Option<&IrradianceSurfaceData>,
    ) -> EditorResult<String> {
        if self.light_bake.queue.front() != Some(&entity) {
            return Err(invalid(format!("no bake of entity {entity} is running")));
        }
        let result = if self.play.is_some() {
            Err(invalid("play mode started while baking"))
        } else {
            self.save_irradiance(entity, data)
        };
        if let Ok(path) = &result {
            self.save_surfaces(path, surfaces);
        }
        self.light_bake.queue.pop_front();
        self.light_bake.started = None;
        match &result {
            Ok(path) => {
                self.log.info(
                    "lighting",
                    format!(
                        "baked irradiance volume {entity}: {} probes saved to {path}",
                        data.probe_count()
                    ),
                );
                self.light_bake.state = BakeState::Finished {
                    entity,
                    path: path.clone(),
                };
            }
            Err(e) => {
                self.log.error(
                    "lighting",
                    format!("saving irradiance volume {entity} failed: {e}"),
                );
                self.light_bake.state = BakeState::Failed {
                    entity,
                    message: e.to_string(),
                };
            }
        }
        self.queue_next_bake();
        result
    }

    /// Starts the next queued volume, if any.
    fn queue_next_bake(&mut self) {
        if let Some(&next) = self.light_bake.queue.front() {
            self.light_bake.state = BakeState::Queued { entity: next };
        }
    }

    /// Writes `data` to the volume's own file (see the module docs) and points the volume
    /// at it, as one undo step that restores the file's previous contents.
    pub(super) fn save_irradiance(
        &mut self,
        entity: EntityId,
        data: &IrradianceVolumeData,
    ) -> EditorResult<String> {
        check_volume(&self.world, entity)?;
        let path = normalize_path(&lighting::scenario_irradiance_path(
            Some(&self.scene_path),
            self.settings.lighting_scenarios.active_name(),
            entity.0,
        ))
        .map_err(|e| invalid(e.to_string()))?;
        debug_assert!(path.ends_with(IRRADIANCE_EXTENSION));
        self.end_edit();
        let before = Snapshot::capture(&self.world, &self.settings);
        let previous = self.assets.read(&path).ok();
        let bytes = data.to_bytes();
        self.write_asset_bytes(&path, &bytes)?;
        if let Some(mut v) = self.world.get_mut::<IrradianceVolume>(entity) {
            v.data = Some(path.clone());
        }
        let mut after = Snapshot::capture(&self.world, &self.settings);
        // A linked prefab instance records the new path as its override.
        super::prefabs::sync_touched(&mut self.prefabs, &mut self.world, &before, &mut after);
        self.log_prefab_warnings();
        let file = FileChange {
            path: path.clone(),
            before: previous,
            after: Some(bytes),
        };
        if let Some(change) =
            Change::diff_with_files("Bake irradiance volume", &before, &after, vec![file])
        {
            self.history.push(change);
            self.sync_dirty();
        }
        Ok(path)
    }

    /// Writes a bake's surface captures next to its volume file at `path`, or deletes an
    /// earlier bake's without them. Failing costs only load time (the game captures the
    /// probes itself), so it is logged, not an error of the bake.
    fn save_surfaces(&mut self, path: &str, surfaces: Option<&IrradianceSurfaceData>) {
        let file = lighting::irradiance_surfaces_path(path);
        let written = match surfaces {
            Some(s) => super::write_project_file(&self.assets, &file, &s.to_bytes()),
            None => super::remove_project_file(&self.assets, &file),
        };
        match written {
            Ok(()) if surfaces.is_some() => {
                self.log.info(
                    "lighting",
                    format!("saved the probes' surface captures to {file}"),
                );
            }
            Ok(()) => {}
            Err(e) => {
                self.log.warn(
                    "lighting",
                    format!("{file}: {e} (dynamic volumes capture their probes when loaded)"),
                );
            }
        }
    }

    /// The scene's (or the running game's) volumetric fog, screen-space reflections and
    /// screen-space GI.
    pub fn lighting_environment(&self) -> LightingEnvironment {
        let settings = match &self.play {
            Some(p) => &p.sim.state.settings,
            None => &self.settings,
        };
        LightingEnvironment {
            volumetric_fog: settings.environment.volumetric_fog,
            ssr: settings.environment.ssr,
            ssgi: settings.environment.ssgi,
        }
    }

    /// Replaces the effects of `edit` that are `Some` (sanitized; one undo step).
    pub fn set_lighting_environment(&mut self, edit: LightingEnvironmentEdit) -> EditorResult<()> {
        self.edit("Lighting settings", move |_, settings| {
            let env = &mut settings.environment;
            if let Some(f) = edit.volumetric_fog {
                env.volumetric_fog = f.sanitized();
            }
            if let Some(s) = edit.ssr {
                env.ssr = s.sanitized();
            }
            if let Some(g) = edit.ssgi {
                env.ssgi = g.sanitized();
            }
            Ok(())
        })
    }

    /// Sets how irradiance volume entity `id` is relit at run time (one undo step; the
    /// Scene Settings list of volumes, the same as editing the component).
    pub fn set_volume_update(&mut self, id: EntityId, update: GiUpdate) -> EditorResult<()> {
        if !self.active_world().has::<IrradianceVolume>(id) {
            return Err(invalid(format!("entity {id} has no irradiance_volume")));
        }
        self.edit("Edit Irradiance Volume", move |world, _| {
            if let Some(mut v) = world.get_mut::<IrradianceVolume>(id) {
                v.update = update;
            }
            Ok(())
        })
    }
}

/// The screen-space lighting effects of a scene (`lighting.environment`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct LightingEnvironment {
    /// Volumetric fog.
    pub volumetric_fog: VolumetricFogSettings,
    /// Screen-space reflections.
    pub ssr: ScreenSpaceReflectionSettings,
    /// Screen-space global illumination.
    pub ssgi: ScreenSpaceGiSettings,
}

/// What [`EditorCore::set_lighting_environment`] replaces (`None` keeps the current).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LightingEnvironmentEdit {
    /// New volumetric fog settings.
    pub volumetric_fog: Option<VolumetricFogSettings>,
    /// New screen-space reflection settings.
    pub ssr: Option<ScreenSpaceReflectionSettings>,
    /// New screen-space GI settings.
    pub ssgi: Option<ScreenSpaceGiSettings>,
}

/// Fails unless `id` is an active irradiance volume of `world`.
fn check_volume(world: &World, id: EntityId) -> EditorResult<()> {
    if !world.contains(id) {
        return Err(invalid(format!("no entity {id}")));
    }
    if !world.has::<IrradianceVolume>(id) {
        return Err(invalid(format!("entity {id} has no irradiance_volume")));
    }
    if !world.is_active(id) {
        return Err(invalid(format!("entity {id} is inactive")));
    }
    Ok(())
}

/// The log line of a queued bake.
fn bake_count_text(n: usize) -> String {
    match n {
        1 => "baking 1 irradiance volume".into(),
        n => format!("baking {n} irradiance volumes"),
    }
}

/// Active irradiance volume entities in ascending order.
pub fn active_volumes(world: &World) -> Vec<EntityId> {
    ember_runtime::render_lighting::gather_volumes(world)
        .into_iter()
        .map(|v| v.id)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::glam::{Mat4, Vec3};

    fn core_with_volumes() -> (tempfile::TempDir, EditorCore, EntityId, EntityId) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let a = core.world.spawn_named("A");
        let b = core.world.spawn_named("B");
        core.world.insert(a, IrradianceVolume::default()).unwrap();
        core.world.insert(b, IrradianceVolume::default()).unwrap();
        (dir, core, a, b)
    }

    #[test]
    fn bakes_queue_and_report_through_the_driver_steps() {
        let (dir, mut core, a, b) = core_with_volumes();
        assert_eq!(core.bake_step(None), BakeStep::Idle);
        assert_eq!(core.bake_irradiance_volumes(None).unwrap(), vec![a, b]);
        assert_eq!(
            core.irradiance_bake_state(),
            &BakeState::Queued { entity: a }
        );
        assert_eq!(core.queued_irradiance_bakes(), vec![b]);
        assert_eq!(core.bake_step(None), BakeStep::Start(a));
        core.report_irradiance_bake(a, BakeProgress { done: 0, total: 64 });
        assert_eq!(core.bake_step(Some(a)), BakeStep::Continue(a));
        core.report_irradiance_bake(
            a,
            BakeProgress {
                done: 32,
                total: 64,
            },
        );
        assert_eq!(core.irradiance_bake_state().fraction(), Some(0.5));

        let data = IrradianceVolumeData::uniform([2, 1, 2], Vec3::ONE).unwrap();
        let path = core.complete_irradiance_bake(a, &data, None).unwrap();
        let scene = core.scene_path.clone();
        assert_eq!(path, lighting::default_irradiance_path(Some(&scene), a.0));
        let bytes = std::fs::read(dir.path().join(&path)).unwrap();
        assert_eq!(IrradianceVolumeData::from_bytes(&bytes).unwrap(), data);
        assert_eq!(
            core.world
                .get::<IrradianceVolume>(a)
                .unwrap()
                .data
                .as_deref(),
            Some(path.as_str())
        );
        // Undo forgets the data path and the file it wrote; redo brings both back.
        core.undo().unwrap();
        assert_eq!(core.world.get::<IrradianceVolume>(a).unwrap().data, None);
        assert!(!dir.path().join(&path).exists());
        core.redo().unwrap();
        assert_eq!(std::fs::read(dir.path().join(&path)).unwrap(), bytes);

        // The next volume follows.
        assert_eq!(
            core.irradiance_bake_state(),
            &BakeState::Queued { entity: b }
        );
        assert_eq!(core.bake_step(None), BakeStep::Start(b));
        core.fail_irradiance_bake(b, "out of memory".into());
        assert!(
            matches!(core.irradiance_bake_state(), BakeState::Failed { entity, .. } if *entity == b)
        );
        assert_eq!(core.bake_step(None), BakeStep::Idle);

        // Re-baking replaces the volume's file; undo restores the previous bake
        // (review E6).
        let brighter = IrradianceVolumeData::uniform([2, 1, 2], Vec3::splat(3.0)).unwrap();
        let again = bake(&mut core, a, &brighter).unwrap();
        assert_eq!(again, path);
        assert_eq!(read_volume(&dir, &path), brighter);
        core.undo().unwrap();
        assert_eq!(read_volume(&dir, &path), data);
        assert_eq!(volume_data(&core, a).as_deref(), Some(path.as_str()));
        core.redo().unwrap();
        assert_eq!(read_volume(&dir, &path), brighter);
    }

    #[test]
    fn dynamic_bakes_save_their_surfaces_next_to_the_volume_file() {
        let (dir, mut core, a, _) = core_with_volumes();
        let data = IrradianceVolumeData::uniform([2, 1, 2], Vec3::ONE).unwrap();
        let surfaces = IrradianceSurfaceData {
            counts: [2, 1, 2],
            transform: Mat4::IDENTITY,
            size: 4,
            irradiance_hash: data.fingerprint(),
            probes: vec![0, 3],
            words: vec![7; 2 * IrradianceSurfaceData::words_per_probe(4)],
        };
        core.bake_irradiance_volumes(Some(a)).unwrap();
        assert_eq!(core.bake_step(None), BakeStep::Start(a));
        let path = core
            .complete_irradiance_bake(a, &data, Some(&surfaces))
            .unwrap();
        let file = dir.path().join(lighting::irradiance_surfaces_path(&path));
        let saved = IrradianceSurfaceData::from_bytes(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved, surfaces);
        // Outside the history: undo restores the volume file only (the game then sees
        // that the surfaces belong to another bake).
        core.undo().unwrap();
        assert!(file.exists());
        core.redo().unwrap();
        // A bake without surfaces drops the earlier bake's.
        bake(&mut core, a, &data).unwrap();
        assert!(!file.exists());
    }

    /// Queues and completes a bake of `id` with `data`.
    fn bake(
        core: &mut EditorCore,
        id: EntityId,
        data: &IrradianceVolumeData,
    ) -> EditorResult<String> {
        core.bake_irradiance_volumes(Some(id))?;
        assert_eq!(core.bake_step(None), BakeStep::Start(id));
        core.complete_irradiance_bake(id, data, None)
    }

    fn volume_data(core: &EditorCore, id: EntityId) -> Option<String> {
        core.world
            .get::<IrradianceVolume>(id)
            .and_then(|v| v.data.clone())
    }

    fn read_volume(dir: &tempfile::TempDir, path: &str) -> IrradianceVolumeData {
        IrradianceVolumeData::from_bytes(&std::fs::read(dir.path().join(path)).unwrap()).unwrap()
    }

    #[test]
    fn bakes_never_overwrite_the_file_of_another_volume_or_scene() {
        // Review E1: a copied volume carries the `data` of its original.
        let (dir, mut core, a, b) = core_with_volumes();
        let dim = IrradianceVolumeData::uniform([1, 1, 1], Vec3::splat(0.25)).unwrap();
        let lit = IrradianceVolumeData::uniform([1, 1, 1], Vec3::splat(4.0)).unwrap();
        let path_a = bake(&mut core, a, &dim).unwrap();

        // A duplicate bakes to its own file.
        let dup = core.duplicate_entity(a).unwrap();
        assert_eq!(volume_data(&core, dup), Some(path_a.clone()));
        let path_dup = bake(&mut core, dup, &lit).unwrap();
        assert_ne!(path_dup, path_a);
        assert_eq!(read_volume(&dir, &path_a), dim);
        assert_eq!(volume_data(&core, dup), Some(path_dup.clone()));

        // A volume pointed at another's file by hand (or a pasted one) too.
        core.world.get_mut::<IrradianceVolume>(b).unwrap().data = Some(path_a.clone());
        let path_b = bake(&mut core, b, &lit).unwrap();
        assert_ne!(path_b, path_a);
        assert_eq!(read_volume(&dir, &path_a), dim);

        // Save As: the copy of the scene bakes next to itself, the original's files stay.
        core.save_scene(Some("scenes/copy.scene.ron")).unwrap();
        let path_copy = bake(&mut core, a, &lit).unwrap();
        assert_eq!(
            path_copy,
            lighting::default_irradiance_path(Some("scenes/copy.scene.ron"), a.0)
        );
        assert_eq!(read_volume(&dir, &path_a), dim);
        assert_eq!(volume_data(&core, a), Some(path_copy));
    }

    #[test]
    fn prefab_instances_bake_to_their_own_files_and_keep_them() {
        let (dir, mut core, a, _b) = core_with_volumes();
        let dim = IrradianceVolumeData::uniform([1, 1, 1], Vec3::splat(0.25)).unwrap();
        let lit = IrradianceVolumeData::uniform([1, 1, 1], Vec3::splat(4.0)).unwrap();
        let path_a = bake(&mut core, a, &dim).unwrap();
        core.create_prefab(a, "prefabs/room_gi.prefab.ron").unwrap();
        let one = core
            .instantiate_prefab("prefabs/room_gi.prefab.ron", None, None)
            .unwrap();
        let two = core
            .instantiate_prefab("prefabs/room_gi.prefab.ron", None, None)
            .unwrap();
        assert_eq!(volume_data(&core, one), Some(path_a.clone()));
        let path_one = bake(&mut core, one, &lit).unwrap();
        assert_ne!(path_one, path_a);
        assert_eq!(read_volume(&dir, &path_a), dim);
        assert_eq!(volume_data(&core, two), Some(path_a.clone()));
        // The instance keeps its own file as an override through a save and reload.
        core.save_scene(None).unwrap();
        let scene = core.scene_path.clone();
        core.open_scene(&scene).unwrap();
        assert_eq!(volume_data(&core, one), Some(path_one));
        assert_eq!(volume_data(&core, two), Some(path_a));
    }

    #[test]
    fn play_mode_cancels_a_bake_and_never_receives_it() {
        // Review E2.
        let (_dir, mut core, a, _b) = core_with_volumes();
        core.bake_irradiance_volumes(None).unwrap();
        assert_eq!(core.bake_step(None), BakeStep::Start(a));
        core.report_irradiance_bake(a, BakeProgress { done: 1, total: 8 });
        core.start_play().unwrap();
        assert_eq!(
            core.irradiance_bake_state(),
            &BakeState::Cancelled { entity: a }
        );
        assert!(core.queued_irradiance_bakes().is_empty());
        assert_eq!(core.bake_step(Some(a)), BakeStep::Cancel);
        assert_eq!(core.bake_step(None), BakeStep::Idle);
        let data = IrradianceVolumeData::uniform([1, 1, 1], Vec3::ONE).unwrap();
        assert!(core.complete_irradiance_bake(a, &data, None).is_err());
        assert!(
            core.bake_irradiance_volumes(None).is_err(),
            "refused while playing"
        );
        let played = core
            .active_world()
            .get::<IrradianceVolume>(a)
            .unwrap()
            .data
            .clone();
        assert_eq!(played, None);
        core.stop_play();
        assert_eq!(volume_data(&core, a), None);
    }

    #[test]
    fn deleted_or_deactivated_volumes_stop_baking() {
        // Review E5.
        let (_dir, mut core, a, b) = core_with_volumes();
        core.bake_irradiance_volumes(None).unwrap();
        assert_eq!(core.bake_step(None), BakeStep::Start(a));
        core.delete_entities(&[a]).unwrap();
        assert_eq!(core.bake_step(Some(a)), BakeStep::Cancel);
        assert_eq!(
            core.irradiance_bake_state(),
            &BakeState::Queued { entity: b }
        );
        assert_eq!(core.bake_step(None), BakeStep::Start(b));
        core.world
            .insert(b, ember_runtime::core::Inactive {})
            .unwrap();
        assert_eq!(core.bake_step(Some(b)), BakeStep::Cancel);
        assert!(
            matches!(core.irradiance_bake_state(), BakeState::Failed { entity, message } if *entity == b && message.contains("inactive"))
        );
        assert_eq!(core.bake_step(None), BakeStep::Idle);
    }

    #[test]
    fn the_time_left_follows_the_captures_done() {
        let (_dir, mut core, a, _b) = core_with_volumes();
        assert_eq!(core.irradiance_bake_eta(), None);
        core.bake_irradiance_volumes(Some(a)).unwrap();
        assert_eq!(core.bake_step(None), BakeStep::Start(a));
        core.report_irradiance_bake(a, BakeProgress { done: 0, total: 8 });
        assert_eq!(core.irradiance_bake_eta(), None, "nothing measured yet");
        core.report_irradiance_bake(a, BakeProgress { done: 4, total: 8 });
        assert!(core.irradiance_bake_eta().is_some());
        core.report_irradiance_bake(a, BakeProgress { done: 8, total: 8 });
        assert_eq!(core.irradiance_bake_eta(), Some(Duration::ZERO));
        core.cancel_irradiance_bake();
        assert_eq!(core.irradiance_bake_eta(), None);
    }

    #[test]
    fn bakes_are_validated_cancelled_and_dropped_with_their_scene() {
        let (_dir, mut core, a, _b) = core_with_volumes();
        let plain = core.world.spawn_named("Plain");
        assert!(core.bake_irradiance_volumes(Some(plain)).is_err());
        assert!(core.bake_irradiance_volumes(Some(EntityId(9999))).is_err());
        core.world
            .insert(a, ember_runtime::core::Inactive {})
            .unwrap();
        assert!(core.bake_irradiance_volumes(Some(a)).is_err(), "inactive");
        core.world
            .remove_component(a, ember_runtime::core::ComponentKind::Inactive)
            .unwrap();

        core.bake_irradiance_volumes(Some(a)).unwrap();
        assert_eq!(core.bake_step(None), BakeStep::Start(a));
        core.report_irradiance_bake(a, BakeProgress { done: 1, total: 8 });
        assert!(core.cancel_irradiance_bake());
        assert!(!core.cancel_irradiance_bake(), "nothing left to cancel");
        assert_eq!(core.bake_step(Some(a)), BakeStep::Cancel);
        assert_eq!(core.bake_step(None), BakeStep::Idle);
        assert_eq!(
            core.irradiance_bake_state(),
            &BakeState::Cancelled { entity: a }
        );
        let data = IrradianceVolumeData::uniform([1, 1, 1], Vec3::ONE).unwrap();
        assert!(
            core.complete_irradiance_bake(a, &data, None).is_err(),
            "stale result"
        );

        // Loading another scene cancels the bake.
        core.bake_irradiance_volumes(Some(a)).unwrap();
        assert_eq!(core.bake_step(None), BakeStep::Start(a));
        core.new_scene("scenes/other.scene.ron", "Other").unwrap();
        assert_eq!(core.bake_step(Some(a)), BakeStep::Cancel);
        assert!(matches!(
            core.irradiance_bake_state(),
            BakeState::Cancelled { .. }
        ));
        assert!(
            core.bake_irradiance_volumes(None).is_err(),
            "no volume in the new scene"
        );
    }

    #[test]
    fn lighting_environment_edits_are_sanitized_and_undoable() {
        let (_dir, mut core, _, _) = core_with_volumes();
        let fog = VolumetricFogSettings {
            enabled: true,
            density: f32::NAN,
            ..VolumetricFogSettings::default()
        };
        core.set_lighting_environment(LightingEnvironmentEdit {
            volumetric_fog: Some(fog),
            ..LightingEnvironmentEdit::default()
        })
        .unwrap();
        let env = core.lighting_environment();
        assert!(env.volumetric_fog.enabled && env.volumetric_fog.density == 0.02);
        assert!(!env.ssr.enabled && !env.ssgi.enabled);
        core.undo().unwrap();
        assert!(!core.lighting_environment().volumetric_fog.enabled);

        let gi = ScreenSpaceGiSettings {
            enabled: true,
            intensity: 7.0,
            ..ScreenSpaceGiSettings::default()
        };
        core.set_lighting_environment(LightingEnvironmentEdit {
            ssgi: Some(gi),
            ..LightingEnvironmentEdit::default()
        })
        .unwrap();
        let env = core.lighting_environment();
        assert!(env.ssgi.enabled && env.ssgi.intensity == 1.0, "clamped");
        assert!(!env.volumetric_fog.enabled, "kept");
        core.undo().unwrap();
        assert!(!core.lighting_environment().ssgi.enabled);
    }

    #[test]
    fn volume_update_modes_are_set_with_undo() {
        let (_dir, mut core, a, _) = core_with_volumes();
        core.set_volume_update(a, GiUpdate::Realtime).unwrap();
        assert_eq!(
            core.world.get::<IrradianceVolume>(a).unwrap().update,
            GiUpdate::Realtime
        );
        core.undo().unwrap();
        assert_eq!(
            core.world.get::<IrradianceVolume>(a).unwrap().update,
            GiUpdate::Static
        );
        let plain = core.world.spawn_named("Plain");
        assert!(core.set_volume_update(plain, GiUpdate::Realtime).is_err());
        assert!(
            core.set_volume_update(EntityId(9999), GiUpdate::Realtime)
                .is_err()
        );
    }
}
