//! [`GameState`]: everything a running game owns, and the host context type
//! passed to every Spark host function.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use ember_audio::{Audio, VoiceId};
use ember_core::actions::ActionSet;
use ember_core::assets::AssetSource;
use ember_core::glam::{Vec2, Vec3, Vec4};
use ember_core::input::InputState;
use ember_core::prefab::PrefabCache;
use ember_core::save::SaveSystem;
use ember_core::scene::{Prefab, SceneSettings};
use ember_core::time::Time;
use ember_core::{CollisionLayers, EntityId, World};
use ember_physics::{Physics, RayHit};

use crate::gamepad::RumbleRequest;
use crate::log::EngineLog;
use crate::messages::MessageStats;
use crate::scene_manager::{AssetUploadQueue, AssetWatch, SceneState};
use crate::window_settings::WindowState;

/// A world-space debug line requested by a script this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DebugLine {
    /// Start point.
    pub a: Vec3,
    /// End point.
    pub b: Vec3,
    /// Linear RGBA color.
    pub color: Vec4,
}

/// A script instance attached to an entity. The instance is temporarily
/// taken out (`None`) while one of its hooks is executing; a script that
/// failed to load or compile keeps a slot without an instance (`failed`)
/// so it is not retried every frame.
pub(crate) struct InstanceSlot {
    /// Identifies the slot for its whole life (a call paused in the
    /// debugger, a running nested call), whatever happens to the order of
    /// the entity's scripts meanwhile.
    pub(crate) serial: u64,
    /// Position of the script in the entity's `Script` component list.
    pub(crate) source: usize,
    pub(crate) path: String,
    pub(crate) instance: Option<spark::Instance<GameState>>,
    pub(crate) started: bool,
    /// The script did not load or compile: no instance will appear.
    pub(crate) failed: bool,
    /// Interfaces the script implements (`module.spk#Name`): handles of
    /// those interfaces reach this slot.
    pub(crate) implements: Vec<String>,
}

impl InstanceSlot {
    /// Does a handle of the script (or interface) at `path` reach this
    /// slot?
    pub(crate) fn answers(&self, path: &str) -> bool {
        self.path == path || self.implements.iter().any(|i| i == path)
    }
}

/// A top-level variable of a running script instance (see
/// [`GameState::script_variables_at`]).
#[derive(Clone, Debug, PartialEq)]
pub struct ScriptVariable {
    /// Variable name.
    pub name: String,
    /// Declared type, as the script writes it.
    pub ty: String,
    /// Current value.
    pub value: spark::Value,
    /// Declared `export var` (edited in the inspector).
    pub exported: bool,
    /// Visible to other scripts (`pub` or `export`).
    pub public: bool,
    /// `var` (true) or `let` (false).
    pub mutable: bool,
}

/// A state machine of `ember/state_machine.spk` that a running script
/// keeps in a top-level variable (`var brain = fsm.start(Mode.Idle)`), as
/// [`GameState::state_machines`] reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct StateMachineView {
    /// The entity running the script.
    pub entity: EntityId,
    /// Position of the script in the entity's `Script` list.
    pub index: usize,
    /// The script's path.
    pub script: String,
    /// The variable holding the machine.
    pub variable: String,
    /// The machine's state and clock.
    pub machine: crate::library::MachineFields,
}

/// A signal emitted by a script, waiting to be delivered right after the
/// call that emitted it (see [`crate::signals`]).
#[derive(Clone, Debug)]
pub(crate) struct PendingSignal {
    /// The emitting entity.
    pub(crate) source: EntityId,
    /// The emitting script.
    pub(crate) script: String,
    /// The emitting entity's name when it emitted (it may be destroyed
    /// before the signal is delivered).
    pub(crate) source_name: String,
    /// The signal.
    pub(crate) signal: String,
    /// The values passed to `emit`.
    pub(crate) args: Vec<spark::Value>,
    /// Where it was emitted: the emitting code's stack, innermost first
    /// (empty when that code ran natively); the debugger shows it under
    /// the stack of a connected function.
    pub(crate) site: Vec<crate::scripts::DebugFrame>,
}

/// A connection made in code (`h.signal.connect(f)`), kept until the game
/// ends or either entity is destroyed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CodeConnection {
    pub(crate) source: EntityId,
    /// Script declaring the signal.
    pub(crate) script: String,
    pub(crate) signal: String,
    pub(crate) target: EntityId,
    /// Script declaring `function`.
    pub(crate) target_script: String,
    pub(crate) function: String,
    /// A connected function value (lambda): passed to `function` (its
    /// dispatcher) before the signal's values. Dropped when the target
    /// script is reloaded, since the value belongs to its old code.
    pub(crate) value: Option<spark::Value>,
}

/// A function called through a script handle whose call paused in the
/// debugger (see `scripts::debug`): the calling call waits for it, paused
/// at the handle call. Its instance is out of its slot meanwhile, like the
/// paused hook's in [`GameState::parked`].
pub(crate) struct NestedPause {
    /// Entity whose script the function belongs to.
    pub(crate) id: EntityId,
    /// Its slot ([`InstanceSlot::serial`]).
    pub(crate) serial: u64,
    /// Script path.
    pub(crate) path: String,
    /// The called `pub fn`.
    pub(crate) function: String,
    /// The script's instance.
    pub(crate) instance: spark::Instance<GameState>,
    /// The VM the call is paused on.
    pub(crate) vm: spark::Vm,
    /// [`GameState::current_entity`] of the calling code.
    pub(crate) caller_entity: Option<EntityId>,
}

/// Spare VMs for calls through script handles (one per nesting level), so
/// a handle call never re-enters the VM of the call that made it.
#[derive(Default)]
pub(crate) struct NestedVms {
    pub(crate) spare: Vec<spark::Vm>,
    /// Handle calls currently running inside each other.
    pub(crate) depth: usize,
    /// Instruction budget of each nested call.
    pub(crate) budget: Option<u64>,
}

/// The file name ending of prefab documents: strings ending in it are preloaded (see
/// [`GameState::preload_prefabs`]).
pub(crate) const PREFAB_SUFFIX: &str = ".prefab.ron";

/// Longest string [`GameState::preload_prefabs`] treats as a prefab path.
const MAX_PREFAB_NAME: usize = 1024;

/// The complete state of a running game.
pub struct GameState {
    /// The ECS world.
    pub world: World,
    /// Scene-level settings (gravity, environment).
    pub settings: SceneSettings,
    /// Physics simulation.
    pub physics: Physics,
    /// Audio output.
    pub audio: Audio,
    /// Input for the current frame.
    pub input: InputState,
    /// Frame timing.
    pub time: Time,
    /// Engine/script log.
    pub log: EngineLog,
    /// Asset source (project folder or packed bundle).
    pub assets: Arc<dyn AssetSource>,
    /// Debug lines requested this frame.
    pub debug_lines: Vec<DebugLine>,
    /// HUD commands of this frame: the immediate-mode `ui.*` drawing of the scripts, and
    /// (after the frame) the retained UI drawn around it.
    pub ui: Vec<crate::hud::UiCommand>,
    /// The retained UI: layout, interaction state, fonts and images.
    pub ui_system: crate::ui::UiSystem,
    /// Input actions (`input.ron`) with their per-frame and per-fixed-step
    /// state.
    pub actions: ActionSet,
    /// Save games and preferences.
    pub saves: SaveSystem,
    /// Window settings requested by scripts (applied by the window host).
    pub window: WindowState,
    /// Gamepad rumble requested by scripts this frame (drained by the host).
    pub rumble_requests: Vec<RumbleRequest>,
    /// Size of the game view in *logical* pixels (physical pixels divided by
    /// [`GameState::scale_factor`]), set by the host every frame. HUD
    /// coordinates, `ui.screen_size()` and the cursor position use this
    /// space, so a HUD keeps its physical size on HiDPI displays.
    pub screen_size: Vec2,
    /// Physical pixels per logical pixel of the game view (1 on standard
    /// displays, 2 on a typical HiDPI laptop), set by the host.
    pub scale_factor: f32,
    /// Scripts want the cursor hidden and locked for mouse-look.
    pub cursor_locked: bool,
    /// Where a script is taking text input (`input.begin_text_input`); the
    /// window host enables the input method (IME) while it is set (see
    /// [`crate::text_input`]).
    pub text_input: Option<crate::text_input::TextInputArea>,
    /// Scene requested via `scene.load`, applied at the end of the frame.
    pub requested_scene: Option<String>,
    /// Set by `game.quit()`.
    pub quit_requested: bool,
    /// Steam: off, the editor's simulated Steam or the real client
    /// ([`crate::steam`]); `steam.*` in scripts.
    pub steam: crate::steam::Steam,
    /// Online multiplayer ([`crate::net`]); `net.*` in scripts.
    pub net: crate::net::NetState,
    /// The editor's **Play From Here**: the player and the spot it starts
    /// on, kept until the first scene change (see [`PlayFrom`]).
    pub play_from: Option<PlayFrom>,
    /// Prefab documents and expansions (`world.instantiate`, scene loads).
    pub prefabs: PrefabCache,
    /// Decoded assets of an asynchronous scene load waiting for the GPU
    /// (drained by `SceneRenderer::upload_pending`).
    pub asset_uploads: AssetUploadQueue,
    pub(crate) scenes: SceneState,
    pub(crate) asset_watch: AssetWatch,
    /// Data assets scripts loaded (`data.load`).
    pub(crate) data: crate::bindings_data::DataCache,
    /// Outcome of the last finished background commit (`""` = success).
    pub(crate) save_error: String,
    /// The entity whose script hook is running (attributes sounds started
    /// by scripts to their entity).
    pub(crate) current_entity: Option<EntityId>,
    /// The entity whose script called `input.begin_text_input`: the input
    /// method closes when it is destroyed or deactivated.
    pub(crate) text_input_owner: Option<EntityId>,
    /// The entity whose script started each voice.
    pub(crate) voice_owners: HashMap<VoiceId, EntityId>,
    /// The script instances of every scripted entity, in the order of the
    /// entity's `Script` list (hooks run in ascending entity order, then
    /// list order).
    pub(crate) instances: BTreeMap<EntityId, Vec<InstanceSlot>>,
    /// Next [`InstanceSlot::serial`].
    pub(crate) next_serial: u64,
    /// The instance whose hook is paused in the script debugger (taken out
    /// of its slot like any running instance, see `scripts::debug`) with
    /// its slot's serial; kept here so its exports stay readable while the
    /// game is paused.
    pub(crate) parked: Option<(EntityId, u64, spark::Instance<GameState>)>,
    /// Functions called through script handles from the paused hook that
    /// paused themselves, outermost first (the innermost holds the
    /// debugger's stop).
    pub(crate) nested_paused: Vec<NestedPause>,
    /// Some script instance was created from a script that waits for
    /// signals (`wait_signal`): emitted signals must wake coroutines.
    /// Never cleared (it only saves a walk over the instances per signal).
    pub(crate) signal_waits: bool,
    /// Signals emitted and not yet delivered.
    pub(crate) signals: VecDeque<PendingSignal>,
    /// Connections made in code, in the order they were made.
    pub(crate) code_connections: Vec<CodeConnection>,
    /// Connection problems already warned about (once per play).
    pub(crate) connection_warned: BTreeSet<String>,
    /// VMs for calls through script handles.
    pub(crate) nested: NestedVms,
    /// Connected-function calls signals made this frame.
    pub(crate) signal_calls: usize,
    /// The last signal calls, for the debugger.
    pub(crate) signal_log: VecDeque<crate::signals::SignalRecord>,
    pub(crate) pending_destroy: BTreeSet<EntityId>,
    pub(crate) last_hit: Option<RayHit>,
    /// Every hit of the last query (`physics.hit_*_at`).
    pub(crate) last_hits: Vec<RayHit>,
    /// Wall-clock seconds the last physics step took: sync, step and
    /// write-back (`physics.step_ms()`).
    pub(crate) physics_step_seconds: f64,
    /// When the `on_fixed_update` hooks of the running fixed step started.
    pub(crate) fixed_hooks_started: Option<std::time::Instant>,
    /// Wall-clock seconds every script's `on_fixed_update` took in the last
    /// fixed step (`time.fixed_update_ms()`).
    pub(crate) fixed_hooks_seconds: f64,
    /// The project's named collision layers.
    pub(crate) collision_layers: CollisionLayers,
    /// Voices started by each entity (several may overlap).
    pub(crate) entity_voices: BTreeMap<EntityId, Vec<VoiceId>>,
    pub(crate) model_cache: HashMap<String, crate::render::ModelLayout>,
    /// Animation clip libraries and the playback state of every animator.
    pub animation: crate::animation::Animations,
    /// The navmesh, agents and obstacles ([`crate::navigation`]).
    pub navigation: crate::navigation::Navigation,
    /// Path followers and patrols ([`crate::paths`]).
    pub paths: crate::paths::Paths,
    /// Simulates the particle emitters ([`crate::particles`]).
    pub particles: crate::particles::ParticleSystem,
    /// State of the IK pass ([`crate::ik`]): smoothed feet and hips.
    pub ik: crate::ik::IkSystem,
    /// Sequence players ([`crate::sequencer`]).
    pub sequencer: crate::sequencer::Sequencer,
    /// Messages queued by scripts, delivered after the next `on_update`.
    pub(crate) messages: VecDeque<spark::Message>,
    pub(crate) message_stats: MessageStats,
    /// `(script path, message type)` pairs already warned about.
    pub(crate) message_warned: BTreeSet<(String, String)>,
    /// `send` calls (script, line, column, sending entity) already warned
    /// about for a target that is not set or was destroyed.
    pub(crate) send_warned: BTreeSet<(String, u32, u32, u64)>,
    /// The queue overflowed since the last delivery (warned once).
    pub(crate) message_queue_overflowed: bool,
    /// Static bodies scripts move (warned once each, see [`MovedStatics`]).
    pub(crate) moved_statics: MovedStatics,
    /// Parameter declarations of the custom shaders scripts set parameters of.
    pub(crate) shader_infos: crate::material_shaders::InfoCache,
}

/// A run started with the editor's **Play From Here**: `entity` (the player) starts with
/// its origin at `position` (world space). The editor moves it there before `on_start`;
/// when a script moved it away again while the game started (an older Spawn point
/// template placing the player on its pad), the engine puts it back once every
/// `on_start` has run, so the chosen spot always wins. Scripts ask
/// `game.play_from_here()` to skip their own start placement, title screens and intros.
///
/// A restart (the game loading the scene it runs, `scene.load(scene.current())`) starts
/// the player on the spot again when `keep_on_restart` is set (the editor's preference
/// "Restarts keep the Play From Here spot", on by default: Unreal's PIE from here does the
/// same); loading another scene ends it, as does a restart without it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayFrom {
    /// The player.
    pub entity: EntityId,
    /// The player's id in the scene file (the running world renumbers the scene's
    /// entities when persistent entities come along on a reload).
    pub scene_entity: EntityId,
    /// Where its origin starts (world space).
    pub position: Vec3,
    /// The start placement was checked (after the first `on_start` pass).
    pub placed: bool,
    /// A restart of the same scene starts on the spot again.
    pub keep_on_restart: bool,
}

impl std::fmt::Debug for GameState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GameState")
            .field("world", &self.world)
            .field("physics", &self.physics)
            .field("instances", &self.instances.len())
            .field("time", &self.time)
            .finish_non_exhaustive()
    }
}

impl GameState {
    /// A state around an existing world.
    pub fn new(
        world: World,
        settings: SceneSettings,
        assets: Arc<dyn AssetSource>,
        audio: Audio,
    ) -> Self {
        let prefabs = PrefabCache::new(assets.clone());
        let mut physics = Physics::new(settings.gravity);
        physics.set_mesh_provider(Box::new(crate::physics_meshes::AssetMeshProvider::new(
            assets.clone(),
        )));
        Self {
            world,
            settings,
            physics,
            audio,
            input: InputState::new(),
            time: Time::default(),
            log: EngineLog::default(),
            assets,
            debug_lines: Vec::new(),
            ui: Vec::new(),
            ui_system: crate::ui::UiSystem::default(),
            actions: ActionSet::default(),
            saves: SaveSystem::default(),
            window: WindowState::default(),
            rumble_requests: Vec::new(),
            screen_size: Vec2::new(1280.0, 720.0),
            scale_factor: 1.0,
            cursor_locked: false,
            text_input: None,
            save_error: String::new(),
            requested_scene: None,
            quit_requested: false,
            play_from: None,
            steam: crate::steam::Steam::default(),
            net: crate::net::NetState::default(),
            prefabs,
            asset_uploads: AssetUploadQueue::default(),
            scenes: SceneState::default(),
            asset_watch: AssetWatch::default(),
            data: crate::bindings_data::DataCache::default(),
            current_entity: None,
            text_input_owner: None,
            voice_owners: HashMap::new(),
            instances: BTreeMap::new(),
            next_serial: 1,
            parked: None,
            nested_paused: Vec::new(),
            signal_waits: false,
            signals: VecDeque::new(),
            code_connections: Vec::new(),
            connection_warned: BTreeSet::new(),
            nested: NestedVms::default(),
            signal_calls: 0,
            signal_log: VecDeque::new(),
            pending_destroy: BTreeSet::new(),
            last_hit: None,
            last_hits: Vec::new(),
            physics_step_seconds: 0.0,
            fixed_hooks_started: None,
            fixed_hooks_seconds: 0.0,
            collision_layers: CollisionLayers::default(),
            entity_voices: BTreeMap::new(),
            model_cache: HashMap::new(),
            animation: crate::animation::Animations::default(),
            navigation: crate::navigation::Navigation::default(),
            paths: crate::paths::Paths::default(),
            particles: crate::particles::ParticleSystem::new(),
            ik: crate::ik::IkSystem::default(),
            sequencer: crate::sequencer::Sequencer::default(),
            messages: VecDeque::new(),
            message_stats: MessageStats::default(),
            message_warned: BTreeSet::new(),
            send_warned: BTreeSet::new(),
            message_queue_overflowed: false,
            moved_statics: MovedStatics::default(),
            shader_infos: crate::material_shaders::InfoCache::default(),
        }
    }

    /// Cumulative message counters (see [`crate::messages`]).
    pub fn message_stats(&self) -> MessageStats {
        self.message_stats
    }

    /// Number of messages waiting for delivery.
    pub fn pending_messages(&self) -> usize {
        self.messages.len()
    }

    /// Returns `true` if the entity exists and is not scheduled for
    /// destruction.
    pub fn is_alive(&self, id: EntityId) -> bool {
        if !self.world.contains(id) {
            return false;
        }
        if self.pending_destroy.is_empty() {
            return true;
        }
        // Children of an entity scheduled for destruction die with it.
        let mut cursor = Some(id);
        let mut depth = 0;
        while let Some(c) = cursor {
            if self.pending_destroy.contains(&c) {
                return false;
            }
            depth += 1;
            if depth > 1024 {
                break;
            }
            cursor = self.world.parent(c);
        }
        true
    }

    /// The entities scheduled for destruction and their descendants (empty
    /// almost always, and then cheap).
    pub fn doomed_entities(&self) -> ember_core::IdSet {
        let mut out = ember_core::IdSet::default();
        for &id in &self.pending_destroy {
            if self.world.contains(id) && out.insert(id) {
                out.extend(self.world.descendants(id));
            }
        }
        out
    }

    /// Schedules an entity (and its descendants) for destruction at the end
    /// of the current frame.
    pub fn destroy(&mut self, id: EntityId) {
        if self.world.contains(id) {
            self.pending_destroy.insert(id);
        }
    }

    /// Loads (and caches) a prefab document.
    pub fn prefab(&mut self, path: &str) -> Result<Arc<Prefab>, String> {
        self.prefabs.load(path).map_err(|e| e.to_string())
    }

    /// Loads and expands, ahead of their first `world.instantiate`, the prefabs named by
    /// `names` (strings ending in [`PREFAB_SUFFIX`]: a script's string constants, a
    /// script field's value). Reading and parsing a prefab cost more than copying it
    /// into the world (0.27–0.32 ms of a Truck Town vehicle's 0.53–0.59 ms first spawn),
    /// so the scene start pays it instead of the frame that spawns. Names that do not
    /// load are skipped: a script may name a prefab it never spawns, and the spawn
    /// reports what is wrong.
    pub(crate) fn preload_prefabs<'a>(&mut self, names: impl IntoIterator<Item = &'a str>) {
        for name in names {
            if name.ends_with(PREFAB_SUFFIX) && name.len() <= MAX_PREFAB_NAME {
                let _ = self.prefabs.expand(name);
            }
        }
    }

    /// Spawns a plain (unlinked) copy of a prefab with nested prefabs
    /// expanded, its root at `position` with the prefab's rotation and
    /// scale. Returns the root.
    pub fn instantiate_prefab(&mut self, path: &str, position: Vec3) -> Result<EntityId, String> {
        let expanded = self.prefabs.expand(path).map_err(|e| e.to_string())?;
        let mut t = expanded
            .root()
            .and_then(|r| r.record.transform)
            .unwrap_or_default();
        t.translation = position;
        let id = self
            .prefabs
            .instantiate(&mut self.world, path, None, Some(t), false)
            .map_err(|e| e.to_string())?;
        Ok(id)
    }

    /// Starts text input for the entity whose hook is running.
    pub(crate) fn begin_text_input(&mut self, area: crate::text_input::TextInputArea) {
        self.text_input = Some(area);
        self.text_input_owner = self.current_entity;
    }

    /// Stops text input and drops any half-composed text.
    pub(crate) fn end_text_input(&mut self) {
        self.text_input = None;
        self.text_input_owner = None;
        self.input.set_composition("", None);
    }

    /// Stops text input whose requesting entity was destroyed or
    /// deactivated (a text field must not keep the input method open after
    /// the menu that owned it is gone).
    pub(crate) fn release_orphaned_text_input(&mut self) {
        if self.text_input.is_some()
            && let Some(owner) = self.text_input_owner
            && !self.world.is_active(owner)
        {
            self.end_text_input();
        }
    }

    /// Attributes a voice started by a script to the entity whose hook is
    /// running, so that a scene change stops it unless that entity is
    /// persistent.
    pub(crate) fn track_voice(&mut self, voice: VoiceId) {
        if let Some(e) = self.current_entity {
            self.voice_owners.insert(voice, e);
        }
    }

    /// The named collision layers scripts resolve with `physics.layer`.
    pub fn collision_layers(&self) -> &CollisionLayers {
        &self.collision_layers
    }

    /// Replaces the named collision layers (the project's
    /// `simulation.collision_layers`).
    pub fn set_collision_layers(&mut self, layers: CollisionLayers) {
        self.collision_layers = layers;
    }

    /// Records the result of a single-hit query for the `physics.hit_*`
    /// accessors.
    pub(crate) fn set_hit(&mut self, hit: Option<RayHit>) {
        self.last_hit = hit;
        self.last_hits.clear();
        self.last_hits.extend(hit);
    }

    /// Entities that currently run a script.
    pub fn scripted_entities(&self) -> Vec<EntityId> {
        self.instances.keys().copied().collect()
    }

    /// Path of the first script running on an entity.
    pub fn script_path(&self, id: EntityId) -> Option<&str> {
        self.instances
            .get(&id)
            .and_then(|slots| slots.first())
            .map(|s| s.path.as_str())
    }

    /// Paths of every script running on an entity, in run order.
    pub fn script_paths(&self, id: EntityId) -> Vec<&str> {
        self.instances
            .get(&id)
            .map(|slots| slots.iter().map(|s| s.path.as_str()).collect())
            .unwrap_or_default()
    }

    /// The instance of a slot, also while its hook is paused in the
    /// debugger. `None` while a hook of it runs.
    fn slot_instance<'a>(
        &'a self,
        id: EntityId,
        slot: &'a InstanceSlot,
    ) -> Option<&'a spark::Instance<GameState>> {
        match slot.instance.as_ref() {
            Some(inst) => Some(inst),
            None => self
                .parked
                .as_ref()
                .filter(|(parked, serial, _)| *parked == id && *serial == slot.serial)
                .map(|(_, _, inst)| inst)
                .or_else(|| {
                    self.nested_paused
                        .iter()
                        .find(|n| n.id == id && n.serial == slot.serial)
                        .map(|n| &n.instance)
                }),
        }
    }

    /// The script instances of an entity in run order (those not running
    /// a hook right now).
    fn instances_of(&self, id: EntityId) -> impl Iterator<Item = &spark::Instance<GameState>> {
        self.instances
            .get(&id)
            .into_iter()
            .flatten()
            .filter_map(move |slot| self.slot_instance(id, slot))
    }

    /// Reads a script export of a running instance (the first of the
    /// entity's scripts that exports `name`).
    pub fn script_export(&self, id: EntityId, name: &str) -> Option<spark::Value> {
        self.instances_of(id)
            .find_map(|inst| inst.get_export(name))
            .cloned()
    }

    /// All exports (name, value) of an entity's running scripts, in run
    /// order (a name exported by two scripts is listed once, from the
    /// first).
    pub fn script_exports(&self, id: EntityId) -> Vec<(String, spark::Value)> {
        let mut out: Vec<(String, spark::Value)> = Vec::new();
        for inst in self.instances_of(id) {
            for e in inst.module().exports() {
                if out.iter().any(|(n, _)| *n == e.name) {
                    continue;
                }
                if let Some(v) = inst.get_export(&e.name) {
                    out.push((e.name.clone(), v.clone()));
                }
            }
        }
        out
    }

    /// The exports of the script at `index` of the entity's `Script` list,
    /// if it runs.
    pub fn script_exports_at(&self, id: EntityId, index: usize) -> Vec<(String, spark::Value)> {
        let Some(slot) = self
            .instances
            .get(&id)
            .and_then(|slots| slots.iter().find(|s| s.source == index))
        else {
            return Vec::new();
        };
        let Some(inst) = self.slot_instance(id, slot) else {
            return Vec::new();
        };
        inst.module()
            .exports()
            .iter()
            .filter_map(|e| {
                inst.get_export(&e.name)
                    .map(|v| (e.name.clone(), v.clone()))
            })
            .collect()
    }

    /// Writes a script export of a running instance (the first script of
    /// the entity that exports `name`), also while one of its hooks is
    /// paused in the debugger (the paused call continues with the new
    /// value).
    pub fn set_script_export(
        &mut self,
        id: EntityId,
        name: &str,
        value: spark::Value,
    ) -> Result<(), String> {
        self.instance_mut_with(id, |inst| inst.get_export(name).is_some())?
            .set_export(name, value)
            .map_err(|e| e.to_string())
    }

    /// Every top-level variable of the script at `index` of the entity's
    /// `Script` list, if it runs: exports, `pub var`s, private `var`s and
    /// `let`s, in declaration order with their current values (the
    /// inspector shows them live in play mode, Unity's debug inspector
    /// style). Constants folded at compile time are not variables.
    pub fn script_variables_at(&self, id: EntityId, index: usize) -> Vec<ScriptVariable> {
        let Some(slot) = self
            .instances
            .get(&id)
            .and_then(|slots| slots.iter().find(|s| s.source == index))
        else {
            return Vec::new();
        };
        let Some(inst) = self.slot_instance(id, slot) else {
            return Vec::new();
        };
        let module = inst.module();
        let interface = module.interface();
        module
            .globals()
            .iter()
            .filter_map(|g| {
                Some(ScriptVariable {
                    name: g.name.clone(),
                    ty: g.ty.to_string(),
                    value: inst.get_global(&g.name)?.clone(),
                    exported: g.exported,
                    public: g.exported || interface.variable(&g.name).is_some(),
                    mutable: g.mutable,
                })
            })
            .collect()
    }

    /// Every state machine of `ember/state_machine.spk` held in a
    /// top-level variable of a running script, by entity (ascending), script
    /// position and declaration order: the editor's live state machine view.
    pub fn state_machines(&self) -> Vec<StateMachineView> {
        let mut out = Vec::new();
        for (&id, slots) in &self.instances {
            for slot in slots {
                let Some(inst) = self.slot_instance(id, slot) else {
                    continue;
                };
                for g in inst.module().globals() {
                    let Some(machine) = inst
                        .get_global(&g.name)
                        .and_then(crate::library::machine_fields)
                    else {
                        continue;
                    };
                    out.push(StateMachineView {
                        entity: id,
                        index: slot.source,
                        script: slot.path.clone(),
                        variable: g.name.clone(),
                        machine,
                    });
                }
            }
        }
        out
    }

    /// Writes an export of the script at `index` of the entity's `Script`
    /// list.
    pub fn set_script_export_at(
        &mut self,
        id: EntityId,
        index: usize,
        name: &str,
        value: spark::Value,
    ) -> Result<(), String> {
        let serial = self
            .instances
            .get(&id)
            .and_then(|slots| slots.iter().find(|s| s.source == index))
            .map(|s| s.serial)
            .ok_or_else(|| format!("entity {id} runs no script at position {index}"))?;
        self.slot_instance_mut(id, serial)?
            .set_export(name, value)
            .map_err(|e| e.to_string())
    }

    /// Reads any top-level variable of a running instance, exported or not
    /// (`var` and `let`), from the first of the entity's scripts that has
    /// it. Tests and tools use it to observe script state that is not
    /// meant for the inspector, as Godot code reads any property of a node.
    pub fn script_global(&self, id: EntityId, name: &str) -> Option<spark::Value> {
        self.instances_of(id)
            .find_map(|inst| inst.get_global(name))
            .cloned()
    }

    /// Writes any mutable top-level variable (`var`, exported or not) of a
    /// running instance (the first of the entity's scripts that has it),
    /// also while one of its hooks is paused in the debugger; `int` values
    /// are accepted for `float` variables.
    ///
    /// # Errors
    ///
    /// No running script, no such variable, a `let` constant, or a value
    /// of the wrong type.
    pub fn set_script_global(
        &mut self,
        id: EntityId,
        name: &str,
        value: spark::Value,
    ) -> Result<(), String> {
        self.instance_mut_with(id, |inst| inst.get_global(name).is_some())?
            .set_global(name, value)
            .map_err(|e| e.to_string())
    }

    /// The first instance of an entity for which `has` holds (or its first
    /// instance), for writing, also while its hook is paused in the
    /// debugger.
    fn instance_mut_with(
        &mut self,
        id: EntityId,
        has: impl Fn(&spark::Instance<GameState>) -> bool,
    ) -> Result<&mut spark::Instance<GameState>, String> {
        let slots = self
            .instances
            .get(&id)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("entity {id} has no running script"))?;
        let serial = slots
            .iter()
            .find(|slot| self.slot_instance(id, slot).is_some_and(&has))
            .unwrap_or(&slots[0])
            .serial;
        self.slot_instance_mut(id, serial)
    }

    /// The instance of slot `serial` of an entity for writing, also while
    /// its hook is paused in the debugger.
    fn slot_instance_mut(
        &mut self,
        id: EntityId,
        serial: u64,
    ) -> Result<&mut spark::Instance<GameState>, String> {
        let slot = self
            .instances
            .get(&id)
            .and_then(|slots| slots.iter().find(|s| s.serial == serial))
            .ok_or_else(|| format!("entity {id} has no running script"))?;
        let (failed, path, running) = (slot.failed, slot.path.clone(), slot.instance.is_none());
        if !running {
            return self
                .slot_mut(id, serial)
                .and_then(|s| s.instance.as_mut())
                .ok_or_else(|| format!("entity {id} has no running script"));
        }
        // Out of its slot: paused in the debugger (the hook, or a function
        // called through a handle), or running now.
        if let Some(n) = self
            .nested_paused
            .iter_mut()
            .find(|n| n.id == id && n.serial == serial)
        {
            return Ok(&mut n.instance);
        }
        match self.parked.as_mut() {
            Some((parked, s, inst)) if *parked == id && *s == serial => Ok(inst),
            _ if failed => Err(format!("entity {id}'s script {path} failed to compile")),
            _ => Err(format!(
                "entity {id}'s script is executing; access its fields directly"
            )),
        }
    }

    /// The slot of entity `id` with serial `serial`.
    pub(crate) fn slot_mut(&mut self, id: EntityId, serial: u64) -> Option<&mut InstanceSlot> {
        self.instances
            .get_mut(&id)?
            .iter_mut()
            .find(|s| s.serial == serial)
    }

    /// A new [`InstanceSlot::serial`].
    pub(crate) fn new_serial(&mut self) -> u64 {
        let s = self.next_serial;
        self.next_serial += 1;
        s
    }
}

/// Warns once per entity when a script moves a Static rigid body step after
/// step (a moving platform left Static): physics teleports such a body
/// instead of moving it, so it carries nothing standing on it and the game
/// just looks broken. A single move (putting a static object somewhere once)
/// is fine and says nothing.
#[derive(Debug, Default)]
pub(crate) struct MovedStatics {
    /// Moved in the previous fixed step.
    last: BTreeSet<EntityId>,
    /// Already warned about.
    warned: BTreeSet<EntityId>,
}

impl MovedStatics {
    /// Nothing moved in the previous step (a step without moves has nothing to do).
    pub(crate) fn is_idle(&self) -> bool {
        self.last.is_empty()
    }

    /// Notes the static bodies moved in this fixed step; returns those moved in the
    /// previous step too that were not warned about yet (now marked warned).
    pub(crate) fn step(&mut self, moved: Vec<EntityId>) -> Vec<EntityId> {
        let moved: BTreeSet<EntityId> = moved.into_iter().collect();
        let warn: Vec<EntityId> = moved
            .iter()
            .copied()
            .filter(|id| self.last.contains(id) && self.warned.insert(*id))
            .collect();
        self.last = moved;
        warn
    }
}

/// The console warning for a Static body named `name` that a script moves.
pub(crate) fn moved_static_message(name: &str) -> String {
    format!(
        "\"{name}\" has a Static rigid body, but a script moves it every step. Static objects \
         are meant to stay put: moved by a script they jump from place to place, so they don't \
         carry the player or push things. Set its Rigid Body type to Kinematic (the inspector \
         offers a one-click fix)."
    )
}

#[cfg(test)]
mod moved_statics_tests {
    use super::*;

    #[test]
    fn warns_once_when_moved_in_consecutive_steps() {
        let (a, b) = (EntityId(1), EntityId(2));
        let mut m = MovedStatics::default();
        assert!(m.step(vec![a]).is_empty(), "one move is fine");
        assert!(m.step(vec![]).is_empty());
        assert!(m.is_idle());
        assert!(m.step(vec![a, b]).is_empty());
        assert_eq!(m.step(vec![a, a, b]), [a, b], "moved two steps in a row");
        assert!(m.step(vec![a, b]).is_empty(), "once each");
        assert!(moved_static_message("Mover").contains("\"Mover\" has a Static rigid body"));
    }
}
