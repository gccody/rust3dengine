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
/// taken out (`None`) while one of its hooks is executing.
pub(crate) struct InstanceSlot {
    pub(crate) path: String,
    pub(crate) instance: Option<spark::Instance<GameState>>,
    pub(crate) started: bool,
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
    /// Prefab documents and expansions (`world.instantiate`, scene loads).
    pub prefabs: PrefabCache,
    /// Decoded assets of an asynchronous scene load waiting for the GPU
    /// (drained by `SceneRenderer::upload_pending`).
    pub asset_uploads: AssetUploadQueue,
    pub(crate) scenes: SceneState,
    pub(crate) asset_watch: AssetWatch,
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
    pub(crate) instances: BTreeMap<EntityId, InstanceSlot>,
    /// The instance whose hook is paused in the script debugger (taken out
    /// of its slot like any running instance, see `scripts::debug`); kept
    /// here so its exports stay readable while the game is paused.
    pub(crate) parked: Option<(EntityId, spark::Instance<GameState>)>,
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
    /// Simulates the particle emitters ([`crate::particles`]).
    pub particles: crate::particles::ParticleSystem,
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
            prefabs,
            asset_uploads: AssetUploadQueue::default(),
            scenes: SceneState::default(),
            asset_watch: AssetWatch::default(),
            current_entity: None,
            text_input_owner: None,
            voice_owners: HashMap::new(),
            instances: BTreeMap::new(),
            parked: None,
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
            particles: crate::particles::ParticleSystem::new(),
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

    /// Script path running on an entity.
    pub fn script_path(&self, id: EntityId) -> Option<&str> {
        self.instances.get(&id).map(|s| s.path.as_str())
    }

    /// The script instance of an entity, also while its hook is paused in
    /// the debugger. `None` while a hook of it runs.
    fn instance_of(&self, id: EntityId) -> Option<&spark::Instance<GameState>> {
        match self.instances.get(&id)?.instance.as_ref() {
            Some(inst) => Some(inst),
            None => self
                .parked
                .as_ref()
                .filter(|(parked, _)| *parked == id)
                .map(|(_, inst)| inst),
        }
    }

    /// Reads a script export of a running instance.
    pub fn script_export(&self, id: EntityId, name: &str) -> Option<spark::Value> {
        self.instance_of(id)?.get_export(name).cloned()
    }

    /// All exports (name, value) of a running instance.
    pub fn script_exports(&self, id: EntityId) -> Vec<(String, spark::Value)> {
        let Some(inst) = self.instance_of(id) else {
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

    /// Writes a script export of a running instance, also while one of
    /// its hooks is paused in the debugger (the paused call continues with
    /// the new value).
    pub fn set_script_export(
        &mut self,
        id: EntityId,
        name: &str,
        value: spark::Value,
    ) -> Result<(), String> {
        self.instance_mut_of(id)?
            .set_export(name, value)
            .map_err(|e| e.to_string())
    }

    /// Reads any top-level variable of a running instance, exported or not
    /// (`var` and `let`). Tests and tools use it to observe script state
    /// that is not meant for the inspector, as Godot code reads any
    /// property of a node.
    pub fn script_global(&self, id: EntityId, name: &str) -> Option<spark::Value> {
        self.instance_of(id)?.get_global(name).cloned()
    }

    /// Writes any mutable top-level variable (`var`, exported or not) of a
    /// running instance, also while one of its hooks is paused in the
    /// debugger; `int` values are accepted for `float` variables.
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
        self.instance_mut_of(id)?
            .set_global(name, value)
            .map_err(|e| e.to_string())
    }

    /// The script instance of an entity for writing, also while its hook
    /// is paused in the debugger.
    fn instance_mut_of(&mut self, id: EntityId) -> Result<&mut spark::Instance<GameState>, String> {
        let slot = self
            .instances
            .get_mut(&id)
            .ok_or_else(|| format!("entity {id} has no running script"))?;
        match slot.instance.as_mut() {
            Some(inst) => Ok(inst),
            None => match self.parked.as_mut() {
                Some((parked, inst)) if *parked == id => Ok(inst),
                _ => Err(format!(
                    "entity {id}'s script is executing; access its fields directly"
                )),
            },
        }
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
