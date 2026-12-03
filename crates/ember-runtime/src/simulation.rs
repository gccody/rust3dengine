//! The game loop: physics, scripts, lifecycle and audio for one scene.
//!
//! Scene switches (`scene.load`, `scene.load_async`, [`Simulation::load_scene`])
//! are atomic and run `on_destroy`; persistent entities survive them. See
//! [`crate::scene_manager`].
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
//! discarded instead of being delivered to gameplay on resume, and the
//! fixed action layer is settled every paused frame
//! ([`ActionSet::settle`]) so a key pressed during the pause and held
//! through the resume is not a gameplay press either. A frame that merely
//! has a zero duration (time not stopped) keeps its edges for the next step.
//!
//! The frame action layer runs on unscaled time (hold and tap interactions
//! in menus keep working while the game is paused); the fixed layer on the
//! fixed step.
//!
//! ## Inactive entities
//!
//! Entities that are not active in the hierarchy
//! ([`ember_core::activation`]) receive no hooks: their scripts are not
//! instantiated (and `on_start` does not run) until they first become
//! active — even when an earlier `on_start` of the same lifecycle pass
//! deactivated them — and running instances pause, keeping their state.
//! Messages sent to inactive entities are dropped (see
//! [`crate::messages`]).
//!
//! ## Hot reload of input actions
//!
//! The action map (`input.ron`) is watched like other assets: an edit is
//! applied while the game runs, the player's runtime rebinding is kept on
//! top of the new defaults, and a malformed edit is reported and ignored.

use std::collections::BTreeSet;
use std::sync::Arc;

use ember_audio::Audio;
use ember_core::actions::{ActionMap, ActionSet};
use ember_core::assets::AssetSource;
use ember_core::project::SimulationSettings;
use ember_core::save::{SaveBackend, SaveSystem};
use ember_core::scene::SceneFile;
use ember_core::time::FixedStepper;
use ember_core::{
    AudioListener, AudioProjectSettings, AudioSource, Camera, CollisionLayers, EntityId, Script,
    World, world::Uid,
};
use spark::Value;

use crate::bindings::ensure_clip;
use crate::bindings_audio;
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
    /// Paused by the host (the editor's pause button).
    host_paused: bool,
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
        let actions = load_input_actions(assets.as_ref(), &settings.input_actions)?;
        let mut state = GameState::new(World::new(), scene.settings.clone(), assets, audio);
        let prepared = build_scene(scene, "", &mut state.prefabs)?;
        state.world = prepared.world;
        for w in prepared.warnings {
            state.log.warn("engine", w);
        }
        state.actions = ActionSet::new(actions);
        if !settings.input_actions.is_empty() {
            state.watch_asset(&settings.input_actions);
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
            host_paused: false,
        })
    }

    /// Records which scene file the running scene came from (what
    /// `scene.current()` returns), for hosts that build the simulation from
    /// an in-memory copy of a file, like the editor's play mode.
    pub fn set_scene_path(&mut self, path: &str) {
        self.state.scenes.current = path.to_string();
    }

    /// Loads a scene asset and builds a simulation for it.
    pub fn from_scene_path(
        path: &str,
        assets: Arc<dyn AssetSource>,
        audio: Audio,
        settings: &SimulationSettings,
    ) -> Result<Self, String> {
        let text = ember_core::scene::read_scene_text(assets.as_ref(), path)
            .map_err(|e| format!("{path}: {e}"))?;
        let (scene, warnings) =
            SceneFile::from_ron_with_warnings(&text).map_err(|e| format!("{path}: {e}"))?;
        let mut sim = Self::new(&scene, assets, audio, settings)?;
        for w in warnings {
            sim.state.log.warn("engine", format!("{path}: {w}"));
        }
        sim.state.scenes.current = path.to_string();
        Ok(sim)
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

    /// Applies the project's audio configuration (voice limit, streaming
    /// threshold, mixer buses). Call before [`Simulation::start`]; problems
    /// in the configuration are reported in the engine log.
    pub fn configure_audio(&mut self, settings: &AudioProjectSettings) {
        let config = bindings_audio::audio_config(settings);
        for warning in self.state.audio.configure(&config) {
            self.state.log.warn("audio", warning);
        }
    }

    /// Pauses or resumes the game from the host (the editor's pause). Game
    /// audio on pausable buses pauses immediately and resumes where it
    /// stopped; time scale 0 has the same effect on audio.
    pub fn set_paused(&mut self, paused: bool) {
        self.host_paused = paused;
        self.apply_audio_pause();
    }

    /// While the host keeps the game paused (no [`Simulation::frame`]
    /// runs), absorbs the input it forwarded: actions track what is held
    /// without edges, and per-frame edges, typed text and mouse motion are
    /// dropped, so nothing given to a paused game arrives as presses or text
    /// when it resumes. Call once per host frame while paused, from
    /// interactive hosts only (a scripted client that queues input and then
    /// steps a paused game wants that input delivered).
    pub fn absorb_paused_input(&mut self) {
        let state = &mut self.state;
        state.input.set_fixed_context(true);
        state.actions.settle(&state.input);
        state.input.set_fixed_context(false);
        state.actions.settle(&state.input);
        state.input.end_frame();
        state.input.end_fixed_step();
    }

    /// Paused by the host?
    pub fn is_paused(&self) -> bool {
        self.host_paused
    }

    fn apply_audio_pause(&mut self) {
        let paused = self.host_paused || self.state.time.time_scale <= 0.0;
        self.state.audio.set_game_paused(paused);
    }

    /// A snapshot of the audio system (voices, buses, clips).
    pub fn audio_state(&self) -> ember_audio::AudioState {
        self.state.audio.state()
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
        crate::navigation::start(&mut self.state);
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
        // UI input first: clicks on UI are captured before gameplay (scripts and input
        // actions) sees them, and the `on_ui_*` hooks run before this frame's updates.
        crate::ui::begin_frame(&mut self.state);
        let unscaled = self.state.time.unscaled_delta;
        self.update_actions(unscaled);
        if !self.state.ui_system.events().is_empty() {
            self.dispatch_ui_events();
            self.process_lifecycle();
        }
        let steps = self.stepper.advance(self.state.time.delta);
        for _ in 0..steps {
            self.fixed_step();
        }
        if steps == 0 && self.state.time.time_scale <= 0.0 {
            // Gameplay time is stopped: edges belong to whatever runs in
            // `on_update` (a pause menu), not to the next fixed step, and
            // keys held now are not gameplay presses when time resumes.
            self.state.input.end_fixed_step();
            self.state.input.set_fixed_context(true);
            let state = &mut self.state;
            match state.ui_system.unconsumed_input(&state.input) {
                Some(view) => state.actions.settle(&view),
                None => state.actions.settle(&state.input),
            }
            self.state.input.set_fixed_context(false);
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
        // Messages are delivered after the lifecycle pass (new entities have
        // run `on_start`, destroyed ones are gone); handlers may spawn or
        // destroy entities, which a second pass takes care of.
        if !self.state.messages.is_empty() && self.scripts.deliver_messages(&mut self.state) > 0 {
            self.process_lifecycle();
        }
        self.update_animation(dt);
        self.scripts
            .call_all(&mut self.state, Hook::LateUpdate, &[Value::Float(dt)]);
        self.process_lifecycle();
        self.state.world.update_global_transforms();
        // Particles spawn where their emitters end the frame.
        let unscaled = self.state.time.unscaled_delta;
        self.state
            .particles
            .update(&mut self.state.world, dt, unscaled);
        // Audio runs on real time, unclamped (a device kept playing through
        // a hitch): fades and menu sounds continue while the game is paused;
        // pausable buses freeze instead.
        self.sync_audio(real_dt);
        // The UI is laid out and drawn from the frame's final state.
        crate::ui::end_frame(&mut self.state);
        self.state.release_orphaned_text_input();
        self.state.input.end_frame();
        self.report_saves();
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

    /// Updates the input actions from the input the UI did not consume;
    /// `dt` is the time since the layer's previous update.
    fn update_actions(&mut self, dt: f64) {
        let state = &mut self.state;
        match state.ui_system.unconsumed_input(&state.input) {
            Some(view) => state.actions.update(&view, dt),
            None => state.actions.update(&state.input, dt),
        }
    }

    /// Logs the outcome of background save commits and recovered save
    /// problems (a damaged slot loaded from its backup).
    fn report_saves(&mut self) {
        let state = &mut self.state;
        for (slot, result) in state.saves.take_commit_results() {
            match result {
                Ok(()) => state.save_error.clear(),
                Err(e) => {
                    state
                        .log
                        .error("save", format!("save.commit_async(\"{slot}\") failed: {e}"));
                    state.save_error = format!("{slot}: {e}");
                }
            }
        }
        for warning in state.saves.take_warnings() {
            state.log.warn("save", warning);
        }
    }

    /// Delivers this frame's UI events to the `on_ui_*` hooks: each goes to the element's own
    /// script if it defines the hook, otherwise to the nearest ancestor whose script does.
    fn dispatch_ui_events(&mut self) {
        use crate::ui::UiEvent;
        let events = self.state.ui_system.events().to_vec();
        for ev in events {
            let (hook, args) = match &ev {
                UiEvent::Click(e) => (Hook::UiClick, vec![Value::Entity(e.0)]),
                UiEvent::Hover(e, on) => {
                    (Hook::UiHover, vec![Value::Entity(e.0), Value::Bool(*on)])
                }
                UiEvent::ValueChanged(e, v) => (
                    Hook::UiValueChanged,
                    vec![Value::Entity(e.0), Value::Float(f64::from(*v))],
                ),
                UiEvent::TextChanged(e, t) => {
                    (Hook::UiTextChanged, vec![Value::Entity(e.0), Value::str(t)])
                }
                UiEvent::Submit(e, t) => (Hook::UiSubmit, vec![Value::Entity(e.0), Value::str(t)]),
                UiEvent::Focus(e, on) => {
                    (Hook::UiFocus, vec![Value::Entity(e.0), Value::Bool(*on)])
                }
                UiEvent::Cancel(e) => (Hook::UiCancel, vec![Value::Entity(e.0)]),
            };
            let mut target = Some(ev.entity());
            let mut depth = 0;
            while let Some(t) = target {
                if depth > 256 || !self.state.is_alive(t) {
                    break;
                }
                if self.scripts.has_hook(&self.state, t, hook) {
                    self.scripts.call(&mut self.state, t, hook, &args);
                    break;
                }
                target = self.state.world.parent(t);
                depth += 1;
            }
        }
    }

    /// Advances the animators (after `on_update`, before global transforms are refreshed)
    /// and delivers the animation events they crossed to `on_animation_event`.
    fn update_animation(&mut self, dt: f64) {
        let events = crate::animation::update(&mut self.state, dt);
        if events.is_empty() {
            return;
        }
        for (id, name) in events {
            if self.state.is_alive(id) && self.state.world.is_active(id) {
                self.scripts.call(
                    &mut self.state,
                    id,
                    Hook::AnimationEvent,
                    &[Value::str(&name)],
                );
            }
        }
    }

    /// Moves the nav agents (after `on_fixed_update`, before the physics step, so
    /// character controllers and bodies they drive are simulated right away) and
    /// calls `on_destination_reached()` on the agents that arrived.
    fn update_navigation(&mut self, dt: f64) {
        let reached = crate::navigation::fixed_update(&mut self.state, dt);
        for id in reached {
            if self.state.is_alive(id) {
                self.scripts
                    .call(&mut self.state, id, Hook::DestinationReached, &[]);
            }
        }
    }

    /// One fixed step, in the order (like Unity's): `on_fixed_update` →
    /// navigation (agents moved, `on_destination_reached`) →
    /// physics sync → step → write-back → `on_collision` /
    /// `on_collision_end` / `on_contact` / `on_joint_break`.
    ///
    /// Scripts drive the step they precede: forces, kinematic targets and
    /// character moves set in `on_fixed_update` are simulated right away,
    /// and the write-back after the step is the last word on every body's
    /// pose, so all of them (kinematic platforms and characters too) are
    /// drawn interpolated between steps.
    fn fixed_step(&mut self) {
        let fixed = self.stepper.step();
        // Everything in a fixed step reads the fixed-step input layer.
        self.state.input.set_fixed_context(true);
        self.update_actions(fixed);
        self.scripts
            .call_all(&mut self.state, Hook::FixedUpdate, &[Value::Float(fixed)]);
        self.update_navigation(fixed);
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
                if self.state.is_alive(target) && self.state.world.is_active(target) {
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
                    if self.state.is_alive(target) && self.state.world.is_active(target) {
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
                if self.state.is_alive(target) && self.state.world.is_active(target) {
                    self.scripts.call(
                        &mut self.state,
                        target,
                        Hook::JointBreak,
                        &[Value::Entity(b.other.0)],
                    );
                }
            }
        }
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
                // An earlier `on_start` of this pass may have deactivated it
                // (a manager hiding its panels): it starts when it is first
                // active instead.
                if !self.state.is_alive(id) || !self.state.world.is_active(id) {
                    continue;
                }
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
                    bindings_audio::release_entity_voices(&mut self.state, id);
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
        // The voice starts at the entity's current world transform
        // (computed from its ancestors).
        if let Err(e) = bindings_audio::play_from_entity(
            &mut self.state,
            id,
            bindings_audio::EntitySound::Source,
        ) {
            self.state
                .log
                .error(&source.path, format!("entity {id}: {e}"));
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

    /// Keeps audio running while the host does not advance the game (the
    /// editor's pause): unpausable buses such as `ui` keep playing and
    /// finished sounds are reclaimed; game audio stays frozen.
    pub fn idle_audio(&mut self, real_dt: f64) {
        self.sync_audio(real_dt);
    }

    fn sync_audio(&mut self, dt: f64) {
        let dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
        self.apply_audio_pause();
        let state = &mut self.state;
        if let Some(l) = Self::listener_entity(&state.world) {
            let t = state.world.global_transform(l).to_transform();
            state.audio.set_listener(t.translation, t.rotation);
            let velocity = bindings_audio::body_velocity(state, l);
            state.audio.set_listener_velocity(velocity);
            // The listener volume is a separate factor from the
            // script-controlled master volume (`audio.set_master_volume`).
            let volume = state
                .world
                .get::<AudioListener>(l)
                .map(|listener| listener.volume)
                .unwrap_or(1.0);
            state.audio.set_listener_volume(volume);
        }
        bindings_audio::follow_entities(state);
        let audio = &state.audio;
        state.voice_owners.retain(|v, _| audio.is_playing(*v));
        state.audio.update(dt);
        for error in state.audio.take_errors() {
            state.log.error("audio", error);
        }
    }

    fn switch_scene(&mut self, path: &str) {
        let prepared = crate::scene_manager::prepare_scene(&self.state.assets, path, None, &|_| {});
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
        let survivors = persistent_entities(&self.state.world);
        // Persistent entities need fresh ids for the incoming scene above
        // everything used so far; refuse before anything runs if they would
        // not fit, so the running scene stays untouched.
        if !survivors.is_empty()
            && self
                .state
                .world
                .next_id()
                .0
                .checked_add(incoming.len() as u64 + survivors.len() as u64)
                .is_none_or(|end| end > EntityId::MAX.0)
        {
            self.state.log.error(
                "engine",
                format!("cannot load scene {path}: entity ids exhausted"),
            );
            return;
        }
        // on_destroy, once, for every instance that goes away (id order).
        // It runs before persistent entities are copied, so whatever it
        // changes on them (results saved to a game manager on level exit)
        // is carried over.
        let had_job = self.state.is_loading_scene();
        let doomed: Vec<EntityId> = self
            .state
            .instances
            .keys()
            .copied()
            .filter(|id| !survivors.contains(id))
            .collect();
        for &id in &doomed {
            self.scripts.call(&mut self.state, id, Hook::Destroy, &[]);
        }
        // Text input belongs to the scene that asked for it; the new scene
        // asks again (in `on_start`) if it wants it.
        self.state.end_text_input();
        let doomed_set: std::collections::HashSet<EntityId> = doomed.iter().copied().collect();
        for id in doomed {
            self.state.instances.remove(&id);
            self.scripts.forget(id);
        }
        // What survives is decided now (on_destroy may have marked or
        // spawned entities), except that entities whose scripts were just
        // destroyed never survive.
        let mut persistent: BTreeSet<EntityId> = persistent_entities(&self.state.world)
            .into_iter()
            .filter(|id| !doomed_set.contains(id))
            .collect();
        if !persistent.is_empty() {
            // Fresh ids above everything used so far, so ids held by
            // surviving scripts never name an entity of the new scene.
            let first = self.state.world.next_id().0;
            match renumber(&incoming, first)
                .and_then(|mut w| carry_over(&self.state.world, &mut w, &persistent).map(|()| w))
            {
                Ok(w) => incoming = w,
                Err(e) => {
                    // Only id exhaustion caused by on_destroy itself gets
                    // here: the switch goes on without persistent entities.
                    self.state.log.error(
                        "engine",
                        format!("scene {path}: persistent entities dropped: {e}"),
                    );
                    let kept: Vec<EntityId> = self
                        .state
                        .instances
                        .keys()
                        .copied()
                        .filter(|id| persistent.contains(id))
                        .collect();
                    for &id in &kept {
                        self.scripts.call(&mut self.state, id, Hook::Destroy, &[]);
                    }
                    for id in kept {
                        self.state.instances.remove(&id);
                        self.scripts.forget(id);
                    }
                    persistent.clear();
                }
            }
        }
        // Scene loads requested from `on_destroy` during a switch are
        // ignored.
        self.state.requested_scene = None;
        if !had_job {
            self.state.cancel_scene_load();
        }
        // Sounds of everything that goes away stop. Persistent voices
        // (music) and the sounds of persistent entities (their audio
        // sources and voices their scripts started) keep playing.
        {
            let state = &mut self.state;
            let keep: std::collections::HashSet<ember_audio::VoiceId> = state
                .entity_voices
                .iter()
                .filter(|(e, _)| persistent.contains(e))
                .flat_map(|(_, v)| v.iter().copied())
                .chain(
                    state
                        .voice_owners
                        .iter()
                        .filter(|(_, e)| persistent.contains(e))
                        .map(|(v, _)| *v),
                )
                .collect();
            state.audio.stop_scene_voices_except(&|v| keep.contains(&v));
            state.entity_voices.retain(|e, _| persistent.contains(e));
            state.voice_owners.retain(|_, e| persistent.contains(e));
        }
        // Scene-specific state of everything that goes away.
        self.state.messages.clear();
        self.state.navigation.reset();
        // Focus, hover and layout refer to the old scene's ids.
        self.state.ui_system.reset();
        self.state
            .animation
            .retain_players(|id| persistent.contains(&id));
        // Sound clips the new scene does not use are freed unless pinned
        // (`audio.keep_loaded`) or still playing; script-spawned model data
        // too.
        let used = crate::scene_manager::scene_assets(&incoming).clips;
        for clip_path in self.state.audio.loaded_clips() {
            if !used.contains(&clip_path)
                && !self.state.audio.is_clip_kept_loaded(&clip_path)
                && self.state.audio.unload_clip(&clip_path).is_ok()
            {
                self.state.asset_watch.forget(&clip_path);
            }
        }
        self.state.model_cache.clear();
        for (clip_path, clip) in clips {
            // A clip a surviving voice still plays keeps its loaded data.
            let _ = self.state.audio.insert_clip(&clip_path, clip);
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
            if path == self.settings.input_actions {
                self.reload_input_actions();
                changed.push(path);
                continue;
            }
            if self.state.model_cache.remove(&path).is_some() || path_is_model(&path) {
                models_changed = true;
            }
            if self.state.audio.has_clip(&path)
                || ember_core::assets::extension(&path)
                    .is_some_and(|e| matches!(e.as_str(), "wav" | "ogg" | "mp3" | "flac"))
            {
                let free = !self.state.audio.has_clip(&path)
                    || self.state.audio.unload_clip(&path).is_ok();
                if !free {
                    self.state.log.warn(
                        &path,
                        "changed while playing; the new version loads after a restart",
                    );
                } else if let Err(e) = ensure_clip(&mut self.state, &path) {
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

    /// Re-reads the action map after its file changed (see the module docs).
    fn reload_input_actions(&mut self) {
        let path = self.settings.input_actions.clone();
        match load_input_actions(self.state.assets.as_ref(), &path) {
            Ok(map) => {
                for warning in self.state.actions.replace_defaults(map) {
                    self.state.log.warn("engine", format!("{path}: {warning}"));
                }
            }
            Err(e) => {
                self.state
                    .log
                    .error("engine", format!("{e}; keeping the previous input actions"));
            }
        }
    }

    /// Re-reads every loaded script (and every script it imports) from the
    /// asset source and hot-reloads the scripts whose text or imports
    /// changed. Returns the reloaded paths.
    pub fn reload_changed_scripts(&mut self) -> Vec<String> {
        let mut reloaded = Vec::new();
        let assets = Arc::clone(&self.state.assets);
        for (path, text) in self.scripts.changed_scripts(assets.as_ref()) {
            if self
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
