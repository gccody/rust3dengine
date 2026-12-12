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
//! ## Debugging
//!
//! A hook can pause in the script debugger (see [`crate::scripts::Flow`]).
//! The frame is a queue of steps ([`flow`]) so that it can stop right after
//! the paused hook and continue later; while paused, [`Simulation::frame`]
//! does nothing, game audio is paused, and [`Simulation::debug_resume`]
//! continues or steps the script and then finishes the frame.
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

use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;

use ember_audio::Audio;
use ember_core::actions::{ActionMap, ActionSet};
use ember_core::assets::AssetSource;
use ember_core::project::SimulationSettings;
use ember_core::save::{SaveBackend, SaveSystem};
use ember_core::scene::SceneFile;
use ember_core::time::FixedStepper;
use ember_core::{
    AudioListener, AudioProjectSettings, AudioSource, Camera, CollisionLayers, EntityId, World,
    world::Uid,
};
use spark::{Resume, Value};

use crate::bindings::ensure_clip;
use crate::bindings_audio;
use crate::scene_manager::{PreparedScene, build_scene, carry_over, persistent_entities, renumber};
use crate::scripts::{
    CoroutineEntry, DebugPause, DebugScopes, DebugVar, Flow, Hook, ScriptDiagnostic, ScriptRuntime,
};
use crate::state::{DebugLine, GameState};

mod flow;
use flow::{Lifecycle, Step};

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
    /// Scenes switched to so far (see [`Simulation::scene_switches`]).
    scene_switches: u64,
    /// Paused by the host (the editor's pause button).
    host_paused: bool,
    /// The rest of the current frame (non-empty only while a hook is paused
    /// in the debugger, see [`flow`]).
    steps: VecDeque<Step>,
    /// Script changes saved while paused in the debugger, applied when the
    /// frame completes.
    pending_reloads: Vec<(String, String)>,
    /// The previous frame's HUD commands and debug lines: what is shown
    /// while a script is paused in the debugger (the paused frame has
    /// cleared its own lists and not drawn yet).
    shown_ui: Vec<crate::hud::UiCommand>,
    shown_lines: Vec<DebugLine>,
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
        crate::net::scene_loaded(&mut state, &BTreeSet::new());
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
        let budget = settings.script_instruction_budget.max(1000);
        let scripts = ScriptRuntime::new(budget)?;
        crate::signals::set_budget(&mut state, budget);
        Ok(Self {
            state,
            scripts,
            stepper: FixedStepper::new(fixed, settings.max_steps_per_frame),
            settings: settings.clone(),
            started: false,
            audio_started: BTreeSet::new(),
            scene_name: scene.name.clone(),
            scene_switches: 0,
            host_paused: false,
            steps: VecDeque::new(),
            pending_reloads: Vec::new(),
            shown_ui: Vec::new(),
            shown_lines: Vec::new(),
        })
    }

    /// Records which scene file the running scene came from (what
    /// `scene.current()` returns), for hosts that build the simulation from
    /// an in-memory copy of a file, like the editor's play mode.
    pub fn set_scene_path(&mut self, path: &str) {
        self.state.scenes.current = path.to_string();
    }

    /// Makes the game use `scene` instead of the file at `path` whenever it
    /// loads that scene (`scene.load`, `scene.load_async`). The editor's
    /// play mode passes the edited scene as it was when Play was pressed, so
    /// a game restarting itself with `scene.load(scene.current())` restarts
    /// what is being played, unsaved edits included, not the last saved
    /// file. Errors for an invalid path.
    pub fn set_scene_override(&mut self, path: &str, scene: SceneFile) -> Result<(), String> {
        let path = ember_core::assets::normalize_path(path).map_err(|e| e.to_string())?;
        self.state.scenes.overrides.insert(path, scene);
        Ok(())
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

    /// Moves the running game to another save-game backend without
    /// restarting it: the working save document and the preferences stay
    /// as the game has them, slots are read from and written to `backend`
    /// from now on (see [`ember_core::save::SaveSystem::set_backend`]).
    pub fn switch_save_backend(&mut self, backend: Arc<dyn SaveBackend>) {
        let location = backend.location();
        self.state.saves.set_backend(backend);
        self.state
            .log
            .info("engine", format!("save games now go to {location}"));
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
    ///
    /// Does nothing while a script is paused in the debugger: that frame is
    /// only suspended, and the rest of it (after the paused hook) must still
    /// see this frame's edges and text; they are cleared when it finishes.
    pub fn absorb_paused_input(&mut self) {
        if self.is_debug_paused() {
            return;
        }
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
        let paused =
            self.host_paused || self.state.time.time_scale <= 0.0 || self.scripts.is_paused();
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

    /// How many times the running scene was replaced (by
    /// [`Simulation::load_scene`] or a script's scene change). A host that
    /// sees it change during a frame knows the frame included loading, and
    /// starts the next frame's clock after it so loading time does not
    /// count as game time.
    pub fn scene_switches(&self) -> u64 {
        self.scene_switches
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
        self.queue_start();
        self.run();
    }

    /// Queues the work of [`Simulation::start`] in front of the step queue.
    fn queue_start(&mut self) {
        self.queue_start_then(None);
    }

    /// [`Simulation::queue_start`], followed by `then`.
    fn queue_start_then(&mut self, then: Option<Step>) {
        self.started = true;
        self.push_front(
            [
                Step::StartBegin,
                Step::Lifecycle(Lifecycle::new()),
                Step::StartEnd,
            ]
            .into_iter()
            .chain(then),
        );
    }

    /// Advances one rendered frame by `real_dt` seconds of wall-clock time.
    /// Does nothing while a script is paused in the debugger.
    pub fn frame(&mut self, real_dt: f64) {
        if self.is_debug_paused() {
            return;
        }
        let _scope = ember_core::profiler::scope("simulation");
        if !self.started {
            self.queue_start();
        }
        self.steps.extend([
            Step::FrameBegin { real_dt },
            Step::FixedSteps,
            Step::PreUpdate,
            Step::FrameEnd { real_dt },
        ]);
        self.run();
    }

    /// Drains the step queue; if a hook paused, game audio pauses with it,
    /// otherwise deferred script reloads are applied.
    fn run(&mut self) {
        if self.run_steps() == Flow::Paused {
            self.apply_audio_pause();
            return;
        }
        self.apply_pending_reloads();
    }

    /// Applies the script reloads deferred while a hook was paused (see
    /// [`Simulation::hot_reload`]). Called once no call is paused any more.
    /// Returns the paths it reloaded.
    fn apply_pending_reloads(&mut self) -> Vec<String> {
        let mut applied = Vec::new();
        for (path, source) in std::mem::take(&mut self.pending_reloads) {
            if self.reload_or_report(&path, &source) {
                applied.push(path);
            }
        }
        applied
    }

    /// Hot-reloads one script; a version that does not compile is reported
    /// in the log (the previous version keeps running) instead of being
    /// dropped silently. Returns whether it was reloaded.
    fn reload_or_report(&mut self, path: &str, source: &str) -> bool {
        match self.scripts.hot_reload(&mut self.state, path, source) {
            Ok(_) => {
                self.state.log.info("engine", format!("reloaded {path}"));
                true
            }
            Err(diags) => {
                let first = diags.first().map(|d| format!(": {d}")).unwrap_or_default();
                self.state.log.error(
                    "engine",
                    format!(
                        "{path} was not reloaded, the previous version keeps running ({} error(s){first})",
                        diags.len()
                    ),
                );
                false
            }
        }
    }

    /// The end of a frame: transforms, audio, UI drawing, input edges and
    /// scene switches.
    fn frame_end(&mut self, real_dt: f64) {
        self.state.world.update_global_transforms();
        // Particles spawn where their emitters end the frame. This runs only
        // when the frame finishes, so particles freeze while a script is
        // paused in the debugger. They collide with the physics world as the
        // last step left it.
        let (dt, unscaled) = (self.state.time.delta, self.state.time.unscaled_delta);
        self.state.particles.update_with(
            &mut self.state.world,
            dt,
            unscaled,
            Some(&self.state.physics),
        );
        // Audio runs on real time, unclamped (a device kept playing through
        // a hitch): fades and menu sounds continue while the game is paused;
        // pausable buses freeze instead.
        self.sync_audio(real_dt);
        // The UI is laid out and drawn from the frame's final state.
        crate::ui::end_frame(&mut self.state);
        self.state.release_orphaned_text_input();
        self.state.input.end_frame();
        self.report_saves();
        // Despawns, this peer's networked state and what scripts sent leave now.
        crate::net::end_frame(&mut self.state);
        // Steam's callbacks (leaderboard answers, the overlay opening) and
        // what it has to say.
        self.state.steam.update();
        for (warning, line) in self.state.steam.take_log() {
            if warning {
                self.state.log.warn("steam", line);
            } else {
                self.state.log.info("steam", line);
            }
        }
        if let Some(path) = self.state.requested_scene.take() {
            // A synchronous load wins over one in flight.
            self.state.cancel_scene_load();
            self.switch_scene(&path);
        } else if let Some(result) = self.state.poll_scene_job() {
            match result {
                Ok(prepared) => self.apply_scene(prepared, true),
                Err(e) => {
                    self.state
                        .log
                        .error("engine", format!("scene.load_async: {e}"));
                }
            }
        }
    }

    /// The HUD commands to show: the last frame's, also while a script is
    /// paused in the middle of the next one.
    pub fn hud_commands(&self) -> &[crate::hud::UiCommand] {
        if self.is_debug_paused() {
            &self.shown_ui
        } else {
            &self.state.ui
        }
    }

    /// The debug lines to show (like [`Simulation::hud_commands`]).
    pub fn debug_lines(&self) -> &[DebugLine] {
        if self.is_debug_paused() {
            &self.shown_lines
        } else {
            &self.state.debug_lines
        }
    }

    /// Keeps the finished frame's HUD and debug lines for display and
    /// clears the lists for the new frame (capacity is reused).
    pub(super) fn begin_frame_drawing(&mut self) {
        std::mem::swap(&mut self.shown_ui, &mut self.state.ui);
        std::mem::swap(&mut self.shown_lines, &mut self.state.debug_lines);
        self.state.ui.clear();
        self.state.debug_lines.clear();
    }

    // ------------------------------------------------------------ debugger

    /// Attaches or detaches the script debugger.
    pub fn set_debugging(&mut self, on: bool) {
        self.scripts.set_debugging(on);
    }

    /// Replaces the breakpoints of one script (attaching the debugger).
    ///
    /// # Errors
    /// Fails for line 0 or too many breakpoints.
    pub fn set_breakpoints(&mut self, path: &str, lines: &[u32]) -> Result<(), String> {
        self.scripts.set_breakpoints(path, lines)
    }

    /// Replaces the conditions, hit counts and logpoints of one script's
    /// breakpoints, by line.
    ///
    /// # Errors
    /// An invalid rule; nothing changes.
    pub fn set_breakpoint_rules(
        &mut self,
        path: &str,
        rules: &std::collections::BTreeMap<u32, crate::scripts::BreakpointRule>,
    ) -> Result<(), String> {
        self.scripts.set_breakpoint_rules(path, rules)
    }

    /// Every breakpoint, by script path.
    pub fn breakpoints(&self) -> std::collections::BTreeMap<String, Vec<u32>> {
        self.scripts.breakpoints()
    }

    /// Pause (instead of only logging) when a hook raises a runtime error.
    pub fn set_pause_on_error(&mut self, on: bool) {
        self.scripts.set_pause_on_error(on);
    }

    /// Pauses at the next script line a hook executes.
    pub fn request_debug_pause(&mut self) {
        self.scripts.request_pause();
    }

    /// Drops the paused call and the rest of its frame (the state they
    /// belong to is being replaced).
    fn abandon_paused_frame(&mut self, why: &str) {
        self.scripts.abandon_pause(&mut self.state, why);
        self.steps.clear();
        self.apply_audio_pause();
    }

    /// Is a script paused in the debugger (the frame stopped in a hook)?
    pub fn is_debug_paused(&self) -> bool {
        self.scripts.is_paused()
    }

    /// The paused hook: entity, script, reason and call stack.
    pub fn debug_pause(&self) -> Option<DebugPause> {
        self.scripts.pause_info(&self.state)
    }

    /// The suspended coroutines of `entity`'s scripts (every entity's
    /// when `None`), in entity, script and start order: what each waits
    /// for and where it stopped.
    pub fn debug_coroutines(&self, entity: Option<EntityId>) -> Vec<CoroutineEntry> {
        self.scripts.coroutines(&self.state, entity)
    }

    /// Locals of frame `frame` (0 = innermost) of the paused hook and the
    /// script's variables.
    ///
    /// # Errors
    /// Fails when nothing is paused or the frame does not exist.
    pub fn debug_scopes(&self, frame: usize) -> Result<DebugScopes, String> {
        self.scripts.debug_scopes(&self.state, frame)
    }

    /// Evaluates a watch expression in frame `frame` of the paused hook.
    ///
    /// # Errors
    /// Fails when nothing is paused or the expression cannot be evaluated.
    pub fn debug_watch(&mut self, frame: usize, expr: &str) -> Result<DebugVar, String> {
        self.scripts.debug_watch(&mut self.state, frame, expr)
    }

    /// Evaluates a watch expression against the script variables of
    /// `entity` while the game runs (live watches; read-only, see
    /// `ScriptRuntime::live_watch`).
    ///
    /// # Errors
    /// A script is paused, the entity runs no script, or the expression
    /// cannot be evaluated there.
    pub fn live_watch(&mut self, entity: EntityId, expr: &str) -> Result<DebugVar, String> {
        self.scripts.live_watch(&mut self.state, entity, expr)
    }

    /// Continues (or steps) the paused hook, then the rest of the frame.
    /// Returns `true` if a script paused again. Does nothing when no
    /// script is paused.
    ///
    /// Script changes saved while the hook was paused (a fix for the error
    /// it stopped on, typically) apply as soon as the paused call is over,
    /// *before* the rest of the frame runs: the other instances of the
    /// script run the fixed code instead of stopping on the same, already
    /// fixed error one after the other. Scripts changed on disk meanwhile
    /// are picked up at the same point.
    pub fn debug_resume(&mut self, how: Resume) -> bool {
        if !self.scripts.is_paused() {
            return false;
        }
        if self.scripts.resume(&mut self.state, how) == Flow::Paused {
            return true;
        }
        let applied = self.apply_pending_reloads();
        let assets = Arc::clone(&self.state.assets);
        for (path, text) in self.scripts.changed_scripts(assets.as_ref()) {
            // A reload handed over by the host wins over the file.
            if applied.contains(&path) {
                continue;
            }
            self.reload_or_report(&path, &text);
        }
        self.run();
        self.apply_audio_pause();
        self.is_debug_paused()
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

    /// The physics part of a fixed step (like Unity's order: after
    /// `on_fixed_update` and navigation): sync, step, write-back, and the
    /// `on_collision` / `on_collision_end` / `on_contact` / `on_joint_break`
    /// calls it causes, in order.
    ///
    /// Scripts drive the step they precede: forces, kinematic targets and
    /// character moves set in `on_fixed_update` are simulated right away,
    /// and the write-back after the step is the last word on every body's
    /// pose, so all of them (kinematic platforms and characters too) are
    /// drawn interpolated between steps.
    fn physics_step(&mut self, fixed: f64) -> Vec<flow::Call> {
        let state = &mut self.state;
        let started = std::time::Instant::now();
        {
            let _s = ember_core::profiler::scope("physics: global transforms");
            state.world.update_global_transforms();
        }
        // Entities destroyed this frame stay in the world until it ends, but
        // they are gone for scripts (`valid()` is false), so they no longer
        // collide in the fixed steps left in the frame.
        let doomed = state.doomed_entities();
        state.physics.sync_from_world_except(&state.world, &doomed);
        state.physics.step(fixed as f32);
        state.physics.write_back(&mut state.world);
        state.physics_step_seconds = started.elapsed().as_secs_f64();
        let events = state.physics.drain_events();
        let impacts = state.physics.drain_impacts();
        let breaks = state.physics.drain_joint_breaks();
        for message in state.physics.drain_diagnostics() {
            state.log.error("physics", message);
        }
        let moved = state.physics.take_moved_fixed();
        if !moved.is_empty() || !state.moved_statics.is_idle() {
            for id in state.moved_statics.step(moved) {
                let message = crate::state::moved_static_message(&state.world.name(id));
                state.log.warn("physics", message);
            }
        }
        let mut calls = Vec::new();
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
                calls.push(flow::Call::new(target, hook, vec![Value::Entity(other.0)]));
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
                    calls.push(flow::Call::new(
                        target,
                        Hook::Contact,
                        vec![
                            Value::Entity(other.0),
                            Value::Vec3(impact.point),
                            Value::Vec3(normal),
                            Value::Float(f64::from(impact.impulse)),
                        ],
                    ));
                }
            }
        }
        for b in breaks {
            let mut targets = vec![b.joint];
            if b.body != b.joint {
                targets.push(b.body);
            }
            for target in targets {
                calls.push(flow::Call::new(
                    target,
                    Hook::JointBreak,
                    vec![Value::Entity(b.other.0)],
                ));
            }
        }
        calls
    }

    /// Runs a lifecycle pass now (see [`flow`]), outside the frame and
    /// without pausing.
    fn process_lifecycle(&mut self) {
        self.run_nested(vec![Step::Lifecycle(Lifecycle::new())]);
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

    /// Play From Here: once the first `on_start` pass has run, puts the player back on
    /// the chosen spot when a script moved it away (see [`crate::state::PlayFrom`]).
    pub(crate) fn keep_play_from_spot(&mut self) {
        let Some(from) = self.state.play_from.as_mut() else {
            return;
        };
        if from.placed {
            return;
        }
        from.placed = true;
        let id = from.entity;
        if self.move_player_to_spot() {
            self.state.log.info(
                "engine",
                format!(
                    "Play From Here: {} was moved by a script at the start; put back on the chosen spot",
                    self.state.world.name(id)
                ),
            );
        }
    }

    /// Moves the Play From Here player onto its spot (keeping its parent);
    /// returns whether it had to move.
    fn move_player_to_spot(&mut self) -> bool {
        let Some(from) = self.state.play_from else {
            return false;
        };
        let (id, spot) = (from.entity, from.position);
        let world = &mut self.state.world;
        if !world.contains(id) || !spot.is_finite() {
            return false;
        }
        world.update_global_transforms();
        let now = world.compute_global_transform(id).translation();
        if now.distance(spot) <= 0.01 {
            return false;
        }
        let parent = world
            .parent(id)
            .map(|p| world.compute_global_transform(p).0);
        let Some(mut t) = world.get::<ember_core::Transform>(id).map(|t| *t) else {
            return false;
        };
        t.translation = match parent {
            Some(p) => p.inverse().transform_point3(spot),
            None => spot,
        };
        let _ = world.insert(id, t);
        world.update_global_transforms();
        true
    }

    fn switch_scene(&mut self, path: &str) {
        let prepared = match self.state.scenes.override_for(path).cloned() {
            Some(scene) => {
                let path = ember_core::assets::normalize_path(path).unwrap_or_default();
                build_scene(&scene, &path, &mut self.state.prefabs)
            }
            None => crate::scene_manager::prepare_scene(&self.state.assets, path, None, &|_| {}),
        };
        match prepared {
            Ok(prepared) => self.apply_scene(prepared, true),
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
                // A frame paused in the debugger belongs to the scene being
                // replaced: its paused call and the rest of it never run.
                if self.is_debug_paused() || !self.steps.is_empty() {
                    self.abandon_paused_frame("the scene was replaced");
                }
                self.apply_scene(prepared, false);
                self.run();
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

    /// Phase 2 of a scene switch (see [`crate::scene_manager`]). With
    /// `announce`, "loaded scene" is logged once the new scene started.
    fn apply_scene(&mut self, prepared: PreparedScene, announce: bool) {
        let PreparedScene {
            path,
            name,
            settings,
            world: mut incoming,
            warnings,
            decoded: _,
            clips,
        } = prepared;
        // Play From Here places the player in the scene it was chosen in
        // only, and again on a restart of that scene when asked to.
        let restart = self
            .state
            .play_from
            .filter(|f| f.keep_on_restart && path == self.state.scenes.current);
        self.state.play_from = None;
        let scene_ids = if restart.is_some() {
            incoming.entities()
        } else {
            Vec::new()
        };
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
        self.scene_switches += 1;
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
            crate::signals::forget_entity(&mut self.state, id);
            self.scripts.forget(id);
        }
        // What survives is decided now (on_destroy may have marked or
        // spawned entities), except that entities whose scripts were just
        // destroyed never survive.
        let mut renumbered_from: Option<u64> = None;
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
                Ok(w) => {
                    incoming = w;
                    renumbered_from = Some(first);
                }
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
                        crate::signals::forget_entity(&mut self.state, id);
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
        // Sequence players, their cache and camera belong to the old scene.
        self.state.sequencer.clear();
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
        let loaded = path.clone();
        self.state.scenes.current = path;
        if let Some(f) = restart {
            // The player's id in the restarted scene (renumbered in id
            // order when persistent entities came along).
            let entity = match renumbered_from {
                Some(first) => scene_ids
                    .iter()
                    .position(|&id| id == f.scene_entity)
                    .map(|i| EntityId(first + i as u64)),
                None => Some(f.scene_entity),
            };
            if let Some(entity) = entity.filter(|&e| self.state.world.contains(e)) {
                self.state.play_from = Some(crate::state::PlayFrom {
                    entity,
                    placed: false,
                    ..f
                });
                self.move_player_to_spot();
            }
        }
        crate::net::scene_loaded(&mut self.state, &persistent);
        for w in warnings {
            self.state.log.warn("engine", w);
        }
        // The new scene starts as part of whatever drains the step queue
        // (the frame, or `load_scene`).
        self.queue_start_then(announce.then(|| Step::Info(format!("loaded scene {loaded}"))));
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
        if self
            .scripts
            .paused_entity()
            .is_some_and(|p| removed.contains(&p))
        {
            // Its `on_destroy` runs on the instance as the call left it; the
            // rest of the frame runs with the next frame.
            self.scripts
                .abandon_pause(&mut self.state, "its entity was destroyed");
            self.apply_audio_pause();
        }
        self.state.destroy(id);
        self.process_lifecycle();
        self.state.world.update_global_transforms();
        removed
    }

    /// Calls a function of the first script of an entity that defines it
    /// (tools, tests and editor actions; it cannot pause in the debugger).
    /// Signals it emits are delivered before this returns.
    ///
    /// # Errors
    /// No script of the entity defines the function, or the call fails
    /// (the error is also logged like any script error).
    pub fn call_script_function(
        &mut self,
        id: EntityId,
        function: &str,
        args: &[Value],
    ) -> Result<Value, String> {
        let result = self
            .scripts
            .call_function(&mut self.state, id, function, args);
        if !self.state.signals.is_empty() {
            let pump = crate::signals::SignalPump::take(&mut self.state);
            self.run_nested(vec![Step::Signals(pump)]);
        }
        result
    }

    /// Recompiles a script from new source text and migrates its running
    /// instances (live hot reload; scene state is preserved).
    ///
    /// While a script is paused in the debugger the change is checked (and
    /// its errors returned) but applied only when the frame completes, so
    /// the paused call finishes with the code it started with; `Ok(0)` is
    /// returned then.
    pub fn hot_reload(&mut self, path: &str, source: &str) -> Result<usize, Vec<ScriptDiagnostic>> {
        if self.scripts.is_paused() {
            self.scripts
                .compile_in(self.state.assets.as_ref(), path, source)?;
            self.pending_reloads.retain(|(p, _)| p != path);
            self.pending_reloads
                .push((path.to_string(), source.to_string()));
            return Ok(0);
        }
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
        if !prefabs.is_empty() {
            // The prefabs the game had loaded are loaded again now (those that changed,
            // and those nesting them), not by the next `world.instantiate`.
            let loaded = self.state.prefabs.cached_paths();
            for p in &prefabs {
                self.state.prefabs.invalidate(p);
            }
            self.state
                .preload_prefabs(loaded.iter().chain(&prefabs).map(String::as_str));
        }
        changed.extend(prefabs);
        let assets = self.state.assets.clone();
        let files = self.state.asset_watch.changed(assets.as_ref());
        let mut models_changed = false;
        let mut data_changed = Vec::new();
        for path in files {
            if path == self.settings.input_actions {
                self.reload_input_actions();
                changed.push(path);
                continue;
            }
            if self.state.data.invalidate(&path) {
                data_changed.push(path.clone());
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
        // Scripts load changed data assets again (`on_data_changed`).
        for p in data_changed {
            self.scripts
                .call_all(&mut self.state, Hook::DataChanged, &[Value::str(&p)]);
        }
        changed.sort();
        changed.dedup();
        changed
    }

    /// A data asset was written by the host (the editor's inspector): the
    /// game drops its cached copy and, if a script had loaded it, every
    /// script's `on_data_changed(path)` runs now instead of at the next
    /// [`Simulation::poll_asset_changes`] (which then does not report it
    /// again). While the debugger holds a script paused only the cache is
    /// dropped. Returns whether a script had loaded the file.
    pub fn data_asset_changed(&mut self, path: &str) -> bool {
        self.state.asset_watch.forget(path);
        if !self.state.data.invalidate(path) {
            return false;
        }
        if !self.scripts.is_paused() {
            self.scripts
                .call_all(&mut self.state, Hook::DataChanged, &[Value::str(path)]);
        }
        true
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
        if self.scripts.is_paused() {
            // Picked up by the first poll after the debugger continues.
            return reloaded;
        }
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
