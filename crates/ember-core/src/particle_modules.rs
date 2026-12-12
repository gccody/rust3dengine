//! The module stack of a particle emitter: what an effect does, as an ordered list of
//! modules in stages (Niagara's emitter stack).
//!
//! **Why a stack.** A flat settings sheet answers "what can this emitter do", but not
//! "in which order": whether drag slows a particle before or after a gust pushes it, or a
//! speed limit clamps it before or after an attractor pulls, changes the effect. The stack
//! makes order and presence explicit: modules run top to bottom within their
//! [`ModuleStage`], each can be switched off without losing its settings, and some kinds
//! ([`ParticleModule::is_stackable`]) can be added several times (two forces, an
//! attractor and a vortex, layered turbulence).
//!
//! **Built-in modules keep their settings on the emitter.** The settings of the classic
//! modules (shape, lifetime, gravity, curves, collisions, trails, ...) stay the emitter's
//! own fields, so scripts, the GPU path and every existing scene keep working: a built-in
//! module in the stack only says *where* it runs and *whether* it is on. Stackable modules
//! carry their settings in the stack entry.
//!
//! **Backward compatible on disk.** An emitter saved without a stack (`modules` empty) has
//! the *canonical* stack: the required modules plus every built-in whose settings are in
//! use, in the order the simulation always ran them ([`ParticleEmitter::module_stack`]).
//! Such an emitter behaves exactly as before; editing its stack writes the list
//! ([`ParticleEmitter::materialize_modules`]). A built-in that is in use but missing from a
//! saved list is still run (in its canonical place at the end of its stage), so a script
//! setting gravity on an emitter whose stack never had gravity still works. Removing a
//! built-in resets its settings to neutral, so presence and settings never disagree.
//!
//! **Cheap at runtime.** [`ParticleEmitter::stage_modules`] walks the effective stack
//! without allocating (the simulation compiles each stage into a fixed array of operations
//! per update, see `ember_runtime::particles`), and a plain stack
//! ([`ParticleEmitter::has_plain_stack`]) is exactly the classic pipeline, which the GPU
//! path also runs.

use glam::{Vec3, Vec4};
use serde::{Deserialize, Serialize};

use crate::particles::{
    CollisionPlane, ParticleBurst, ParticleCurve, ParticleEmitter, ParticleGradient, ParticleMesh,
    ParticleNoise,
};

/// Most entries of an emitter's module stack.
pub const MAX_MODULES: usize = 32;

/// Where a module runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ModuleStage {
    /// Once per update for the emitter: how many particles are born.
    Emitter,
    /// Once per new particle, top to bottom: where it starts and with what.
    Spawn,
    /// Every particle every update, top to bottom: forces and velocity; then the particle
    /// moves.
    Update,
    /// After the particles moved: collisions and the sub-emitters their events fire.
    Events,
    /// How the particles look and are drawn.
    Render,
}

impl ModuleStage {
    /// Every stage, in the order they run.
    pub const ALL: [ModuleStage; 5] = [
        ModuleStage::Emitter,
        ModuleStage::Spawn,
        ModuleStage::Update,
        ModuleStage::Events,
        ModuleStage::Render,
    ];

    /// Heading shown in the stack.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Emitter => "Emitter",
            Self::Spawn => "Particle Spawn",
            Self::Update => "Particle Update",
            Self::Events => "Events",
            Self::Render => "Render",
        }
    }

    /// One line on what the stage does.
    #[must_use]
    pub fn description(self) -> &'static str {
        match self {
            Self::Emitter => "How many particles are born, and when.",
            Self::Spawn => "Runs once for each new particle, top to bottom.",
            Self::Update => {
                "Runs on every particle every frame, top to bottom; then the particle moves."
            }
            Self::Events => "After the particles moved: collisions and sub-emitters.",
            Self::Render => "How the particles look over their life and how they are drawn.",
        }
    }

    /// The name used in RPC and scripts (`emitter`, `spawn`, `update`, `events`,
    /// `render`).
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Emitter => "emitter",
            Self::Spawn => "spawn",
            Self::Update => "update",
            Self::Events => "events",
            Self::Render => "render",
        }
    }
}

/// An extra velocity given to new particles (a stackable spawn module).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AddVelocityModule {
    /// Velocity added (m/s).
    pub velocity: Vec3,
    /// `velocity` is in the emitter's axes (turns with the entity); otherwise world axes.
    pub local: bool,
}

impl Default for AddVelocityModule {
    fn default() -> Self {
        Self {
            velocity: Vec3::new(0.0, 1.0, 0.0),
            local: false,
        }
    }
}

/// A constant acceleration (a stackable update module): wind, buoyancy, a push.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ForceModule {
    /// Acceleration (m/s²).
    pub acceleration: Vec3,
    /// `acceleration` is in the emitter's axes (turns with the entity); otherwise world
    /// axes.
    pub local: bool,
}

impl Default for ForceModule {
    fn default() -> Self {
        Self {
            acceleration: Vec3::new(2.0, 0.0, 0.0),
            local: false,
        }
    }
}

/// Pulls particles towards a point (a stackable update module); a negative strength
/// pushes them away.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AttractorModule {
    /// The point, relative to the emitter (in its axes).
    pub offset: Vec3,
    /// Acceleration towards the point (m/s²); negative repels.
    pub strength: f32,
    /// Distance where the pull fades to zero (linearly from the point); 0 pulls at any
    /// distance.
    pub radius: f32,
}

impl Default for AttractorModule {
    fn default() -> Self {
        Self {
            offset: Vec3::new(0.0, 1.0, 0.0),
            strength: 4.0,
            radius: 0.0,
        }
    }
}

/// Swirls particles around an axis through the emitter (a stackable update module).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VortexModule {
    /// The axis, in the emitter's axes.
    pub axis: Vec3,
    /// Acceleration around the axis (m/s²); negative turns the other way.
    pub strength: f32,
    /// Acceleration towards the axis (m/s²), keeping the swirl together.
    pub pull: f32,
}

impl Default for VortexModule {
    fn default() -> Self {
        Self {
            axis: Vec3::Y,
            strength: 3.0,
            pull: 0.0,
        }
    }
}

/// Caps each particle's speed (a stackable update module): where it sits in the stack
/// decides which forces it holds back.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpeedLimitModule {
    /// Highest speed (m/s).
    pub max_speed: f32,
}

impl Default for SpeedLimitModule {
    fn default() -> Self {
        Self { max_speed: 3.0 }
    }
}

/// A module of the stack. Unit variants are the built-in modules, whose settings are the
/// emitter's own fields (see the module docs); the others carry their settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ParticleModule {
    /// `rate` and `rate_over_time`: a steady stream.
    SpawnRate,
    /// `bursts`: many particles at once at set times of the cycle.
    SpawnBursts,
    /// `shape` and `direction_randomness`: where particles start and which way they go.
    Shape,
    /// `speed`: the start speed along the shape's direction.
    Velocity,
    /// `lifetime`.
    Lifetime,
    /// `size`.
    Size,
    /// `rotation` and `angular_velocity`.
    Rotation,
    /// `color`, `color_alt` and `intensity`.
    Color,
    /// An extra start velocity.
    AddVelocity(AddVelocityModule),
    /// `gravity`.
    Gravity,
    /// `drag`.
    Drag,
    /// `noise`: turbulence.
    Turbulence,
    /// A constant acceleration.
    Force(ForceModule),
    /// A pull towards (or push from) a point.
    Attractor(AttractorModule),
    /// A swirl around an axis.
    Vortex(VortexModule),
    /// Another layer of turbulence with its own settings.
    TurbulenceLayer(ParticleNoise),
    /// A speed cap.
    SpeedLimit(SpeedLimitModule),
    /// `speed_over_lifetime`.
    SpeedOverLife,
    /// `spin_over_lifetime`.
    SpinOverLife,
    /// `collision`.
    Collision,
    /// `sub_emitters`.
    SubEmitters,
    /// `size_over_lifetime`.
    SizeOverLife,
    /// `color_over_lifetime`.
    ColorOverLife,
    /// `alpha_over_lifetime`.
    AlphaOverLife,
    /// `texture`, `flipbook`, `blend`, `soft_distance` and `lit`: billboards.
    Sprite,
    /// `mesh`: particles drawn as meshes.
    Mesh,
    /// `trails`.
    Trails,
    /// `lights`: point lights carried by particles.
    Lights,
}

/// What the editor and RPC show about a module kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModuleInfo {
    /// Display name.
    pub label: &'static str,
    /// The stable name used by RPC (`spawn_rate`, `force`, ...).
    pub id: &'static str,
    /// Where it runs.
    pub stage: ModuleStage,
    /// One line on what it does.
    pub description: &'static str,
    /// Extra words the add-module search matches.
    pub keywords: &'static str,
    /// Always in the stack and always on (the particle needs it).
    pub required: bool,
}

/// The built-in modules in canonical order: the order the simulation always ran them.
pub const BUILTIN_MODULES: [ParticleModule; 22] = [
    ParticleModule::SpawnRate,
    ParticleModule::SpawnBursts,
    ParticleModule::Shape,
    ParticleModule::Velocity,
    ParticleModule::Lifetime,
    ParticleModule::Size,
    ParticleModule::Rotation,
    ParticleModule::Color,
    ParticleModule::Gravity,
    ParticleModule::Turbulence,
    ParticleModule::Drag,
    ParticleModule::SpeedOverLife,
    ParticleModule::SpinOverLife,
    ParticleModule::Collision,
    ParticleModule::SubEmitters,
    ParticleModule::SizeOverLife,
    ParticleModule::ColorOverLife,
    ParticleModule::AlphaOverLife,
    ParticleModule::Sprite,
    ParticleModule::Mesh,
    ParticleModule::Trails,
    ParticleModule::Lights,
];

impl ParticleModule {
    /// Every module kind that can be added, with default settings: the built-ins, then the
    /// stackable kinds.
    #[must_use]
    pub fn catalog() -> Vec<ParticleModule> {
        let mut all: Vec<ParticleModule> = BUILTIN_MODULES.to_vec();
        all.extend([
            Self::AddVelocity(AddVelocityModule::default()),
            Self::Force(ForceModule::default()),
            Self::Attractor(AttractorModule::default()),
            Self::Vortex(VortexModule::default()),
            Self::TurbulenceLayer(ParticleNoise {
                strength: 1.5,
                frequency: 2.0,
                ..ParticleNoise::default()
            }),
            Self::SpeedLimit(SpeedLimitModule::default()),
        ]);
        all
    }

    /// The kind called `id` ([`ModuleInfo::id`]) with default settings.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::catalog().into_iter().find(|m| m.info().id == id)
    }

    /// Whether this kind may appear several times (it carries its own settings).
    #[must_use]
    pub fn is_stackable(&self) -> bool {
        matches!(
            self,
            Self::AddVelocity(_)
                | Self::Force(_)
                | Self::Attractor(_)
                | Self::Vortex(_)
                | Self::TurbulenceLayer(_)
                | Self::SpeedLimit(_)
        )
    }

    /// Whether `self` and `other` are the same kind (settings aside).
    #[must_use]
    pub fn same_kind(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }

    /// Where it runs.
    #[must_use]
    pub fn stage(&self) -> ModuleStage {
        self.info().stage
    }

    /// What the editor and RPC show about this kind.
    #[must_use]
    pub fn info(&self) -> ModuleInfo {
        use ModuleStage::{Emitter, Events, Render, Spawn, Update};
        let m = |label, id, stage, description, keywords, required| ModuleInfo {
            label,
            id,
            stage,
            description,
            keywords,
            required,
        };
        match self {
            Self::SpawnRate => m(
                "Spawn Rate",
                "spawn_rate",
                Emitter,
                "A steady stream of particles per second, shaped over the cycle by a curve.",
                "emission rate per second stream continuous",
                false,
            ),
            Self::SpawnBursts => m(
                "Spawn Bursts",
                "spawn_bursts",
                Emitter,
                "Many particles at once at set times of each cycle.",
                "burst explosion impact one shot",
                false,
            ),
            Self::Shape => m(
                "Shape",
                "shape",
                Spawn,
                "Where particles start (point, sphere, cone, box) and which way they head.",
                "location position emitter cone sphere box spread",
                true,
            ),
            Self::Velocity => m(
                "Start Speed",
                "velocity",
                Spawn,
                "The speed particles leave the shape with, along its direction.",
                "velocity speed initial",
                true,
            ),
            Self::Lifetime => m(
                "Lifetime",
                "lifetime",
                Spawn,
                "How long each particle lives.",
                "age life duration",
                true,
            ),
            Self::Size => m(
                "Start Size",
                "size",
                Spawn,
                "Each particle's size when born.",
                "scale size initial",
                true,
            ),
            Self::Rotation => m(
                "Start Rotation",
                "rotation",
                Spawn,
                "Each particle's starting angle and spin.",
                "rotation spin angle angular",
                true,
            ),
            Self::Color => m(
                "Start Color",
                "color",
                Spawn,
                "Each particle's colour and brightness when born.",
                "colour color tint intensity brightness hdr",
                true,
            ),
            Self::AddVelocity(_) => m(
                "Add Velocity",
                "add_velocity",
                Spawn,
                "Adds a fixed velocity to new particles (in world or emitter axes).",
                "velocity inherit push initial direction",
                false,
            ),
            Self::Gravity => m(
                "Gravity",
                "gravity",
                Update,
                "A world-space acceleration: sparks fall, smoke rises.",
                "gravity fall acceleration buoyancy",
                false,
            ),
            Self::Drag => m(
                "Drag",
                "drag",
                Update,
                "Air resistance: particles lose speed over time.",
                "drag damping friction air resistance slow",
                false,
            ),
            Self::Turbulence => m(
                "Turbulence",
                "turbulence",
                Update,
                "A smooth random force field that makes smoke curl and dust swirl.",
                "noise curl turbulence swirl random",
                false,
            ),
            Self::Force(_) => m(
                "Force",
                "force",
                Update,
                "A constant acceleration: wind, a push, buoyancy.",
                "wind push acceleration force constant",
                false,
            ),
            Self::Attractor(_) => m(
                "Point Attractor",
                "attractor",
                Update,
                "Pulls particles towards a point near the emitter (negative pushes away).",
                "attract attractor gravity well pull repel magnet",
                false,
            ),
            Self::Vortex(_) => m(
                "Vortex",
                "vortex",
                Update,
                "Swirls particles around an axis through the emitter.",
                "vortex swirl tornado orbit spin whirl",
                false,
            ),
            Self::TurbulenceLayer(_) => m(
                "Turbulence Layer",
                "turbulence_layer",
                Update,
                "Another turbulence field with its own strength and scale.",
                "noise curl turbulence detail layer",
                false,
            ),
            Self::SpeedLimit(_) => m(
                "Speed Limit",
                "speed_limit",
                Update,
                "Caps the speed; what is above it in the stack is held back.",
                "clamp max speed limit velocity cap",
                false,
            ),
            Self::SpeedOverLife => m(
                "Speed over Life",
                "speed_over_life",
                Update,
                "Scales how fast particles move over their life.",
                "speed curve slow stall lifetime",
                false,
            ),
            Self::SpinOverLife => m(
                "Spin over Life",
                "spin_over_life",
                Update,
                "Scales the spin over each particle's life.",
                "spin rotation curve lifetime",
                false,
            ),
            Self::Collision => m(
                "Collision",
                "collision",
                Events,
                "Particles bounce off planes and physics colliders after they move.",
                "collide bounce floor physics hit",
                false,
            ),
            Self::SubEmitters => m(
                "Sub-emitters",
                "sub_emitters",
                Events,
                "Other emitters fired by births, deaths and hits.",
                "sub emitter spawn event death birth hit chain",
                false,
            ),
            Self::SizeOverLife => m(
                "Size over Life",
                "size_over_life",
                Render,
                "Scales each particle's size over its life.",
                "size scale curve grow shrink lifetime",
                false,
            ),
            Self::ColorOverLife => m(
                "Color over Life",
                "color_over_life",
                Render,
                "Tints each particle along a gradient over its life (alpha fades).",
                "colour color gradient fade alpha lifetime",
                false,
            ),
            Self::AlphaOverLife => m(
                "Opacity over Life",
                "alpha_over_life",
                Render,
                "Scales the opacity over each particle's life.",
                "alpha opacity fade transparency lifetime",
                false,
            ),
            Self::Sprite => m(
                "Sprite Renderer",
                "sprite",
                Render,
                "Draws particles as camera-facing billboards (texture, flipbook, blending).",
                "billboard sprite texture flipbook blend soft lit render",
                true,
            ),
            Self::Mesh => m(
                "Mesh Renderer",
                "mesh",
                Render,
                "Draws each particle as a mesh instead of a billboard.",
                "mesh model debris instance render",
                false,
            ),
            Self::Trails => m(
                "Trails",
                "trails",
                Render,
                "Draws trails behind the particles, or a ribbon through them.",
                "trail ribbon streak line render",
                false,
            ),
            Self::Lights => m(
                "Lights",
                "lights",
                Render,
                "Some particles carry point lights that light the scene.",
                "light glow illuminate point",
                false,
            ),
        }
    }

    /// Whether `query` (words, any case) matches this kind's name, stage, description or
    /// keywords (every word must match somewhere). An empty query matches everything.
    #[must_use]
    pub fn matches(&self, query: &str) -> bool {
        let info = self.info();
        let hay = format!(
            "{} {} {} {} {}",
            info.label,
            info.id,
            info.stage.label(),
            info.description,
            info.keywords
        )
        .to_lowercase();
        query
            .split_whitespace()
            .all(|w| hay.contains(&w.to_lowercase()))
    }

    /// Whether every number in the module's own settings is finite (built-ins have none).
    /// Editors refuse non-finite settings; the simulation also guards against them.
    #[must_use]
    pub fn settings_finite(&self) -> bool {
        match self {
            Self::AddVelocity(m) => m.velocity.is_finite(),
            Self::Force(m) => m.acceleration.is_finite(),
            Self::Attractor(m) => {
                m.offset.is_finite() && m.strength.is_finite() && m.radius.is_finite()
            }
            Self::Vortex(m) => m.axis.is_finite() && m.strength.is_finite() && m.pull.is_finite(),
            Self::TurbulenceLayer(n) => {
                n.strength.is_finite() && n.frequency.is_finite() && n.scroll.is_finite()
            }
            Self::SpeedLimit(m) => m.max_speed.is_finite(),
            _ => true,
        }
    }

    /// Index of a built-in in [`BUILTIN_MODULES`] (`None` for stackable kinds).
    fn builtin_index(&self) -> Option<usize> {
        BUILTIN_MODULES.iter().position(|b| b.same_kind(self))
    }
}

/// One entry of a module stack.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModuleSlot {
    /// The module.
    pub module: ParticleModule,
    /// Runs (off keeps its settings).
    pub enabled: bool,
}

impl Default for ModuleSlot {
    fn default() -> Self {
        Self {
            module: ParticleModule::Gravity,
            enabled: true,
        }
    }
}

/// Why a stack edit was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModuleError {
    /// No entry at that index.
    #[error("no module at index {0}")]
    NoSuchModule(usize),
    /// Required modules cannot be removed or turned off.
    #[error("{0} is required: it cannot be removed or turned off")]
    Required(&'static str),
    /// A built-in module is already in the stack.
    #[error("{0} is already in the stack")]
    AlreadyPresent(&'static str),
    /// Modules move only within their stage.
    #[error("modules move only within their stage ({0})")]
    OtherStage(&'static str),
    /// The stack is full.
    #[error("a stack holds at most {MAX_MODULES} modules")]
    Full,
}

impl ParticleEmitter {
    /// Whether the settings of built-in module `m` do anything (so a stack saved without
    /// it still runs it). Always `false` for stackable kinds.
    #[must_use]
    pub fn builtin_in_use(&self, m: &ParticleModule) -> bool {
        use ParticleModule as M;
        match m {
            M::SpawnRate => self.rate != 0.0 || !self.rate_over_time.keys.is_empty(),
            M::SpawnBursts => !self.bursts.is_empty(),
            M::Shape | M::Velocity | M::Lifetime | M::Size | M::Rotation | M::Color => true,
            M::Sprite => true,
            M::Gravity => self.gravity != Vec3::ZERO,
            M::Drag => self.drag != 0.0,
            M::Turbulence => self.noise.active(),
            M::SpeedOverLife => !self.speed_over_lifetime.keys.is_empty(),
            M::SpinOverLife => !self.spin_over_lifetime.keys.is_empty(),
            M::Collision => self.collision.enabled,
            M::SubEmitters => !self.sub_emitters.is_empty(),
            M::SizeOverLife => !self.size_over_lifetime.keys.is_empty(),
            M::ColorOverLife => !self.color_over_lifetime.keys.is_empty(),
            M::AlphaOverLife => !self.alpha_over_lifetime.keys.is_empty(),
            M::Mesh => self.mesh.is_some(),
            M::Trails => self.trails.enabled,
            M::Lights => self.lights.enabled,
            M::AddVelocity(_)
            | M::Force(_)
            | M::Attractor(_)
            | M::Vortex(_)
            | M::TurbulenceLayer(_)
            | M::SpeedLimit(_) => false,
        }
    }

    /// The saved entries that count: at most [`MAX_MODULES`], built-ins once (the first).
    fn saved_modules(&self) -> impl Iterator<Item = &ModuleSlot> {
        let list = &self.modules[..self.modules.len().min(MAX_MODULES)];
        list.iter().enumerate().filter_map(move |(i, slot)| {
            let duplicate = !slot.module.is_stackable()
                && list[..i].iter().any(|s| s.module.same_kind(&slot.module));
            (!duplicate).then_some(slot)
        })
    }

    /// The modules of `stage` in the order they run, with whether each is on, without
    /// allocating: the saved entries of the stage, then the built-ins of the stage they
    /// leave out that are required or in use (canonical order). See the module docs.
    pub fn stage_modules(
        &self,
        stage: ModuleStage,
    ) -> impl Iterator<Item = (&ParticleModule, bool)> {
        let saved = self
            .saved_modules()
            .filter(move |s| s.module.stage() == stage)
            .map(|s| (&s.module, s.enabled || s.module.info().required));
        let implicit = BUILTIN_MODULES.iter().filter(move |b| {
            b.stage() == stage
                && (b.info().required || self.builtin_in_use(b))
                && !self.saved_modules().any(|s| s.module.same_kind(b))
        });
        saved.chain(implicit.map(|b| (b, true)))
    }

    /// The effective stack, every stage in order (see [`Self::stage_modules`]).
    #[must_use]
    pub fn module_stack(&self) -> Vec<ModuleSlot> {
        ModuleStage::ALL
            .iter()
            .flat_map(|&stage| self.stage_modules(stage))
            .map(|(m, enabled)| ModuleSlot {
                module: m.clone(),
                enabled,
            })
            .collect()
    }

    /// Whether built-in module `m` runs: in the effective stack and on.
    #[must_use]
    pub fn module_enabled(&self, m: &ParticleModule) -> bool {
        if self.modules.is_empty() {
            return m.info().required || self.builtin_in_use(m);
        }
        self.stage_modules(m.stage())
            .any(|(s, on)| on && s.same_kind(m))
    }

    /// Whether the stack is the classic pipeline: every module on, no stackable module,
    /// built-ins in canonical order. Such an emitter runs exactly as before stacks existed
    /// (and the GPU can simulate it).
    #[must_use]
    pub fn has_plain_stack(&self) -> bool {
        if self.modules.is_empty() {
            return true;
        }
        ModuleStage::ALL.iter().all(|&stage| {
            let mut last = None;
            self.stage_modules(stage).all(|(m, on)| {
                let Some(i) = m.builtin_index() else {
                    return false;
                };
                let ordered = last.is_none_or(|l| i > l);
                last = Some(i);
                on && ordered
            })
        })
    }

    /// Writes the effective stack into `modules`, so edits by index apply to what is shown.
    pub fn materialize_modules(&mut self) {
        self.modules = self.module_stack();
    }

    /// Adds `module` at the end of its stage (built-ins get working settings when theirs
    /// are neutral). Returns its index in the effective stack.
    ///
    /// # Errors
    /// The built-in is already in the stack, or the stack is full.
    pub fn add_module(&mut self, module: ParticleModule) -> Result<usize, ModuleError> {
        self.materialize_modules();
        if !module.is_stackable() && self.modules.iter().any(|s| s.module.same_kind(&module)) {
            return Err(ModuleError::AlreadyPresent(module.info().label));
        }
        if self.modules.len() >= MAX_MODULES {
            return Err(ModuleError::Full);
        }
        let stage = module.stage();
        if !module.is_stackable() {
            self.activate_builtin(&module);
        }
        let at = self
            .modules
            .iter()
            .rposition(|s| s.module.stage() <= stage)
            .map_or(0, |i| i + 1);
        self.modules.insert(
            at,
            ModuleSlot {
                module,
                enabled: true,
            },
        );
        self.materialize_modules();
        Ok(at)
    }

    /// Removes the entry at `index` of the effective stack; a built-in's settings are
    /// reset to neutral.
    ///
    /// # Errors
    /// No such entry, or a required module.
    pub fn remove_module(&mut self, index: usize) -> Result<ParticleModule, ModuleError> {
        self.materialize_modules();
        let slot = self
            .modules
            .get(index)
            .ok_or(ModuleError::NoSuchModule(index))?;
        let info = slot.module.info();
        if info.required {
            return Err(ModuleError::Required(info.label));
        }
        let removed = self.modules.remove(index).module;
        if !removed.is_stackable() {
            self.neutralize_builtin(&removed);
        }
        Ok(removed)
    }

    /// Moves the entry at `from` to `to` (both indices of the effective stack, within one
    /// stage).
    ///
    /// # Errors
    /// No such entry, or `to` is in another stage.
    pub fn move_module(&mut self, from: usize, to: usize) -> Result<(), ModuleError> {
        self.materialize_modules();
        let len = self.modules.len();
        let slot = self
            .modules
            .get(from)
            .ok_or(ModuleError::NoSuchModule(from))?;
        let target = self.modules.get(to).ok_or(ModuleError::NoSuchModule(to))?;
        let stage = slot.module.stage();
        if target.module.stage() != stage {
            return Err(ModuleError::OtherStage(stage.label()));
        }
        debug_assert!(to < len);
        let slot = self.modules.remove(from);
        self.modules.insert(to, slot);
        Ok(())
    }

    /// Turns the entry at `index` of the effective stack on or off.
    ///
    /// # Errors
    /// No such entry, or turning a required module off.
    pub fn set_module_enabled(&mut self, index: usize, enabled: bool) -> Result<(), ModuleError> {
        self.materialize_modules();
        let slot = self
            .modules
            .get_mut(index)
            .ok_or(ModuleError::NoSuchModule(index))?;
        let info = slot.module.info();
        if info.required && !enabled {
            return Err(ModuleError::Required(info.label));
        }
        slot.enabled = enabled;
        Ok(())
    }

    /// Gives a built-in whose settings are neutral working ones (adding it should show an
    /// effect).
    fn activate_builtin(&mut self, m: &ParticleModule) {
        use ParticleModule as M;
        let fade_out = || ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 0.0)]);
        if self.builtin_in_use(m) {
            return;
        }
        match m {
            M::SpawnRate => self.rate = 10.0,
            M::SpawnBursts => self.bursts = vec![ParticleBurst::default()],
            M::Gravity => self.gravity = Vec3::new(0.0, -9.81, 0.0),
            M::Drag => self.drag = 1.0,
            M::Turbulence => self.noise.strength = 1.0,
            M::SpeedOverLife => {
                self.speed_over_lifetime = ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 0.2)]);
            }
            M::SpinOverLife => self.spin_over_lifetime = fade_out(),
            M::Collision => {
                self.collision.enabled = true;
                if self.collision.planes.is_empty() {
                    self.collision.planes.push(CollisionPlane::default());
                }
            }
            M::SizeOverLife => self.size_over_lifetime = fade_out(),
            M::ColorOverLife => {
                self.color_over_lifetime = ParticleGradient::from_keys(&[
                    (0.0, Vec4::new(1.0, 1.0, 1.0, 0.0)),
                    (0.15, Vec4::ONE),
                    (1.0, Vec4::new(1.0, 1.0, 1.0, 0.0)),
                ]);
            }
            M::AlphaOverLife => self.alpha_over_lifetime = fade_out(),
            M::Mesh => self.mesh = Some(ParticleMesh::default()),
            M::Trails => self.trails.enabled = true,
            M::Lights => self.lights.enabled = true,
            _ => {}
        }
    }

    /// Resets a built-in's settings to ones that do nothing.
    fn neutralize_builtin(&mut self, m: &ParticleModule) {
        use ParticleModule as M;
        match m {
            M::SpawnRate => {
                self.rate = 0.0;
                self.rate_over_time = ParticleCurve::default();
            }
            M::SpawnBursts => self.bursts.clear(),
            M::Gravity => self.gravity = Vec3::ZERO,
            M::Drag => self.drag = 0.0,
            M::Turbulence => self.noise.strength = 0.0,
            M::SpeedOverLife => self.speed_over_lifetime = ParticleCurve::default(),
            M::SpinOverLife => self.spin_over_lifetime = ParticleCurve::default(),
            M::Collision => self.collision.enabled = false,
            M::SubEmitters => self.sub_emitters.clear(),
            M::SizeOverLife => self.size_over_lifetime = ParticleCurve::default(),
            M::ColorOverLife => self.color_over_lifetime = ParticleGradient::default(),
            M::AlphaOverLife => self.alpha_over_lifetime = ParticleCurve::default(),
            M::Mesh => self.mesh = None,
            M::Trails => self.trails.enabled = false,
            M::Lights => self.lights.enabled = false,
            _ => {}
        }
    }

    /// The size multiplier at normalized age `t` (the Size over Life curve when it runs,
    /// never negative). For many particles use [`Self::life_view`].
    #[must_use]
    pub fn size_at(&self, t: f32) -> f32 {
        self.life_view().size(t)
    }

    /// The mesh particles are drawn as, when the Mesh Renderer runs.
    #[must_use]
    pub fn active_mesh(&self) -> Option<&ParticleMesh> {
        self.mesh
            .as_ref()
            .filter(|_| self.module_enabled(&ParticleModule::Mesh))
    }

    /// Whether trails are drawn (enabled and the Trails module runs).
    #[must_use]
    pub fn trails_active(&self) -> bool {
        self.trails.enabled && self.module_enabled(&ParticleModule::Trails)
    }

    /// Whether particles carry lights (enabled, used, and the Lights module runs).
    #[must_use]
    pub fn lights_active(&self) -> bool {
        self.lights.active() && self.module_enabled(&ParticleModule::Lights)
    }

    /// Whether particles collide (enabled and the Collision module runs).
    #[must_use]
    pub fn collision_active(&self) -> bool {
        self.collision.enabled && self.module_enabled(&ParticleModule::Collision)
    }

    /// Whether billboards are drawn (the Sprite Renderer runs, no mesh replaces them and
    /// trails do not hide them).
    #[must_use]
    pub fn draws_billboards(&self) -> bool {
        self.module_enabled(&ParticleModule::Sprite)
            && self.active_mesh().is_none()
            && (!self.trails_active() || self.trails.draws_particles())
    }

    /// The over-life curves that run, for evaluating many particles (one stack walk).
    #[must_use]
    pub fn life_view(&self) -> LifeView<'_> {
        let on = |m: &ParticleModule| self.module_enabled(m);
        LifeView {
            size: on(&ParticleModule::SizeOverLife).then_some(&self.size_over_lifetime),
            color: on(&ParticleModule::ColorOverLife).then_some(&self.color_over_lifetime),
            alpha: (on(&ParticleModule::AlphaOverLife)
                && !self.alpha_over_lifetime.keys.is_empty())
            .then_some(&self.alpha_over_lifetime),
        }
    }
}

/// The over-life curves of an emitter that run ([`ParticleEmitter::life_view`]).
#[derive(Clone, Copy, Debug)]
pub struct LifeView<'a> {
    size: Option<&'a ParticleCurve>,
    color: Option<&'a ParticleGradient>,
    alpha: Option<&'a ParticleCurve>,
}

impl LifeView<'_> {
    /// The size multiplier at normalized age `t` (never negative).
    #[must_use]
    pub fn size(&self, t: f32) -> f32 {
        self.size.map_or(1.0, |c| c.evaluate(t).max(0.0))
    }

    /// The colour multiplier at normalized age `t`: the gradient with its alpha scaled by
    /// the opacity curve (never negative).
    #[must_use]
    pub fn color(&self, t: f32) -> Vec4 {
        let mut c = self.color.map_or(Vec4::ONE, |g| g.evaluate(t));
        if let Some(a) = self.alpha {
            c.w *= a.evaluate(t).max(0.0);
        }
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(e: &ParticleEmitter) -> Vec<&'static str> {
        e.module_stack()
            .iter()
            .map(|s| s.module.info().id)
            .collect()
    }

    #[test]
    fn saved_emitters_without_a_stack_get_the_canonical_one() {
        let e = ParticleEmitter {
            gravity: Vec3::new(0.0, -9.81, 0.0),
            drag: 0.5,
            ..ParticleEmitter::default()
        };
        assert!(e.modules.is_empty());
        assert_eq!(
            kinds(&e),
            [
                "spawn_rate",
                "shape",
                "velocity",
                "lifetime",
                "size",
                "rotation",
                "color",
                "gravity",
                "drag",
                "color_over_life",
                "sprite",
            ]
        );
        assert!(e.has_plain_stack());
        assert!(e.module_enabled(&ParticleModule::Gravity));
        assert!(!e.module_enabled(&ParticleModule::Turbulence));
        // The data survives a round trip and an old file (no `modules` key) still loads.
        let json = serde_json::to_value(&e).unwrap();
        let mut old = json.clone();
        old.as_object_mut().unwrap().remove("modules");
        let back: ParticleEmitter = serde_json::from_value(old).unwrap();
        assert_eq!(back, e);
        let ron = ron::to_string(&e).unwrap();
        assert_eq!(ron::from_str::<ParticleEmitter>(&ron).unwrap(), e);
    }

    #[test]
    fn stacks_add_remove_reorder_and_switch_modules() {
        let mut e = ParticleEmitter::default();
        // A stackable module goes to the end of its stage, twice if asked.
        let force = e
            .add_module(ParticleModule::Force(ForceModule::default()))
            .unwrap();
        let attractor = e
            .add_module(ParticleModule::Attractor(AttractorModule::default()))
            .unwrap();
        assert_eq!(attractor, force + 1);
        assert_eq!(e.modules[force].module.stage(), ModuleStage::Update);
        e.add_module(ParticleModule::Force(ForceModule::default()))
            .unwrap();
        assert!(!e.has_plain_stack());
        // A built-in gets working settings and cannot be added twice.
        let g = e.add_module(ParticleModule::Gravity).unwrap();
        assert_eq!(e.gravity, Vec3::new(0.0, -9.81, 0.0));
        assert_eq!(
            e.add_module(ParticleModule::Gravity),
            Err(ModuleError::AlreadyPresent("Gravity"))
        );
        // Reorder within the stage: gravity first.
        e.move_module(g, force).unwrap();
        assert!(matches!(e.modules[force].module, ParticleModule::Gravity));
        let shape = kinds(&e).iter().position(|k| *k == "shape").unwrap();
        assert_eq!(
            e.move_module(force, shape),
            Err(ModuleError::OtherStage("Particle Update"))
        );
        // Off keeps the settings; the runtime skips it.
        e.set_module_enabled(force, false).unwrap();
        assert!(!e.module_enabled(&ParticleModule::Gravity));
        assert_eq!(e.gravity, Vec3::new(0.0, -9.81, 0.0));
        // Required modules stay.
        assert_eq!(e.remove_module(shape), Err(ModuleError::Required("Shape")));
        assert_eq!(
            e.set_module_enabled(shape, false),
            Err(ModuleError::Required("Shape"))
        );
        // Removing a built-in resets its settings.
        e.remove_module(force).unwrap();
        assert_eq!(e.gravity, Vec3::ZERO);
        assert!(!kinds(&e).contains(&"gravity"));
        assert_eq!(e.remove_module(99), Err(ModuleError::NoSuchModule(99)));
        // Removing the stackables restores a plain stack.
        while let Some(i) = e
            .module_stack()
            .iter()
            .position(|s| s.module.is_stackable())
        {
            e.remove_module(i).unwrap();
        }
        assert!(e.has_plain_stack());
    }

    #[test]
    fn settings_in_use_outside_a_saved_stack_still_run() {
        let mut e = ParticleEmitter::default();
        e.materialize_modules();
        assert!(!kinds(&e).contains(&"drag"));
        // A script sets drag: the module joins at the end of its stage.
        e.drag = 2.0;
        assert!(e.module_enabled(&ParticleModule::Drag));
        assert_eq!(kinds(&e).last(), Some(&"sprite"));
        assert!(kinds(&e).contains(&"drag"));
        // Saved duplicates of a built-in count once; the list is bounded.
        e.modules.push(ModuleSlot {
            module: ParticleModule::Sprite,
            enabled: false,
        });
        assert!(e.module_enabled(&ParticleModule::Sprite));
        e.modules = vec![
            ModuleSlot {
                module: ParticleModule::Force(ForceModule::default()),
                enabled: true,
            };
            100
        ];
        let forces = e
            .stage_modules(ModuleStage::Update)
            .filter(|(m, _)| matches!(m, ParticleModule::Force(_)))
            .count();
        assert_eq!(forces, MAX_MODULES);
    }

    #[test]
    fn module_helpers_follow_the_stack() {
        let mut e = ParticleEmitter {
            size_over_lifetime: ParticleCurve::from_keys(&[(0.0, 2.0)]),
            trails: crate::particles::ParticleTrails {
                enabled: true,
                ..Default::default()
            },
            mesh: Some(ParticleMesh::default()),
            ..ParticleEmitter::default()
        };
        assert_eq!(e.size_at(0.5), 2.0);
        assert!(e.trails_active() && e.active_mesh().is_some());
        e.materialize_modules();
        for id in ["size_over_life", "trails", "mesh"] {
            let i = kinds(&e).iter().position(|k| *k == id).unwrap();
            e.set_module_enabled(i, false).unwrap();
        }
        assert_eq!(e.size_at(0.5), 1.0);
        assert!(!e.trails_active() && e.active_mesh().is_none());
        assert!(e.draws_billboards());
    }

    #[test]
    fn the_catalog_finds_modules_by_words() {
        let all = ParticleModule::catalog();
        assert_eq!(all.len(), BUILTIN_MODULES.len() + 6);
        let ids: std::collections::BTreeSet<_> = all.iter().map(|m| m.info().id).collect();
        assert_eq!(ids.len(), all.len(), "ids are unique");
        for m in &all {
            assert_eq!(ParticleModule::from_id(m.info().id).as_ref(), Some(m));
            assert!(m.matches(""));
        }
        let hits: Vec<_> = all
            .iter()
            .filter(|m| m.matches("WIND"))
            .map(|m| m.info().id)
            .collect();
        assert_eq!(hits, ["force"]);
        assert!(ParticleModule::Vortex(VortexModule::default()).matches("tornado update"));
        assert!(!ParticleModule::Vortex(VortexModule::default()).matches("tornado render"));
    }

    #[test]
    fn non_finite_settings_are_spotted() {
        for m in ParticleModule::catalog() {
            assert!(m.settings_finite(), "{}", m.info().id);
        }
        let bad = ParticleModule::Attractor(AttractorModule {
            strength: f32::INFINITY,
            ..AttractorModule::default()
        });
        assert!(!bad.settings_finite());
        let bad = ParticleModule::TurbulenceLayer(ParticleNoise {
            frequency: f32::NAN,
            ..ParticleNoise::default()
        });
        assert!(!bad.settings_finite());
    }
}
