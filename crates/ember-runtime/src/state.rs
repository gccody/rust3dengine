//! [`GameState`]: everything a running game owns, and the host context type
//! passed to every Spark host function.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use ember_audio::{Audio, VoiceId};
use ember_core::actions::ActionSet;
use ember_core::assets::AssetSource;
use ember_core::glam::{Vec2, Vec3, Vec4};
use ember_core::input::InputState;
use ember_core::save::SaveSystem;
use ember_core::scene::{Prefab, SceneSettings};
use ember_core::time::Time;
use ember_core::{CollisionLayers, EntityId, World};
use ember_physics::{Physics, RayHit};

use crate::gamepad::RumbleRequest;
use crate::log::EngineLog;
use crate::messages::MessageStats;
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
    /// HUD commands recorded by scripts this frame.
    pub ui: Vec<crate::hud::UiCommand>,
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
    /// Scene requested via `scene.load`, applied at the end of the frame.
    pub requested_scene: Option<String>,
    /// Set by `game.quit()`.
    pub quit_requested: bool,
    pub(crate) instances: BTreeMap<EntityId, InstanceSlot>,
    pub(crate) pending_destroy: BTreeSet<EntityId>,
    pub(crate) prefab_cache: HashMap<String, Prefab>,
    pub(crate) last_hit: Option<RayHit>,
    /// Every hit of the last query (`physics.hit_*_at`).
    pub(crate) last_hits: Vec<RayHit>,
    /// The project's named collision layers.
    pub(crate) collision_layers: CollisionLayers,
    /// Voices started by each entity (several may overlap).
    pub(crate) entity_voices: BTreeMap<EntityId, Vec<VoiceId>>,
    pub(crate) model_cache: HashMap<String, crate::render::ModelLayout>,
    /// Animation clip libraries and the playback state of every animator.
    pub animation: crate::animation::Animations,
    /// Messages queued by scripts, delivered after the next `on_update`.
    pub(crate) messages: VecDeque<spark::Message>,
    pub(crate) message_stats: MessageStats,
    /// `(script path, message type)` pairs already warned about.
    pub(crate) message_warned: BTreeSet<(String, String)>,
    /// The queue overflowed since the last delivery (warned once).
    pub(crate) message_queue_overflowed: bool,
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
            actions: ActionSet::default(),
            saves: SaveSystem::default(),
            window: WindowState::default(),
            rumble_requests: Vec::new(),
            screen_size: Vec2::new(1280.0, 720.0),
            scale_factor: 1.0,
            cursor_locked: false,
            requested_scene: None,
            quit_requested: false,
            instances: BTreeMap::new(),
            pending_destroy: BTreeSet::new(),
            prefab_cache: HashMap::new(),
            last_hit: None,
            last_hits: Vec::new(),
            collision_layers: CollisionLayers::default(),
            entity_voices: BTreeMap::new(),
            model_cache: HashMap::new(),
            animation: crate::animation::Animations::default(),
            messages: VecDeque::new(),
            message_stats: MessageStats::default(),
            message_warned: BTreeSet::new(),
            message_queue_overflowed: false,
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

    /// Schedules an entity (and its descendants) for destruction at the end
    /// of the current frame.
    pub fn destroy(&mut self, id: EntityId) {
        if self.world.contains(id) {
            self.pending_destroy.insert(id);
        }
    }

    /// Loads (and caches) a prefab asset.
    pub fn prefab(&mut self, path: &str) -> Result<&Prefab, String> {
        if !self.prefab_cache.contains_key(path) {
            let text = self.assets.read_string(path).map_err(|e| e.to_string())?;
            let prefab = Prefab::from_ron(&text).map_err(|e| format!("{path}: {e}"))?;
            self.prefab_cache.insert(path.to_string(), prefab);
        }
        self.prefab_cache
            .get(path)
            .ok_or_else(|| format!("prefab `{path}` unavailable"))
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

    /// Reads a script export of a running instance.
    pub fn script_export(&self, id: EntityId, name: &str) -> Option<spark::Value> {
        self.instances
            .get(&id)?
            .instance
            .as_ref()?
            .get_export(name)
            .cloned()
    }

    /// All exports (name, value) of a running instance.
    pub fn script_exports(&self, id: EntityId) -> Vec<(String, spark::Value)> {
        let Some(inst) = self.instances.get(&id).and_then(|s| s.instance.as_ref()) else {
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

    /// Writes a script export of a running instance.
    pub fn set_script_export(
        &mut self,
        id: EntityId,
        name: &str,
        value: spark::Value,
    ) -> Result<(), String> {
        let slot = self
            .instances
            .get_mut(&id)
            .ok_or_else(|| format!("entity {id} has no running script"))?;
        let inst = slot.instance.as_mut().ok_or_else(|| {
            format!("entity {id}'s script is executing; access its fields directly")
        })?;
        inst.set_export(name, value).map_err(|e| e.to_string())
    }
}
