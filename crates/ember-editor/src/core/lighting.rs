//! Editor side of the lighting features: baking irradiance volumes and editing the
//! scene's volumetric fog and screen-space reflections.
//!
//! A bake needs the GPU, which lives in the hosts (the GUI viewport's renderer, the
//! headless loop's screenshot renderer), not in the editor model. So a bake is a queue
//! here: [`EditorCore::bake_irradiance_volumes`] queues volume entities, and the host's
//! frame loop runs [`crate::lighting_bake::drive`] every frame, which takes the next
//! entity, advances the renderer's bake by a few probes and reports back. Finished probes
//! are written next to the scene (`scenes/level.<entity>.irradiance`, or the volume's
//! existing `data` path) atomically, and the volume's `data` is pointed at the file as an
//! undoable edit, so saving the scene keeps the bake. The status (queued, running with
//! progress, finished, failed, cancelled) is what the inspector's progress bar and
//! `lighting.bake_status` show.
//!
//! Bakes use the edit-mode world and are refused while playing; loading another scene
//! cancels a running bake (its entity ids would point into the wrong world).

use std::collections::VecDeque;

use ember_runtime::core::assets::normalize_path;
use ember_runtime::core::lighting::{
    self, IRRADIANCE_EXTENSION, IrradianceVolume, ScreenSpaceReflectionSettings,
    VolumetricFogSettings,
};
use ember_runtime::core::{EntityId, World};
use ember_runtime::renderer::{BakeProgress, IrradianceVolumeData};
use serde::Serialize;

use super::{EditorCore, EditorResult, invalid};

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
        let first = self.light_bake.queue[0];
        self.light_bake.state = BakeState::Queued { entity: first };
        self.log.info(
            "lighting",
            format!("baking {} irradiance volume(s)", ids.len()),
        );
        Ok(ids)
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
        let entity = match self.light_bake.state {
            BakeState::Queued { entity } | BakeState::Running { entity, .. } => entity,
            _ => return false,
        };
        self.light_bake.queue.clear();
        self.light_bake.cancel = true;
        self.light_bake.state = BakeState::Cancelled { entity };
        self.log.info("lighting", "irradiance bake cancelled");
        true
    }

    /// What the host's bake driver does this frame, given the entity its renderer is
    /// baking (`renderer`). Called once per frame by [`crate::lighting_bake::drive`].
    pub fn bake_step(&mut self, renderer: Option<EntityId>) -> BakeStep {
        if std::mem::take(&mut self.light_bake.cancel) && renderer.is_some() {
            return BakeStep::Cancel;
        }
        if let BakeState::Queued { entity } | BakeState::Running { entity, .. } =
            self.light_bake.state
            && self.light_bake.world_generation != self.world.generation()
        {
            self.light_bake.queue.clear();
            self.light_bake.state = BakeState::Cancelled { entity };
            self.log.warn(
                "lighting",
                "irradiance bake cancelled: another scene was loaded",
            );
            return if renderer.is_some() {
                BakeStep::Cancel
            } else {
                BakeStep::Idle
            };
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
        self.light_bake.state = BakeState::Failed { entity, message };
        self.queue_next_bake();
    }

    /// Saves the probes baked for `entity` (see the module docs) and moves on to the next
    /// queued volume. Returns the file written.
    pub fn complete_irradiance_bake(
        &mut self,
        entity: EntityId,
        data: &IrradianceVolumeData,
    ) -> EditorResult<String> {
        if self.light_bake.queue.front() != Some(&entity) {
            return Err(invalid(format!("no bake of entity {entity} is running")));
        }
        let result = self.save_irradiance(entity, data);
        self.light_bake.queue.pop_front();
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

    /// Writes `data` to the volume's file and points the volume at it.
    fn save_irradiance(
        &mut self,
        entity: EntityId,
        data: &IrradianceVolumeData,
    ) -> EditorResult<String> {
        let current = self
            .world
            .get::<IrradianceVolume>(entity)
            .map(|v| v.data.clone())
            .ok_or_else(|| invalid(format!("entity {entity} is no longer an irradiance volume")))?;
        let path = match current.as_deref().and_then(|p| normalize_path(p).ok()) {
            Some(p) if p.ends_with(IRRADIANCE_EXTENSION) => p,
            _ => lighting::default_irradiance_path(Some(&self.scene_path), entity.0),
        };
        self.write_asset_bytes(&path, &data.to_bytes())?;
        if current.as_deref() != Some(path.as_str()) {
            let data_path = path.clone();
            self.edit("Bake irradiance volume", move |world, _| {
                let mut v = world
                    .get_mut::<IrradianceVolume>(entity)
                    .ok_or_else(|| invalid(format!("entity {entity} has no irradiance_volume")))?;
                v.data = Some(data_path);
                Ok(())
            })?;
        }
        Ok(path)
    }

    /// The scene's volumetric fog and screen-space reflections.
    pub fn lighting_environment(&self) -> (VolumetricFogSettings, ScreenSpaceReflectionSettings) {
        let settings = match &self.play {
            Some(p) => &p.sim.state.settings,
            None => &self.settings,
        };
        (
            settings.environment.volumetric_fog,
            settings.environment.ssr,
        )
    }

    /// Replaces the scene's volumetric fog and/or screen-space reflections (sanitized; one
    /// undo step).
    pub fn set_lighting_environment(
        &mut self,
        fog: Option<VolumetricFogSettings>,
        ssr: Option<ScreenSpaceReflectionSettings>,
    ) -> EditorResult<()> {
        self.edit("Lighting settings", move |_, settings| {
            if let Some(f) = fog {
                settings.environment.volumetric_fog = f.sanitized();
            }
            if let Some(s) = ssr {
                settings.environment.ssr = s.sanitized();
            }
            Ok(())
        })
    }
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
    use ember_runtime::core::glam::Vec3;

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
        let path = core.complete_irradiance_bake(a, &data).unwrap();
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
        // Undo forgets the data path (the file stays).
        core.undo().unwrap();
        assert_eq!(core.world.get::<IrradianceVolume>(a).unwrap().data, None);
        core.redo().unwrap();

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

        // Re-baking writes to the existing data path.
        core.bake_irradiance_volumes(Some(a)).unwrap();
        assert_eq!(core.bake_step(None), BakeStep::Start(a));
        let again = core.complete_irradiance_bake(a, &data).unwrap();
        assert_eq!(again, path);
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
            core.complete_irradiance_bake(a, &data).is_err(),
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
        core.set_lighting_environment(Some(fog), None).unwrap();
        let (f, s) = core.lighting_environment();
        assert!(f.enabled && f.density == 0.02);
        assert!(!s.enabled);
        core.undo().unwrap();
        assert!(!core.lighting_environment().0.enabled);
    }
}
