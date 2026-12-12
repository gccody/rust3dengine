//! Particle effects and level of detail in the editor.
//!
//! Effects can only be judged in motion, so the edited scene previews its particle emitters
//! live: [`EditorCore::tick`] advances an edit-mode [`ParticleSystem::preview`] system (every
//! emitter plays, finished one-shot effects restart) over the edited world. The simulation
//! state is a runtime-only ECS component, so it never reaches the scene file, the undo
//! history or play mode (which starts from a snapshot of the scene data). The controls
//! (play, stop, burst, ...) act on the running game in play mode, like scripts do.
//! Stepping the preview by a fixed time (automation, tests) pauses the real-time preview
//! until it is turned on again, so stepped results do not depend on wall-clock frames.
//!
//! Level of detail needs no simulation: the editor reports a component's levels and the
//! editor camera's distance, and previews one level with a transient editor override (the
//! render bridge draws it; the component's authored `force_level`, which ships with the
//! game, is untouched, and nothing enters the undo history or the scene file).

use std::collections::BTreeMap;

use ember_runtime::core::particles::MAX_BURST_COUNT;
use ember_runtime::core::{EntityId, Lod, MeshRenderer, ParticleEmitter, World};
use ember_runtime::particles::{self, ParticleState, ParticleSystem};
use serde_json::{Value, json};

use super::{EditorCore, EditorError, EditorResult, invalid};

/// Longest single [`EditorCore::step_particle_preview`] request in seconds.
pub const MAX_PREVIEW_STEP: f64 = 10.0;

/// Longest real-time preview frame: a hitch (a modal dialog, a slow frame) must not make
/// effects jump ahead.
const MAX_PREVIEW_DT: f64 = 0.1;

/// Edit-mode effect previews (see the module docs): the particle simulation and the
/// level-of-detail overrides.
#[derive(Debug)]
pub(crate) struct ParticlePreview {
    system: ParticleSystem,
    enabled: bool,
    /// A fixed-time step paused the real-time preview (until it is enabled again).
    held: bool,
    /// Entities drawn at one level of detail (editor only, never saved).
    lod: BTreeMap<EntityId, u32>,
}

impl Default for ParticlePreview {
    fn default() -> Self {
        Self {
            system: ParticleSystem::preview(),
            enabled: true,
            held: false,
            lod: BTreeMap::new(),
        }
    }
}

/// A control applied to one emitter by [`EditorCore::particle_control`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParticleAction {
    /// Start emitting from the beginning of the cycle (nothing while already playing).
    Play,
    /// Stop emitting; live particles finish.
    Stop,
    /// Remove the live particles.
    Clear,
    /// Stop, clear, then play: the effect from its first frame.
    Restart,
    /// Emit this many particles at once.
    Burst(u32),
}

impl ParticleAction {
    /// Parses an action name (`play`, `stop`, `clear`, `restart`, `burst`); `count` is the
    /// burst size (default 10, at most [`MAX_BURST_COUNT`]).
    pub fn parse(name: &str, count: Option<u64>) -> EditorResult<Self> {
        Ok(match name {
            "play" => Self::Play,
            "stop" => Self::Stop,
            "clear" => Self::Clear,
            "restart" => Self::Restart,
            "burst" => {
                let n = count.unwrap_or(10);
                let n = u32::try_from(n)
                    .ok()
                    .filter(|n| *n <= MAX_BURST_COUNT)
                    .ok_or_else(|| {
                        invalid(format!("`count` must be in 0..={MAX_BURST_COUNT}, got {n}"))
                    })?;
                Self::Burst(n)
            }
            other => {
                return Err(invalid(format!(
                    "unknown particle action `{other}` (play, stop, clear, restart, burst)"
                )));
            }
        })
    }
}

/// Removes every particle state of `world` (the effects start over when previewed again).
fn clear_states(world: &mut World) {
    let ids: Vec<EntityId> = world
        .entities()
        .into_iter()
        .filter(|&id| world.has::<ParticleState>(id))
        .collect();
    for id in ids {
        world.remove::<ParticleState>(id);
    }
}

/// `{id, name, active, playing, stopped, particles, max_particles, gpu}` of one emitter.
fn emitter_json(world: &World, id: EntityId) -> Value {
    let (playing, count) = particles::status(world, id);
    let stopped = world
        .get::<ParticleState>(id)
        .is_some_and(|s| s.is_stopped());
    let on_gpu = world.get::<ParticleState>(id).is_some_and(|s| s.on_gpu());
    let max = world
        .get::<ParticleEmitter>(id)
        .map_or(0, |e| e.capacity(on_gpu));
    json!({
        "id": id.0,
        "name": world.name(id),
        "active": world.is_active(id),
        "playing": playing,
        "stopped": stopped,
        "particles": count,
        "max_particles": max,
        "gpu": on_gpu,
    })
}

impl EditorCore {
    /// Whether edit mode previews particle effects in real time (off, or paused by
    /// [`EditorCore::step_particle_preview`] until turned on again).
    pub fn particle_preview_enabled(&self) -> bool {
        self.particle_preview.enabled && !self.particle_preview.held
    }

    /// Turns the real-time edit-mode particle preview on (also resuming it after a step) or
    /// off (off removes the previewed particles).
    pub fn set_particle_preview(&mut self, enabled: bool) {
        self.particle_preview.enabled = enabled;
        self.particle_preview.held = false;
        if !enabled {
            clear_states(&mut self.world);
        }
    }

    /// Whether emitters with `gpu` set may run on the GPU (a renderer draws the viewport:
    /// the GUI turns this on; headless editors keep every emitter on the CPU).
    pub fn gpu_particles(&self) -> bool {
        self.particle_preview.system.gpu()
    }

    /// Allows GPU particle simulation in the edit-mode preview and in play sessions started
    /// from now on (see [`ParticleSystem::set_gpu`]).
    pub fn set_gpu_particles(&mut self, on: bool) {
        self.particle_preview.system.set_gpu(on);
        if let Some(play) = &mut self.play {
            play.sim.state.particles.set_gpu(on);
        }
    }

    /// Advances the edit-mode preview by `real_dt` seconds of wall-clock time (called by
    /// [`EditorCore::tick`]; nothing happens in play mode, with the preview off or while a
    /// step holds it).
    pub(crate) fn tick_particle_preview(&mut self, real_dt: f64) {
        if self.play.is_some() || !self.particle_preview_enabled() {
            return;
        }
        let dt = if real_dt.is_finite() {
            real_dt.clamp(0.0, MAX_PREVIEW_DT)
        } else {
            0.0
        };
        self.particle_preview.system.update(&mut self.world, dt, dt);
    }

    /// Advances the edit-mode particle preview by `seconds` in 1/60 s frames (deterministic
    /// stepping for automation and tests; works with the real-time preview off too). The
    /// real-time preview then pauses until [`EditorCore::set_particle_preview`] turns it on,
    /// so editor frames cannot add wall-clock time between steps. Returns the number of
    /// frames simulated.
    pub fn step_particle_preview(&mut self, seconds: f64) -> EditorResult<u32> {
        if self.play.is_some() {
            return Err(EditorError::State(
                "the particle preview runs in edit mode; while playing, the game runs the particles itself".into(),
            ));
        }
        if !(seconds.is_finite() && seconds > 0.0 && seconds <= MAX_PREVIEW_STEP) {
            return Err(invalid(format!(
                "`seconds` must be in (0, {MAX_PREVIEW_STEP}]"
            )));
        }
        self.particle_preview.held = true;
        let frames = (seconds * 60.0).ceil().max(1.0) as u32;
        let dt = seconds / f64::from(frames);
        for _ in 0..frames {
            self.particle_preview.system.update(&mut self.world, dt, dt);
        }
        Ok(frames)
    }

    /// The particle emitters of the active world (edit or play) in entity order:
    /// `{preview, playing, gpu, total_particles, emitters: [{id, name, active, playing,
    /// stopped, particles, max_particles, gpu}]}` (`preview`: the real-time preview runs;
    /// `gpu`: GPU simulation is allowed, and per emitter: the GPU simulates it).
    pub fn particles_info(&self) -> Value {
        let world = self.active_world();
        let mut ids: Vec<EntityId> = world
            .entities()
            .into_iter()
            .filter(|&id| world.has::<ParticleEmitter>(id))
            .collect();
        ids.sort_unstable();
        let emitters: Vec<Value> = ids.iter().map(|&id| emitter_json(world, id)).collect();
        let total: usize = ids.iter().map(|&id| particles::status(world, id).1).sum();
        json!({
            "preview": self.particle_preview_enabled(),
            "playing": self.is_playing(),
            "gpu": self.gpu_particles(),
            "total_particles": total,
            "emitters": emitters,
        })
    }

    /// Applies `action` to `id`'s emitter in the active world. Returns the emitter's entry
    /// of [`EditorCore::particles_info`] (plus `emitted` for bursts).
    pub fn particle_control(
        &mut self,
        id: EntityId,
        action: ParticleAction,
    ) -> EditorResult<Value> {
        let world = self.active_world_mut();
        if !world.contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        if !world.has::<ParticleEmitter>(id) {
            return Err(invalid(format!(
                "entity {id} has no particle_emitter component"
            )));
        }
        let mut emitted = None;
        match action {
            ParticleAction::Play => particles::play(world, id),
            ParticleAction::Stop => particles::stop(world, id),
            ParticleAction::Clear => particles::clear(world, id),
            ParticleAction::Restart => particles::stop(world, id)
                .and_then(|()| particles::clear(world, id))
                .and_then(|()| particles::play(world, id)),
            ParticleAction::Burst(n) => particles::burst(world, id, n).map(|e| {
                emitted = Some(e);
            }),
        }
        .map_err(invalid)?;
        let mut out = emitter_json(world, id);
        if let Some(e) = emitted {
            out["emitted"] = json!(e);
        }
        Ok(out)
    }

    /// The level-of-detail setup of `id` in the active world: `{id, levels: [{level, mesh,
    /// screen_size}], cull_screen_size, cull_distance, hysteresis, fade_time,
    /// force_level, preview_level, camera_distance}` (level 0 is the mesh renderer's own mesh;
    /// `preview_level` is the editor override of [`EditorCore::set_lod_preview`];
    /// `camera_distance` is measured from the editor camera).
    pub fn lod_info(&self, id: EntityId) -> EditorResult<Value> {
        let world = self.active_world();
        if !world.contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        let lod = world
            .get::<Lod>(id)
            .ok_or_else(|| invalid(format!("entity {id} has no lod component")))?;
        let lod0 = world
            .get::<MeshRenderer>(id)
            .and_then(|m| serde_json::to_value(&m.mesh).ok());
        let mut levels = vec![json!({"level": 0, "mesh": lod0, "screen_size": Value::Null})];
        levels.extend(
            lod.levels
                .iter()
                .take(lod.level_count())
                .enumerate()
                .map(|(i, l)| {
                    json!({
                        "level": i + 1,
                        "mesh": serde_json::to_value(&l.mesh).unwrap_or(Value::Null),
                        "screen_size": l.screen_size,
                    })
                }),
        );
        Ok(json!({
            "id": id.0,
            "levels": levels,
            "cull_screen_size": lod.cull_screen_size,
            "cull_distance": lod.cull_distance,
            "hysteresis": lod.hysteresis,
            "fade_time": lod.fade_time,
            "force_level": lod.force_level,
            "preview_level": self.lod_preview(id),
            "camera_distance": self.lod_camera_distance(id),
        }))
    }

    /// Distance from the editor camera to `id`'s origin in the active world (m).
    pub fn lod_camera_distance(&self, id: EntityId) -> f32 {
        let position = self.active_world().global_transform(id).translation();
        position.distance(self.editor_camera.desc().position)
    }

    /// The level `id` is previewed at ([`EditorCore::set_lod_preview`]), if any.
    pub fn lod_preview(&self, id: EntityId) -> Option<u32> {
        self.particle_preview.lod.get(&id).copied()
    }

    /// Every level-of-detail preview, for the render bridge
    /// (`SceneRenderer::set_lod_overrides`).
    pub fn lod_previews(&self) -> &BTreeMap<EntityId, u32> {
        &self.particle_preview.lod
    }

    /// Forgets every level-of-detail preview (a different world is being edited).
    pub(crate) fn reset_lod_previews(&mut self) {
        self.particle_preview.lod.clear();
    }

    /// Previews one level of detail of `id` in the editor's views (`None`: automatic
    /// selection again). A transient editor override: the component (and its authored
    /// `force_level`) is unchanged, nothing is undoable or saved, and opening another scene
    /// forgets it.
    pub fn set_lod_preview(&mut self, id: EntityId, level: Option<u32>) -> EditorResult<()> {
        let world = self.active_world();
        if !world.contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        let lod = world
            .get::<Lod>(id)
            .ok_or_else(|| invalid(format!("entity {id} has no lod component")))?;
        match level {
            Some(l) if l as usize > lod.level_count() => Err(invalid(format!(
                "level {l} does not exist (0..={})",
                lod.level_count()
            ))),
            Some(l) => {
                drop(lod);
                self.particle_preview.lod.insert(id, l);
                Ok(())
            }
            None => {
                drop(lod);
                self.particle_preview.lod.remove(&id);
                Ok(())
            }
        }
    }
}
