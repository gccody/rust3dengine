//! The game loop: physics, scripts, lifecycle and audio for one scene.
//!
//! ## Input edges and fixed steps
//!
//! Input edges ("pressed this frame") are consumed by two kinds of hooks
//! that run at different rates. Each rendered frame evaluates the input
//! actions in the frame context for `on_update`; each fixed step switches
//! the input into its fixed context, re-evaluates the actions and runs the
//! collision hooks and `on_fixed_update`, then clears the fixed edges. A
//! press is therefore seen by exactly one `on_update` and exactly one
//! `on_fixed_update` (see [`ember_core::input`]). Frames that run no fixed
//! step carry fixed edges over to the next step, except while gameplay
//! time is stopped (`time.set_scale(0)`): presses made in a pause menu are
//! discarded instead of being delivered to gameplay on resume.
//!
//! ## Inactive entities
//!
//! Entities that are not active in the hierarchy
//! ([`ember_core::activation`]) receive no hooks: their scripts are not
//! instantiated (and `on_start` does not run) until they first become
//! active, and running instances pause, keeping their state.

use std::collections::BTreeSet;
use std::sync::Arc;

use ember_audio::{Audio, PlayParams};
use ember_core::actions::{ActionMap, ActionSet};
use ember_core::assets::AssetSource;
use ember_core::project::SimulationSettings;
use ember_core::save::{SaveBackend, SaveSystem};
use ember_core::scene::SceneFile;
use ember_core::time::FixedStepper;
use ember_core::{AudioListener, AudioSource, Camera, EntityId, Script, World, world::Uid};
use spark::Value;

use crate::bindings::ensure_clip;
use crate::scripts::{Hook, ScriptDiagnostic, ScriptRuntime};
use crate::state::GameState;

/// Maximum passes of the lifecycle loop per frame (entities spawned by
/// `on_start` are started in the same frame, up to this depth).
const MAX_LIFECYCLE_PASSES: usize = 16;

/// A running game.
pub struct Simulation {
    /// Everything the game owns.
    pub state: GameState,
    scripts: ScriptRuntime,
    stepper: FixedStepper,
    settings: SimulationSettings,
    started: bool,
    audio_started: BTreeSet<EntityId>,
    scene_name: String,
}

impl std::fmt::Debug for Simulation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Simulation")
            .field("state", &self.state)
            .field("started", &self.started)
            .finish_non_exhaustive()
    }
}

impl Simulation {
    /// Builds a simulation for `scene`. Call [`Simulation::start`] before
    /// the first frame.
    pub fn new(
        scene: &SceneFile,
        assets: Arc<dyn AssetSource>,
        audio: Audio,
        settings: &SimulationSettings,
    ) -> Result<Self, String> {
        let world = scene.to_world().map_err(|e| e.to_string())?;
        let actions = load_input_actions(assets.as_ref(), &settings.input_actions)?;
        let mut state = GameState::new(world, scene.settings.clone(), assets, audio);
        state.actions = ActionSet::new(actions);
        let fixed = 1.0 / settings.fixed_hz.clamp(1.0, 1000.0);
        state.time.fixed_delta = fixed;
        state.physics.set_solver_substeps(settings.physics_substeps);
        let scripts = ScriptRuntime::new(settings.script_instruction_budget.max(1000))?;
        Ok(Self {
            state,
            scripts,
            stepper: FixedStepper::new(fixed, settings.max_steps_per_frame),
            settings: settings.clone(),
            started: false,
            audio_started: BTreeSet::new(),
            scene_name: scene.name.clone(),
        })
    }

    /// Loads a scene asset and builds a simulation for it.
    pub fn from_scene_path(
        path: &str,
        assets: Arc<dyn AssetSource>,
        audio: Audio,
        settings: &SimulationSettings,
    ) -> Result<Self, String> {
        let text = assets.read_string(path).map_err(|e| e.to_string())?;
        let scene = SceneFile::from_ron(&text).map_err(|e| format!("{path}: {e}"))?;
        Self::new(&scene, assets, audio, settings)
    }

    /// Replaces the save-game backend (the default keeps saves in memory)
    /// and loads the preferences from it. A preferences file that cannot be
    /// read is logged and replaced by defaults.
    pub fn set_save_backend(&mut self, backend: Arc<dyn SaveBackend>) {
        let location = backend.location();
        let (saves, warning) = SaveSystem::new(backend);
        self.state.saves = saves;
        if let Some(e) = warning {
            self.state.log.warn(
                "engine",
                format!("preferences in {location} could not be loaded ({e}); using defaults"),
            );
        }
    }

    /// Has [`Simulation::start`] run?
    pub fn is_started(&self) -> bool {
        self.started
    }

    /// Scene display name.
    pub fn scene_name(&self) -> &str {
        &self.scene_name
    }

    /// The script runtime (diagnostics, registry).
    pub fn scripts(&self) -> &ScriptRuntime {
        &self.scripts
    }

    /// Clears the per-script profiling counters ([`ScriptRuntime::stats`]).
    pub fn reset_script_stats(&mut self) {
        self.scripts.reset_stats();
    }

    /// Creates script instances, runs `on_start`, starts `play_on_start`
    /// audio and performs the initial physics sync.
    pub fn start(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        self.state.world.update_global_transforms();
        self.state.physics.sync_from_world(&self.state.world);
        self.process_lifecycle();
        self.sync_audio(0.0);
    }

    /// Advances one rendered frame by `real_dt` seconds of wall-clock time.
    pub fn frame(&mut self, real_dt: f64) {
        if !self.started {
            self.start();
        }
        self.state.debug_lines.clear();
        self.state.ui.clear();
        self.state.rumble_requests.clear();
        self.state.time.advance(real_dt);
        self.state.input.set_fixed_context(false);
        self.state.actions.update(&self.state.input);
        let steps = self.stepper.advance(self.state.time.delta);
        for _ in 0..steps {
            self.fixed_step();
        }
        if steps == 0 && self.state.time.delta <= 0.0 {
            // Gameplay time is stopped: edges belong to whatever runs in
            // `on_update` (a pause menu), not to the next fixed step.
            self.state.input.end_fixed_step();
        }
        self.state.time.fixed_alpha = self.stepper.alpha().clamp(0.0, 1.0);
        let dt = self.state.time.delta;
        self.scripts
            .call_all(&mut self.state, Hook::Update, &[Value::Float(dt)]);
        self.process_lifecycle();
        self.state.world.update_global_transforms();
        self.sync_audio(dt);
        self.state.input.end_frame();
        if let Some(path) = self.state.requested_scene.take() {
            self.switch_scene(&path);
        }
    }

    /// Runs `frames` frames of exactly `dt` seconds each (deterministic
    /// stepping for tests and the RPC `play.step` method).
    pub fn step_frames(&mut self, frames: u32, dt: f64) {
        for _ in 0..frames {
            self.frame(dt);
        }
    }

    fn fixed_step(&mut self) {
        let fixed = self.stepper.step();
        let state = &mut self.state;
        state.world.update_global_transforms();
        state.physics.sync_from_world(&state.world);
        state.physics.step(fixed as f32);
        state.physics.write_back(&mut state.world);
        state.input.set_fixed_context(true);
        state.actions.update(&state.input);
        let events = state.physics.drain_events();
        for ev in events {
            let hook = if ev.started {
                Hook::Collision
            } else {
                Hook::CollisionEnd
            };
            let mut targets: Vec<(EntityId, EntityId)> =
                vec![(ev.collider_a, ev.body_b), (ev.collider_b, ev.body_a)];
            if ev.body_a != ev.collider_a {
                targets.push((ev.body_a, ev.body_b));
            }
            if ev.body_b != ev.collider_b {
                targets.push((ev.body_b, ev.body_a));
            }
            for (target, other) in targets {
                if self.state.is_alive(target) && self.state.world.is_active(target) {
                    self.scripts
                        .call(&mut self.state, target, hook, &[Value::Entity(other.0)]);
                }
            }
        }
        self.scripts
            .call_all(&mut self.state, Hook::FixedUpdate, &[Value::Float(fixed)]);
        self.state.input.end_fixed_step();
        self.state.input.set_fixed_context(false);
    }

    /// Creates instances for new scripts, runs `on_start`, destroys pending
    /// entities (running `on_destroy`) and drops instances whose script was
    /// removed.
    fn process_lifecycle(&mut self) {
        for _ in 0..MAX_LIFECYCLE_PASSES {
            let mut changed = false;

            // Script components added, removed or swapped.
            let scripted: Vec<(EntityId, Script)> = {
                let mut v: Vec<(EntityId, Script)> = self
                    .state
                    .world
                    .ecs()
                    .query::<(&Uid, &Script)>()
                    .iter()
                    .filter(|(_, s)| !s.disabled && !s.path.is_empty())
                    .map(|(u, s)| (u.0, s.clone()))
                    .collect();
                v.sort_by_key(|(id, _)| *id);
                v
            };
            let wanted: BTreeSet<EntityId> = scripted.iter().map(|(id, _)| *id).collect();
            let stale: Vec<EntityId> = self
                .state
                .instances
                .keys()
                .filter(|id| !wanted.contains(id))
                .copied()
                .collect();
            for id in stale {
                self.scripts.call(&mut self.state, id, Hook::Destroy, &[]);
                self.state.instances.remove(&id);
                self.scripts.forget(id);
            }
            for (id, script) in &scripted {
                let swap = self
                    .state
                    .instances
                    .get(id)
                    .is_some_and(|slot| slot.path != script.path);
                if swap {
                    self.scripts.call(&mut self.state, *id, Hook::Destroy, &[]);
                    self.state.instances.remove(id);
                }
                if !self.state.instances.contains_key(id)
                    && !self.state.pending_destroy.contains(id)
                    && self.state.world.is_active(*id)
                {
                    self.scripts.instantiate(&mut self.state, *id, script);
                    changed = true;
                }
            }

            // on_start for instances that have not started.
            let to_start: Vec<EntityId> = self
                .state
                .instances
                .iter()
                .filter(|(id, s)| !s.started && self.state.world.is_active(**id))
                .map(|(id, _)| *id)
                .collect();
            for id in to_start {
                if let Some(slot) = self.state.instances.get_mut(&id) {
                    slot.started = true;
                }
                self.scripts.call(&mut self.state, id, Hook::Start, &[]);
                changed = true;
            }

            // play_on_start audio for new entities.
            let audio: Vec<(EntityId, AudioSource)> = self
                .state
                .world
                .ecs()
                .query::<(&Uid, &AudioSource)>()
                .iter()
                .filter(|(u, a)| a.play_on_start && !self.audio_started.contains(&u.0))
                .map(|(u, a)| (u.0, a.clone()))
                .filter(|(id, _)| self.state.world.is_active(*id))
                .collect();
            for (id, source) in audio {
                self.audio_started.insert(id);
                self.play_source(id, &source);
            }

            // Destruction.
            if !self.state.pending_destroy.is_empty() {
                changed = true;
                let roots: Vec<EntityId> = std::mem::take(&mut self.state.pending_destroy)
                    .into_iter()
                    .collect();
                let mut doomed: Vec<EntityId> = Vec::new();
                for r in roots {
                    if self.state.world.contains(r) {
                        doomed.push(r);
                        doomed.extend(self.state.world.descendants(r));
                    }
                }
                doomed.sort_unstable();
                doomed.dedup();
                for &id in &doomed {
                    self.scripts.call(&mut self.state, id, Hook::Destroy, &[]);
                }
                for &id in &doomed {
                    self.state.instances.remove(&id);
                    self.scripts.forget(id);
                    if let Some(v) = self.state.entity_voices.remove(&id) {
                        self.state.audio.stop(v);
                    }
                    self.audio_started.remove(&id);
                    let _ = self.state.world.despawn_one(id);
                }
            }

            if !changed {
                return;
            }
        }
        self.state.log.warn(
            "engine",
            "lifecycle did not settle (scripts keep spawning entities in on_start)",
        );
    }

    fn play_source(&mut self, id: EntityId, source: &AudioSource) {
        if source.path.is_empty() {
            return;
        }
        if let Err(e) = ensure_clip(&mut self.state, &source.path) {
            self.state
                .log
                .error(&source.path, format!("entity {id}: {e}"));
            return;
        }
        self.state.world.update_global_transforms();
        let pos = self.state.world.global_transform(id).translation();
        match self.state.audio.play(
            &source.path,
            PlayParams {
                volume: source.volume,
                pitch: source.pitch,
                looping: source.looping,
                position: source.spatial.then_some(pos),
                max_distance: source.max_distance,
            },
        ) {
            Ok(v) => {
                self.state.entity_voices.insert(id, v);
            }
            Err(e) => {
                self.state
                    .log
                    .error(&source.path, format!("entity {id}: {e}"));
            }
        }
    }

    /// The entity whose transform the audio listener follows: the first
    /// active entity with an [`AudioListener`], else the active camera.
    pub fn listener_entity(world: &World) -> Option<EntityId> {
        let mut listeners: Vec<EntityId> = world
            .ecs()
            .query::<(&Uid, &AudioListener)>()
            .iter()
            .map(|(u, _)| u.0)
            .filter(|id| world.is_active(*id))
            .collect();
        listeners.sort_unstable();
        listeners.first().copied().or_else(|| active_camera(world))
    }

    fn sync_audio(&mut self, dt: f64) {
        let state = &mut self.state;
        if let Some(l) = Self::listener_entity(&state.world) {
            let t = state.world.global_transform(l).to_transform();
            state.audio.set_listener(t.translation, t.rotation);
            // The listener volume is a separate factor from the
            // script-controlled master volume (`audio.set_master_volume`).
            let volume = state
                .world
                .get::<AudioListener>(l)
                .map(|listener| listener.volume)
                .unwrap_or(1.0);
            state.audio.set_listener_volume(volume);
        }
        let voices: Vec<(EntityId, ember_audio::VoiceId)> =
            state.entity_voices.iter().map(|(e, v)| (*e, *v)).collect();
        for (id, voice) in voices {
            if !state.audio.is_playing(voice) {
                state.entity_voices.remove(&id);
            } else if state.world.contains(id) {
                let pos = state.world.global_transform(id).translation();
                state.audio.set_voice_position(voice, pos);
            }
        }
        state.audio.update(dt);
    }

    fn switch_scene(&mut self, path: &str) {
        let text = match self.state.assets.read_string(path) {
            Ok(t) => t,
            Err(e) => {
                self.state
                    .log
                    .error("engine", format!("scene.load({path}): {e}"));
                return;
            }
        };
        let scene = match SceneFile::from_ron(&text) {
            Ok(s) => s,
            Err(e) => {
                self.state
                    .log
                    .error("engine", format!("scene.load({path}): {e}"));
                return;
            }
        };
        self.load_scene(&scene);
        self.state
            .log
            .info("engine", format!("loaded scene {path}"));
    }

    /// Replaces the running scene (instances are dropped without
    /// `on_destroy`, as when a game changes level).
    pub fn load_scene(&mut self, scene: &SceneFile) {
        self.state.audio.stop_all();
        self.state.entity_voices.clear();
        self.state.instances.clear();
        self.state.pending_destroy.clear();
        self.audio_started.clear();
        if let Err(e) = scene.load_into(&mut self.state.world) {
            self.state
                .log
                .error("engine", format!("cannot load scene: {e}"));
        }
        self.state.settings = scene.settings.clone();
        self.state.physics.clear();
        self.state.physics.set_gravity(scene.settings.gravity);
        self.stepper.reset();
        self.scene_name = scene.name.clone();
        self.started = false;
        self.start();
    }

    /// Destroys an entity and its descendants immediately: `on_destroy`
    /// runs, sounds stop and the entities are despawned. Returns the
    /// removed ids (empty if the entity does not exist).
    pub fn destroy_now(&mut self, id: EntityId) -> Vec<EntityId> {
        if !self.state.world.contains(id) {
            return Vec::new();
        }
        let mut removed = vec![id];
        removed.extend(self.state.world.descendants(id));
        self.state.destroy(id);
        self.process_lifecycle();
        self.state.world.update_global_transforms();
        removed
    }

    /// Recompiles a script from new source text and migrates its running
    /// instances (live hot reload; scene state is preserved).
    pub fn hot_reload(&mut self, path: &str, source: &str) -> Result<usize, Vec<ScriptDiagnostic>> {
        self.scripts.hot_reload(&mut self.state, path, source)
    }

    /// Re-reads every loaded script from the asset source and hot-reloads
    /// the ones whose text changed. Returns the reloaded paths.
    pub fn reload_changed_scripts(&mut self) -> Vec<String> {
        let mut reloaded = Vec::new();
        for path in self.scripts.loaded_paths() {
            let Ok(text) = self.state.assets.read_string(&path) else {
                continue;
            };
            if self.scripts.cached_source(&path) != Some(text.as_str())
                && self
                    .scripts
                    .hot_reload(&mut self.state, &path, &text)
                    .is_ok()
            {
                reloaded.push(path);
            }
        }
        reloaded
    }

    /// Captures the current world as a scene document.
    pub fn snapshot(&self) -> SceneFile {
        SceneFile::from_world(
            &self.state.world,
            self.scene_name.clone(),
            self.state.settings.clone(),
        )
    }

    /// Simulation settings in use.
    pub fn settings(&self) -> &SimulationSettings {
        &self.settings
    }
}

/// The camera used for the game view: the lowest-id active camera marked
/// `primary`, else the lowest-id active camera (inactive cameras are
/// ignored, see [`ember_core::activation`]).
pub fn active_camera(world: &World) -> Option<EntityId> {
    let mut cams: Vec<(EntityId, bool)> = world
        .ecs()
        .query::<(&Uid, &Camera)>()
        .iter()
        .map(|(u, c)| (u.0, c.primary))
        .filter(|(id, _)| world.is_active(*id))
        .collect();
    cams.sort_unstable_by_key(|(id, _)| *id);
    cams.iter()
        .find(|(_, p)| *p)
        .or_else(|| cams.first())
        .map(|(id, _)| *id)
}

/// Loads the input action map at `path`. An empty path or a missing file
/// means "no actions"; a malformed file is an error naming the file, line
/// and column.
pub fn load_input_actions(assets: &dyn AssetSource, path: &str) -> Result<ActionMap, String> {
    if path.is_empty() || !assets.exists(path) {
        return Ok(ActionMap::new());
    }
    let text = assets
        .read_string(path)
        .map_err(|e| format!("{path}: {e}"))?;
    ActionMap::from_ron(&text).map_err(|e| format!("{path}:{e}"))
}
