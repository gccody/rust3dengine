//! The game loop: physics, scripts, lifecycle and audio for one scene.
//!
//! Scene switches (`scene.load`, `scene.load_async`, [`Simulation::load_scene`])
//! are atomic and run `on_destroy`; persistent entities survive them. See
//! [`crate::scene_manager`].

use std::collections::BTreeSet;
use std::sync::Arc;

use ember_audio::{Audio, PlayParams};
use ember_core::assets::AssetSource;
use ember_core::project::SimulationSettings;
use ember_core::scene::SceneFile;
use ember_core::time::FixedStepper;
use ember_core::{
    AudioListener, AudioSource, Camera, CollisionLayers, EntityId, Script, World, world::Uid,
};
use spark::Value;

use crate::bindings::ensure_clip;
use crate::scene_manager::{PreparedScene, build_scene, carry_over, persistent_entities, renumber};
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
        let mut state = GameState::new(World::new(), scene.settings.clone(), assets, audio);
        let prepared = build_scene(scene, "", &mut state.prefabs)?;
        state.world = prepared.world;
        for w in prepared.warnings {
            state.log.warn("engine", w);
        }
        let fixed = 1.0 / settings.fixed_hz.clamp(1.0, 1000.0);
        state.time.fixed_delta = fixed;
        state.physics.set_solver_substeps(settings.physics_substeps);
        match CollisionLayers::new(&settings.collision_layers) {
            Ok(layers) => state.set_collision_layers(layers),
            Err(e) => {
                state.log.error(
                    "engine",
                    format!("simulation.collision_layers: {e}; using the default layers"),
                );
            }
        }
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
        let (scene, warnings) =
            SceneFile::from_ron_with_warnings(&text).map_err(|e| format!("{path}: {e}"))?;
        let mut sim = Self::new(&scene, assets, audio, settings)?;
        for w in warnings {
            sim.state.log.warn("engine", format!("{path}: {w}"));
        }
        sim.state.scenes.current = path.to_string();
        Ok(sim)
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
        self.state.time.advance(real_dt);
        let steps = self.stepper.advance(self.state.time.delta);
        for _ in 0..steps {
            self.fixed_step();
        }
        self.state.time.fixed_alpha = self.stepper.alpha().clamp(0.0, 1.0);
        // Render poses between the last two steps; scripts can read them
        // (`render_position`) in `on_update`, e.g. for follow cameras.
        self.state.world.update_global_transforms();
        self.state
            .physics
            .update_interpolation(&mut self.state.world, self.state.time.fixed_alpha as f32);
        let dt = self.state.time.delta;
        self.scripts
            .call_all(&mut self.state, Hook::Update, &[Value::Float(dt)]);
        self.process_lifecycle();
        self.state.world.update_global_transforms();
        self.sync_audio(dt);
        self.state.input.end_frame();
        if let Some(path) = self.state.requested_scene.take() {
            // A synchronous load wins over one in flight.
            self.state.cancel_scene_load();
            self.switch_scene(&path);
        } else if let Some(result) = self.state.poll_scene_job() {
            match result {
                Ok(prepared) => {
                    let path = prepared.path.clone();
                    self.apply_scene(prepared);
                    self.state
                        .log
                        .info("engine", format!("loaded scene {path}"));
                }
                Err(e) => {
                    self.state
                        .log
                        .error("engine", format!("scene.load_async: {e}"));
                }
            }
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
        let events = state.physics.drain_events();
        let impacts = state.physics.drain_impacts();
        let breaks = state.physics.drain_joint_breaks();
        for message in state.physics.drain_diagnostics() {
            state.log.error("physics", message);
        }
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
                if self.state.is_alive(target) {
                    self.scripts
                        .call(&mut self.state, target, hook, &[Value::Entity(other.0)]);
                }
            }
        }
        for impact in impacts {
            // The normal points from a to b: b is pushed along it, a against.
            let sides = [
                (
                    impact.collider_a,
                    impact.body_a,
                    impact.body_b,
                    -impact.normal,
                ),
                (
                    impact.collider_b,
                    impact.body_b,
                    impact.body_a,
                    impact.normal,
                ),
            ];
            for (collider, body, other, normal) in sides {
                let mut targets = vec![collider];
                if body != collider {
                    targets.push(body);
                }
                for target in targets {
                    if self.state.is_alive(target) {
                        let args = [
                            Value::Entity(other.0),
                            Value::Vec3(impact.point),
                            Value::Vec3(normal),
                            Value::Float(f64::from(impact.impulse)),
                        ];
                        self.scripts
                            .call(&mut self.state, target, Hook::Contact, &args);
                    }
                }
            }
        }
        for b in breaks {
            let mut targets = vec![b.joint];
            if b.body != b.joint {
                targets.push(b.body);
            }
            for target in targets {
                if self.state.is_alive(target) {
                    self.scripts.call(
                        &mut self.state,
                        target,
                        Hook::JointBreak,
                        &[Value::Entity(b.other.0)],
                    );
                }
            }
        }
        self.scripts
            .call_all(&mut self.state, Hook::FixedUpdate, &[Value::Float(fixed)]);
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
                .filter(|(_, s)| !s.started)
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
    /// entity with an [`AudioListener`], else the active camera.
    pub fn listener_entity(world: &World) -> Option<EntityId> {
        let mut listeners: Vec<EntityId> = world
            .ecs()
            .query::<(&Uid, &AudioListener)>()
            .iter()
            .map(|(u, _)| u.0)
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
        let audio = &state.audio;
        state.voice_owners.retain(|v, _| audio.is_playing(*v));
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
        let prepared =
            crate::scene_manager::prepare_scene(&self.state.assets, path, false, &|_| {});
        match prepared {
            Ok(prepared) => {
                self.apply_scene(prepared);
                self.state
                    .log
                    .info("engine", format!("loaded scene {path}"));
            }
            Err(e) => {
                self.state
                    .log
                    .error("engine", format!("scene.load({path}): {e}"));
            }
        }
    }

    /// Replaces the running scene with `scene` (as a game changing level):
    /// `on_destroy` runs for every script instance that goes away,
    /// persistent entities are kept, and the new scene starts. Atomic: if
    /// the scene cannot be built, the running scene is untouched and the
    /// error is returned (and logged).
    pub fn load_scene(&mut self, scene: &SceneFile) -> Result<(), String> {
        match build_scene(scene, "", &mut self.state.prefabs) {
            Ok(prepared) => {
                self.apply_scene(prepared);
                Ok(())
            }
            Err(e) => {
                self.state
                    .log
                    .error("engine", format!("cannot load scene: {e}"));
                Err(e)
            }
        }
    }

    /// Phase 2 of a scene switch (see [`crate::scene_manager`]).
    fn apply_scene(&mut self, prepared: PreparedScene) {
        let PreparedScene {
            path,
            name,
            settings,
            world: mut incoming,
            warnings,
            decoded: _,
            clips,
        } = prepared;
        let persistent = persistent_entities(&self.state.world);
        if !persistent.is_empty() {
            // Fresh ids above everything used so far, so ids held by
            // surviving scripts never name an entity of the new scene.
            let first = self.state.world.next_id().0;
            match renumber(&incoming, first)
                .and_then(|mut w| carry_over(&self.state.world, &mut w, &persistent).map(|()| w))
            {
                Ok(w) => incoming = w,
                Err(e) => {
                    self.state
                        .log
                        .error("engine", format!("cannot load scene {path}: {e}"));
                    return;
                }
            }
        }
        // on_destroy, once, for every instance that goes away (id order).
        let had_job = self.state.is_loading_scene();
        let doomed: Vec<EntityId> = self
            .state
            .instances
            .keys()
            .copied()
            .filter(|id| !persistent.contains(id))
            .collect();
        for &id in &doomed {
            self.scripts.call(&mut self.state, id, Hook::Destroy, &[]);
        }
        for id in doomed {
            self.state.instances.remove(&id);
            self.scripts.forget(id);
        }
        // Scene loads requested from `on_destroy` during a switch are
        // ignored.
        self.state.requested_scene = None;
        if !had_job {
            self.state.cancel_scene_load();
        }
        // Sounds of everything that goes away stop; persistent entities'
        // sounds (their audio sources and voices their scripts started)
        // keep playing.
        if persistent.is_empty() {
            self.state.audio.stop_all();
            self.state.entity_voices.clear();
            self.state.voice_owners.clear();
        } else {
            let state = &mut self.state;
            let stop: Vec<ember_audio::VoiceId> = state
                .entity_voices
                .iter()
                .filter(|(e, _)| !persistent.contains(e))
                .map(|(_, v)| *v)
                .chain(
                    state
                        .voice_owners
                        .iter()
                        .filter(|(_, e)| !persistent.contains(e))
                        .map(|(v, _)| *v),
                )
                .collect();
            for v in stop {
                state.audio.stop(v);
            }
            state.entity_voices.retain(|e, _| persistent.contains(e));
            state.voice_owners.retain(|_, e| persistent.contains(e));
        }
        // Sound clips the new scene does not use are freed (playing voices
        // keep their data); script-spawned model data too.
        let used = crate::scene_manager::scene_assets(&incoming).clips;
        for clip_path in self.state.audio.clip_paths() {
            if !used.contains(&clip_path) {
                self.state.audio.unload_clip(&clip_path);
                self.state.asset_watch.forget(&clip_path);
            }
        }
        self.state.model_cache.clear();
        for (clip_path, clip) in clips {
            self.state.audio.insert_clip(&clip_path, clip);
            self.state.watch_asset(&clip_path);
        }
        self.state
            .pending_destroy
            .retain(|e| persistent.contains(e));
        self.audio_started.retain(|e| persistent.contains(e));
        self.state.scenes.additive.clear();
        self.state.world = incoming;
        self.state.settings = settings;
        self.state.physics.clear();
        self.state.physics.set_gravity(self.state.settings.gravity);
        self.stepper.reset();
        self.scene_name = name;
        self.state.scenes.current = path;
        for w in warnings {
            self.state.log.warn("engine", w);
        }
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

    /// Hot reload: re-reads every changed asset the game loaded — scripts
    /// (recompiled, instances migrated), sound clips (playing voices finish
    /// with the old data), models spawned by scripts and prefabs (later
    /// `world.instantiate` calls use the new version) — and returns the
    /// changed paths. Assets that failed to load are retried once their
    /// file changes. Sources without modification times (packed games)
    /// never report changes. Hosts call this a few times per second.
    pub fn poll_asset_changes(&mut self) -> Vec<String> {
        let mut changed = self.reload_changed_scripts();
        let prefabs = self.state.prefabs.changed_paths();
        for p in &prefabs {
            self.state.prefabs.invalidate(p);
        }
        changed.extend(prefabs);
        let assets = self.state.assets.clone();
        let files = self.state.asset_watch.changed(assets.as_ref());
        let mut models_changed = false;
        for path in files {
            if self.state.model_cache.remove(&path).is_some() || path_is_model(&path) {
                models_changed = true;
            }
            if self.state.audio.has_clip(&path)
                || ember_core::assets::extension(&path)
                    .is_some_and(|e| matches!(e.as_str(), "wav" | "ogg" | "mp3" | "flac"))
            {
                self.state.audio.unload_clip(&path);
                if let Err(e) = ensure_clip(&mut self.state, &path) {
                    self.state.log.error(&path, format!("reload failed: {e}"));
                }
            }
            changed.push(path);
        }
        if models_changed {
            // Mesh colliders built from now on use the new geometry.
            self.state.physics.set_mesh_provider(Box::new(
                crate::physics_meshes::AssetMeshProvider::new(assets.clone()),
            ));
            self.state.physics.clear_mesh_cache();
        }
        for p in &changed {
            self.state.log.info("engine", format!("reloaded {p}"));
        }
        changed.sort();
        changed.dedup();
        changed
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

fn path_is_model(path: &str) -> bool {
    ember_core::assets::extension(path).is_some_and(|e| e == "glb" || e == "gltf")
}

/// The camera used for the game view: the lowest-id camera marked
/// `primary`, else the lowest-id camera.
pub fn active_camera(world: &World) -> Option<EntityId> {
    let mut cams: Vec<(EntityId, bool)> = world
        .ecs()
        .query::<(&Uid, &Camera)>()
        .iter()
        .map(|(u, c)| (u.0, c.primary))
        .collect();
    cams.sort_unstable_by_key(|(id, _)| *id);
    cams.iter()
        .find(|(_, p)| *p)
        .or_else(|| cams.first())
        .map(|(id, _)| *id)
}
