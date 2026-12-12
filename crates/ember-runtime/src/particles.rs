//! The particle system: simulates [`ParticleEmitter`] components on the CPU and turns them
//! into renderer billboards.
//!
//! **Why the CPU.** Effects in Ember games are small (hundreds to a few thousand particles
//! per emitter) and gameplay wants to drive them from scripts deterministically: start and
//! stop them, burst on impact, count live particles in tests. A CPU simulation gives exact,
//! reproducible results under fixed stepping (`play.step`), works in headless runs without
//! a GPU, and keeps the renderer free of simulation state (it only receives this frame's
//! billboards, see `ember_renderer::particles`).
//!
//! **And the GPU, when asked.** Emitters with [`ParticleEmitter::gpu`] can hand their
//! motion to a compute shader for effects of hundreds of thousands of particles, when the
//! host draws the world every frame ([`ParticleSystem::set_gpu`]) and the emitter uses no
//! CPU-only module (meshes, trails, collisions, sub-emitters, lights). Emission stays here,
//! so the random stream, bursts and exact live counts do not change: every particle's death
//! time is known at birth, so `GpuSlots` tracks which pool slots are live without reading
//! the GPU back. The recent births ([`GPU_BIRTH_WINDOW`]) stay in the state, simulated
//! here, and every frame lists them with the emitter's clock; renderers write each birth
//! into their pool once (by its serial) and advance the pool by the clock's progress, so
//! extraction stays read-only and several views of one world agree.
//!
//! **Where the state lives.** Each emitter's live particles, random generator and playback
//! state are a [`ParticleState`] stored on the emitter's entity as a *runtime-only* ECS
//! component: it is not one of the serializable components, so scenes, prefabs, undo and
//! RPC never see it, while the render bridge (the editor's and the player's) finds it next
//! to the emitter without any extra plumbing. Entering play mode builds a fresh world, so a
//! game always starts from clean emitters; the editor simulates its own world for the
//! edit-mode preview ([`ParticleSystem::preview`]).
//!
//! **Frame order.** [`ParticleSystem::update`] runs once per frame after `on_late_update`
//! and the final transform refresh (see `Simulation::frame`), so particles spawn where the
//! emitter ends the frame. It advances by the frame's scaled `dt` (stopped while the game is
//! paused with `time.set_scale(0)` or by the host) unless the emitter uses unscaled time.
//! Emitters are visited in ascending entity id; inactive entities are skipped (their
//! particles freeze and are not drawn) and resume when reactivated.
//!
//! **Allocation free.** A state's particle list grows on demand (so an emitter that never
//! fills its `max_particles` never pays for them) and keeps its capacity; dead particles are
//! removed in place. Once warmed up, an update does not allocate
//! (`tests/particles_alloc.rs` enforces it).
//!
//! **Curves and turbulence.** The speed, spin and opacity curves and the rate curve are
//! multipliers that default to "no keys" (1); the update checks once per emitter whether
//! they and the turbulence field are used, so effects without them pay nothing per
//! particle. Turbulence is deterministic value noise (`ParticleNoise::acceleration`) on a
//! per-emitter clock, so fixed steps replay the same swirl.
//!
//! **Trails and meshes.** Trail history is recorded here after particles move (see
//! [`crate::particle_trails`]); emitters drawn as meshes or with hidden particles are
//! skipped by the billboard extraction ([`extract`]) and drawn by
//! [`crate::particle_meshes`] instead.
//!
//! **Collisions and sub-emitters.** Particles moved by a step are tested against the
//! emitter's collision planes and, during play, the physics colliders (see
//! [`crate::particle_collisions`]; the edit-mode preview, script prewarms and other updates
//! without a physics world test the planes only). Births, deaths and hits are recorded per
//! emitter as sub-emitter events (world space, bounded) and applied once every emitter
//! stepped, in ascending emitter id, so the result does not depend on which emitter the
//! target is; the particles they spawn fire their own sub-emitters a frame later.
//!
//! **Bounded work.** Settings and time steps come from users and scripts, so one update must
//! stay cheap whatever they are: births older than the longest lifetime are skipped
//! analytically, burst repetitions before the step are not walked, at most
//! `max_particles` spawns are attempted per emitter and step, at most
//! [`ember_core::particles::MAX_COLLISION_QUERIES`] ray casts are made per emitter and step,
//! and each emitter records at most
//! [`ember_core::particles::MAX_SUB_EMITTER_EVENTS`] sub-emitter events per frame.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use ember_core::glam::{Affine3A, Mat3A, Mat4, Quat, Vec3, Vec4};
use ember_core::particles::{
    EmitterShape, MAX_BURST_COUNT, MAX_COLLISION_QUERIES, MAX_PARTICLE_LIGHTS,
    MAX_SUB_EMITTER_EVENTS, MIN_IMPACT_SPEED, ParticleBlend, ParticleEmitter, SimulationSpace,
    SubEmitter, SubEmitterTrigger,
};
use ember_core::physics::render_transform;
use ember_core::{EntityId, GlobalTransform, World, world::Uid};
use ember_renderer::{
    GpuParticleCurves, GpuParticleEmitter, GpuParticleNoise, GpuParticleSpawn, ParticleBatch,
    ParticleBlendMode, ParticleInstance, PointLightDesc, TextureHandle,
};

use crate::particle_collisions::{CollisionSetup, ParticleColliders};
use crate::particle_stack::{SimSpace, SpawnOp, SpawnProgram, UpdateProgram};
use crate::particle_trails::{self, NO_TRAIL, TrailPool};

/// Largest number of whole emitter cycles one update walks through for bursts.
const MAX_CYCLES_PER_UPDATE: u64 = 64;
/// Steps used to prewarm a looping emitter (over its longest particle lifetime).
const PREWARM_STEPS: u32 = 120;
/// The turbulence field's clock wraps after this many seconds (keeps its precision; the
/// field jumps once an hour, which no one sees in a particle).
const NOISE_TIME_WRAP: f32 = 3600.0;

/// One live particle (positions and velocities in world space, or in the emitter's local
/// space for [`SimulationSpace::Local`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Particle {
    /// Centre of the billboard.
    pub position: Vec3,
    /// Velocity (m/s).
    pub velocity: Vec3,
    /// Seconds since birth.
    pub age: f32,
    /// Seconds the particle lives.
    pub lifetime: f32,
    /// Start size (m), scaled by the size curve.
    pub size: f32,
    /// Rotation around the view axis (radians).
    pub rotation: f32,
    /// Spin (radians per second).
    pub spin: f32,
    /// Start color, multiplied by the color gradient.
    pub color: Vec4,
    /// First flipbook frame.
    pub start_frame: u32,
    /// Rotation axis of a mesh particle ([`ember_core::MeshParticleAlign::Random`]); +Y
    /// for billboards.
    pub axis: Vec3,
    /// Slot of the particle's trail in its emitter's trail pool
    /// ([`crate::particle_trails::NO_TRAIL`] without one).
    pub trail: u32,
    /// Birth number in its emitter (wrapping): picks the particles that carry lights
    /// ([`ember_core::ParticleLights::carries`]) without touching the random stream.
    pub serial: u32,
    /// Slot of the particle in its emitter's GPU pool ([`NO_GPU_SLOT`] on the CPU).
    pub gpu_slot: u32,
}

/// [`Particle::gpu_slot`] of a particle simulated on the CPU.
pub const NO_GPU_SLOT: u32 = u32::MAX;

impl Particle {
    /// Normalized age in `0..=1`.
    #[must_use]
    pub fn t(&self) -> f32 {
        (self.age / self.lifetime.max(1e-6)).clamp(0.0, 1.0)
    }
}

/// A particle's birth, death or hit, recorded for the emitter's sub-emitters (world space).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SubEmitterEvent {
    /// What happened.
    pub trigger: SubEmitterTrigger,
    /// Where (world space).
    pub position: Vec3,
    /// The particle's velocity (world space; after the bounce for hits).
    pub velocity: Vec3,
    /// The particle's start colour.
    pub color: Vec4,
}

/// How [`ParticleState::spawn`] places a particle: from the emitter itself, or from a
/// sub-emitter event (centred on the event, inheriting some of its velocity and colour).
#[derive(Clone, Copy, Debug)]
struct Emission {
    /// World-space centre of the emission shape (`None`: the emitter's position).
    origin: Option<Vec3>,
    /// World-space velocity added to the particle's own.
    velocity: Vec3,
    /// Multiplies the start colour.
    color: Vec4,
}

impl Emission {
    /// Emission from the emitter itself.
    const NATIVE: Self = Self {
        origin: None,
        velocity: Vec3::ZERO,
        color: Vec4::ONE,
    };
}

/// A small, fast, seedable random generator (xorshift64*): deterministic across platforms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParticleRng(u64);

impl ParticleRng {
    /// A generator for `seed` (any value, including 0).
    #[must_use]
    pub fn new(seed: u64) -> Self {
        // splitmix64 spreads similar seeds (consecutive entity ids) over the state space.
        let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        Self(if z == 0 { 0x2545_F491_4F6C_DD1D } else { z })
    }

    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// A uniform value in `0..1`.
    pub fn next_f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }

    /// A uniformly distributed unit vector.
    pub fn unit_vector(&mut self) -> Vec3 {
        let z = self.next_f32() * 2.0 - 1.0;
        let a = self.next_f32() * std::f32::consts::TAU;
        let r = (1.0 - z * z).max(0.0).sqrt();
        Vec3::new(r * a.cos(), r * a.sin(), z)
    }
}

/// Where the emitter is this frame.
#[derive(Clone, Copy, Debug)]
struct EmitterPose {
    affine: Affine3A,
    rotation: Quat,
    /// Maps world-space vectors into the emitter's local space (the inverse of the linear
    /// part, scale included), so local-space particles keep world-unit speeds and gravity.
    to_local: Mat3A,
}

impl EmitterPose {
    /// The pose `id` is drawn at: physics bodies use their interpolated pose, like meshes.
    fn of(world: &World, id: EntityId) -> Self {
        Self::from_affine(render_transform(world, id).0)
    }

    fn from_affine(affine: Affine3A) -> Self {
        let rotation = GlobalTransform(affine).to_transform().rotation;
        let rotation = if rotation.is_finite() {
            rotation.normalize()
        } else {
            Quat::IDENTITY
        };
        let det = affine.matrix3.determinant();
        let to_local = if det.is_finite() && det.abs() > 1e-12 {
            affine.matrix3.inverse()
        } else {
            Mat3A::from_quat(rotation.inverse())
        };
        Self {
            affine,
            rotation,
            to_local,
        }
    }

    /// The space particles of an emitter in `space` live in, at this pose.
    fn sim_space(&self, space: SimulationSpace) -> SimSpace {
        SimSpace::new(space, self.affine, self.rotation, self.to_local)
    }
}

/// The emitter settings a state was created with that decide where its particles are; the
/// edit-mode preview starts over when one changes (see [`ParticleSystem::update`]).
#[derive(Clone, Copy, Debug, PartialEq)]
struct StateOrigin {
    space: SimulationSpace,
    seed: u64,
    shape: EmitterShape,
}

impl StateOrigin {
    fn of(e: &ParticleEmitter) -> Self {
        Self {
            space: e.space,
            seed: e.seed,
            shape: e.shape,
        }
    }
}

/// Runtime state of one emitter (see the module docs for where it lives).
#[derive(Clone, Debug)]
pub struct ParticleState {
    particles: Vec<Particle>,
    rng: ParticleRng,
    /// Emitting (the cycle advances and new particles appear).
    playing: bool,
    /// Playback position (s): the start delay plus the time into the current cycle. Looping
    /// emitters wrap it every cycle, so it keeps its precision however long they run.
    time: f64,
    /// Fractional particles carried to the next frame.
    accumulator: f64,
    /// Stopped explicitly ([`Self::stop`]) rather than by reaching the end of a cycle; the
    /// edit-mode preview restarts finished effects but leaves stopped ones alone.
    stopped: bool,
    origin: StateOrigin,
    /// Recorded trail points (see [`crate::particle_trails`]).
    trails: TrailPool,
    /// Sub-emitter events not applied yet (at most [`MAX_SUB_EMITTER_EVENTS`]).
    events: Vec<SubEmitterEvent>,
    /// [`SubEmitterTrigger::bit`]s the emitter has sub-emitters for (refreshed every step
    /// and burst).
    triggers: u8,
    /// Index of the particle the next step's collider queries start at (round robin when
    /// there are more particles than [`MAX_COLLISION_QUERIES`]).
    query_cursor: usize,
    /// Time of the turbulence field (s; wraps every [`NOISE_TIME_WRAP`] seconds).
    noise_time: f32,
    /// Particles born so far (wrapping; the next particle's [`Particle::serial`]).
    born: u32,
    /// GPU simulation bookkeeping when the GPU simulates the emitter (see
    /// [`ParticleSystem::set_gpu`]); `particles` then holds only the recent births
    /// ([`GPU_BIRTH_WINDOW`]), which every renderer copies into its pool once.
    gpu: Option<Box<GpuSlots>>,
}

/// Source of [`GpuSlots::pool`] ids: every GPU state (and every copy of one) gets a fresh
/// pool.
static NEXT_GPU_POOL: AtomicU64 = AtomicU64::new(1);

/// How long (simulated seconds) a GPU emitter keeps its births on the CPU, simulated and
/// sent to the renderers every frame: a renderer that skips a few steps (fixed-step
/// catch-up, a viewport drawn every other frame) still finds every birth it has not
/// written to its pool. Older births live only on the GPU.
pub const GPU_BIRTH_WINDOW: f32 = 0.1;

/// The CPU's account of a GPU-simulated emitter's pool: which slots hold live particles
/// (every particle's death time is known at birth, since the GPU path has no collisions),
/// so live counts stay exact and new particles get free slots without reading the GPU.
#[derive(Debug)]
struct GpuSlots {
    /// The renderer's pool id.
    pool: u64,
    /// Slots in the pool.
    capacity: u32,
    /// Simulated seconds (the sum of the steps).
    clock: f64,
    /// `(death time bits, slot)` of every occupied slot, the earliest death first (death
    /// times are non-negative, so their bits order like the values).
    deaths: BinaryHeap<Reverse<(u64, u32)>>,
    /// Slots whose particle died, reused before new ones.
    free: Vec<u32>,
    /// Slots ever used (`0..active`): the renderer simulates and draws only these.
    active: u32,
    /// The latest death time (nothing lives after it).
    last_death: f64,
    /// Gravity of the last step, in simulation space.
    gravity: Vec3,
    /// Bumped by every clear: renderers empty their pool when it changes.
    generation: u32,
    /// Births are kept past [`GPU_BIRTH_WINDOW`] until the clock passes this (a prewarm
    /// or the move from the CPU made them all at once).
    keep_until: f64,
}

impl GpuSlots {
    fn new(capacity: u32) -> Self {
        Self {
            pool: NEXT_GPU_POOL.fetch_add(1, AtomicOrdering::Relaxed),
            capacity,
            clock: 0.0,
            deaths: BinaryHeap::new(),
            free: Vec::new(),
            active: 0,
            last_death: 0.0,
            gravity: Vec3::ZERO,
            generation: 0,
            keep_until: 0.0,
        }
    }

    /// Frees the slots whose particle is dead by now.
    fn reclaim(&mut self) {
        while let Some(Reverse((death, slot))) = self.deaths.peek().copied() {
            if f64::from_bits(death) > self.clock {
                break;
            }
            self.deaths.pop();
            if self.free.len() == self.free.capacity() {
                // At most every used slot is free: one allocation per pool growth, not
                // one whenever more particles than ever die in one step.
                self.free
                    .reserve_exact((self.active as usize).saturating_sub(self.free.len()));
            }
            self.free.push(slot);
        }
    }

    /// Whether every slot holds a live particle.
    fn full(&self) -> bool {
        self.free.is_empty() && self.active >= self.capacity
    }

    /// Takes a slot for a particle that lives `remaining` more seconds (the caller checked
    /// [`Self::full`]).
    fn take(&mut self, remaining: f32) -> u32 {
        let slot = self.free.pop().unwrap_or_else(|| {
            self.active += 1;
            self.active - 1
        });
        let death = self.clock + f64::from(remaining.max(0.0));
        self.last_death = self.last_death.max(death);
        self.deaths.push(Reverse((death.to_bits(), slot)));
        slot
    }

    /// Keeps every current birth on the CPU for one [`GPU_BIRTH_WINDOW`], so renderers
    /// receive them all.
    fn hold_births(&mut self) {
        self.keep_until = self.clock + f64::from(GPU_BIRTH_WINDOW);
    }

    /// Live particles.
    fn live(&self) -> usize {
        self.deaths.len()
    }

    /// Empties the pool (the renderer clears it on the next frame).
    fn empty(&mut self) {
        self.deaths.clear();
        self.free.clear();
        self.active = 0;
        self.last_death = self.clock;
        self.generation = self.generation.wrapping_add(1);
    }
}

/// A copy draws into a pool of its own (the original keeps drawing into its pool): only its
/// recent births show until its pool fills up again.
impl Clone for GpuSlots {
    fn clone(&self) -> Self {
        Self {
            pool: NEXT_GPU_POOL.fetch_add(1, AtomicOrdering::Relaxed),
            capacity: self.capacity,
            clock: self.clock,
            deaths: self.deaths.clone(),
            free: self.free.clone(),
            active: self.active,
            last_death: self.last_death,
            gravity: self.gravity,
            generation: self.generation,
            keep_until: self.keep_until,
        }
    }
}

impl ParticleState {
    /// A fresh state for `emitter` on entity `id` (playing when `play`).
    #[must_use]
    pub fn new(emitter: &ParticleEmitter, id: EntityId, play: bool) -> Self {
        let seed = if emitter.seed == 0 {
            id.0 ^ 0x005E_ED0F_E3BE_7000
        } else {
            emitter.seed
        };
        Self {
            particles: Vec::new(),
            rng: ParticleRng::new(seed),
            playing: play,
            time: 0.0,
            accumulator: 0.0,
            stopped: false,
            origin: StateOrigin::of(emitter),
            trails: TrailPool::default(),
            events: Vec::new(),
            triggers: 0,
            query_cursor: 0,
            noise_time: 0.0,
            born: 0,
            gpu: None,
        }
    }

    /// Whether the GPU simulates the emitter (see [`ParticleSystem::set_gpu`]).
    #[must_use]
    pub fn on_gpu(&self) -> bool {
        self.gpu.is_some()
    }

    /// Live particles (on the GPU: the occupied pool slots, known without reading it back).
    #[must_use]
    pub fn live_count(&self) -> usize {
        match &self.gpu {
            Some(g) => g.live(),
            None => self.particles.len(),
        }
    }

    /// Moves the emitter's simulation to the GPU (`on`) or back to the CPU. The particles
    /// the CPU holds go along to the GPU (as many as the pool takes); on the way back only
    /// the recent births come along (the rest live in the renderer). Emission continues
    /// either way.
    fn set_gpu(&mut self, on: bool, emitter: &ParticleEmitter) {
        if on == self.gpu.is_some() {
            return;
        }
        if on {
            let mut slots = GpuSlots::new(emitter.capacity(true));
            self.particles.truncate(slots.capacity as usize);
            for p in &mut self.particles {
                p.gpu_slot = slots.take(p.lifetime - p.age);
                p.trail = NO_TRAIL;
            }
            slots.hold_births();
            self.trails.reset(self.trails.stride());
            self.gpu = Some(Box::new(slots));
        } else {
            self.gpu = None;
            for p in &mut self.particles {
                p.gpu_slot = NO_GPU_SLOT;
            }
        }
    }

    /// The most live particles.
    fn capacity(&self, emitter: &ParticleEmitter) -> u32 {
        emitter.capacity(self.gpu.is_some())
    }

    /// The sub-emitter events recorded since the particle system last applied them.
    #[must_use]
    pub fn pending_events(&self) -> &[SubEmitterEvent] {
        &self.events
    }

    /// The recorded trails of the particles.
    #[must_use]
    pub fn trail_pool(&self) -> &TrailPool {
        &self.trails
    }

    /// The live particles.
    #[must_use]
    pub fn particles(&self) -> &[Particle] {
        &self.particles
    }

    /// Whether the emitter is emitting.
    #[must_use]
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// Whether anything is left to simulate or draw (emitting or particles alive).
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.playing
            || !self.particles.is_empty()
            || self.gpu.as_ref().is_some_and(|g| g.last_death > g.clock)
    }

    /// Whether [`Self::stop`] stopped the emitter (and nothing restarted it since).
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// Playback position in seconds: the start delay plus the time into the current cycle
    /// (looping emitters wrap it at the end of each cycle).
    #[must_use]
    pub fn time(&self) -> f64 {
        self.time
    }

    /// Starts emitting from the beginning of the cycle; live particles stay. Does nothing
    /// while the emitter is already playing (scripts may call it every frame; stop first to
    /// restart). A looping emitter with `prewarm` that has no live particles jumps to the
    /// state it would reach after running for the longest particle lifetime.
    pub fn play(&mut self, emitter: &ParticleEmitter, world: &World, id: EntityId) {
        if self.playing {
            return;
        }
        self.playing = true;
        self.stopped = false;
        self.time = 0.0;
        self.accumulator = 0.0;
        if emitter.prewarm && emitter.looping && self.live_count() == 0 {
            self.prewarm(emitter, EmitterPose::of(world, id));
        }
    }

    /// Stops emitting; live particles finish their lives.
    pub fn stop(&mut self) {
        self.playing = false;
        self.stopped = true;
        self.accumulator = 0.0;
    }

    /// Removes every live particle and its trail (emission continues if playing).
    pub fn clear(&mut self) {
        self.particles.clear();
        let stride = self.trails.stride();
        self.trails.reset(stride);
        if let Some(g) = &mut self.gpu {
            g.empty();
        }
    }

    /// Emits `count` particles at once (capped by the free slots and [`MAX_BURST_COUNT`]);
    /// returns how many were emitted.
    pub fn burst(
        &mut self,
        emitter: &ParticleEmitter,
        world: &World,
        id: EntityId,
        count: u32,
    ) -> u32 {
        let pose = EmitterPose::of(world, id);
        let programs = Programs::new(emitter, &pose, 0.0);
        self.triggers = emitter.sub_emitter_triggers();
        let n = count.min(MAX_BURST_COUNT);
        let mut emitted = 0;
        for _ in 0..n {
            if !self.spawn(emitter, &pose, 0.0, &programs, Emission::NATIVE) {
                break;
            }
            emitted += 1;
        }
        emitted
    }

    /// Simulates the longest particle lifetime so a looping effect starts fully developed
    /// (every particle a steady effect would show is alive), ending at the start of a cycle.
    fn prewarm(&mut self, emitter: &ParticleEmitter, pose: EmitterPose) {
        let duration = f64::from(emitter.duration_clamped());
        let span = f64::from(emitter.max_lifetime());
        let into_cycle = span % duration;
        let lead = if into_cycle > 0.0 {
            duration - into_cycle
        } else {
            0.0
        };
        self.time = f64::from(emitter.start_delay_clamped()) + lead;
        let dt = (span / f64::from(PREWARM_STEPS)) as f32;
        for _ in 0..PREWARM_STEPS {
            self.step(emitter, &pose, dt, None);
        }
        // What happened before the effect was shown fires nothing.
        self.events.clear();
        if let Some(g) = &mut self.gpu {
            g.hold_births();
        }
    }

    /// Advances the emitter by `dt` seconds at `pose`.
    ///
    /// The work is bounded whatever `dt` and the settings are: births older than the
    /// longest lifetime at the end of the step are skipped without drawing random numbers,
    /// and at most `max_particles` spawns are attempted per step (particles born and dead
    /// within the step count as attempts without occupying a slot). `colliders` is the
    /// physics world particles collide with (planes only without one).
    fn step(
        &mut self,
        emitter: &ParticleEmitter,
        pose: &EmitterPose,
        dt: f32,
        colliders: Option<&dyn ParticleColliders>,
    ) {
        if !(dt.is_finite() && dt > 0.0) {
            return;
        }
        self.triggers = emitter.sub_emitter_triggers();
        if let Some(g) = &mut self.gpu {
            // Births older than the window live only in the renderers' pools.
            if g.clock >= g.keep_until {
                self.particles.retain(|p| p.age <= GPU_BIRTH_WINDOW);
            }
            g.clock += f64::from(dt);
            g.reclaim();
            g.gravity = match emitter.space {
                SimulationSpace::World => emitter.gravity_clamped(),
                SimulationSpace::Local => pose.to_local * emitter.gravity_clamped(),
            };
        }
        self.advance(emitter, pose, dt, colliders);
        // Trails record where the particles ended the step (new ones included).
        particle_trails::update(
            &mut self.trails,
            &mut self.particles,
            &emitter.trails,
            emitter.trails_active(),
            emitter.max_particles_clamped(),
        );
    }

    /// Moves, ages, collides and emits particles for one step (see [`Self::step`]).
    fn advance(
        &mut self,
        emitter: &ParticleEmitter,
        pose: &EmitterPose,
        dt: f32,
        colliders: Option<&dyn ParticleColliders>,
    ) {
        // The stack's spawn and update modules, compiled for this step.
        let programs = Programs::new(emitter, pose, dt);
        // Age and move the live particles first: particles born this step are integrated
        // for their own part of the step when they spawn.
        let collision = if emitter.collision_active() {
            CollisionSetup::new(&emitter.collision)
        } else {
            None
        };
        // Collider queries go to `budget` particles in turn, starting at the cursor.
        let count = self.particles.len();
        let budget = (MAX_COLLISION_QUERIES as usize).min(count);
        let cursor = if count > 0 {
            self.query_cursor % count
        } else {
            0
        };
        let local = (emitter.space == SimulationSpace::Local).then_some(pose);
        let triggers = self.triggers;
        let trails = &mut self.trails;
        let events = &mut self.events;
        self.noise_time = (self.noise_time + dt) % NOISE_TIME_WRAP;
        let noise_time = self.noise_time;
        let mut index = 0;
        self.particles.retain_mut(|p| {
            let queried = (index + count - cursor) % count.max(1) < budget;
            index += 1;
            let start = p.position;
            p.age += dt;
            let mut alive = p.age < p.lifetime && {
                let t = p.t();
                // The update modules in stack order, then the move.
                let (velocity, speed, spin) =
                    programs
                        .update
                        .velocity(p.position, p.velocity, t, dt, Some(noise_time));
                p.velocity = velocity;
                p.position += p.velocity * (speed * dt);
                p.rotation = (p.rotation + p.spin * spin * dt) % std::f32::consts::TAU;
                p.position.is_finite() && p.velocity.is_finite()
            };
            // Of age (not of non-finite motion), or by a hit below.
            let mut died = !alive && p.age >= p.lifetime;
            if alive
                && let Some(c) = &collision
                && let Some((velocity, impact)) =
                    collide(c, p, start, local, colliders.filter(|_| queried))
            {
                // Resting contact (gravity pressing a particle onto the floor each step) is
                // not an impact: it neither fires sub-emitters nor wears the particle out.
                if impact >= MIN_IMPACT_SPEED {
                    let hit = SubEmitterTrigger::Collision;
                    record(events, triggers, hit, p.position, velocity, p.color, local);
                    p.age += p.lifetime * c.lifetime_loss;
                }
                if c.kill || p.age >= p.lifetime {
                    alive = false;
                    died = true;
                }
            }
            if died {
                let death = SubEmitterTrigger::Death;
                record(
                    events, triggers, death, p.position, p.velocity, p.color, local,
                );
            }
            if !alive && p.trail != NO_TRAIL {
                trails.release(p.trail);
            }
            alive
        });
        self.query_cursor = if budget < count {
            (cursor + budget) % count
        } else {
            0
        };
        if !self.playing {
            return;
        }
        let delay = f64::from(emitter.start_delay_clamped());
        let duration = f64::from(emitter.duration_clamped());
        let t0 = self.time;
        let t1 = t0 + f64::from(dt);
        self.time = t1;
        // Emission window of this step, in cycle-relative time (after the delay).
        let (a, b) = ((t0 - delay).max(0.0), (t1 - delay).max(0.0));
        let end = if emitter.looping { b } else { b.min(duration) };
        // Births before this are dead by the end of the step.
        let horizon = b - f64::from(emitter.max_lifetime());
        let mut budget = self.capacity(emitter);
        if end > a {
            // The rate curve is sampled at the middle of the window (in cycle time).
            let mid = ((a + end) * 0.5) % duration;
            let rate = emitter.rate_at((mid / duration) as f32);
            self.accumulator += f64::from(rate) * (end - a);
        }
        // The epsilon absorbs float error in the accumulated time (30/s for 1 s is 30).
        let continuous = (self.accumulator + 1e-6).floor().max(0.0);
        self.accumulator -= continuous;
        if continuous >= 1.0 {
            // Births are spread over the window (a low frame rate does not clump them) at
            // a + span·(k + ½)/n; the first one that is still alive at the end:
            let span = (end - a).max(0.0);
            let first = if horizon > a && span > 0.0 {
                ((horizon - a) / span * continuous - 0.5).ceil().max(0.0)
            } else {
                0.0
            };
            let mut k = first;
            while k < continuous {
                let birth = a + span * (k + 0.5) / continuous;
                k += 1.0;
                let pre_age = (b - birth).max(0.0) as f32;
                if budget == 0 || !self.spawn(emitter, pose, pre_age, &programs, Emission::NATIVE) {
                    self.accumulator = 0.0;
                    break;
                }
                budget -= 1;
            }
        }
        self.fire_bursts(emitter, pose, (a, b), horizon, &programs, &mut budget);
        if emitter.looping {
            let into = self.time - delay;
            if into >= duration {
                self.time =
                    delay + (into - (into / duration).floor() * duration).clamp(0.0, duration);
            }
        } else if b >= duration {
            self.playing = false;
            self.accumulator = 0.0;
        }
    }

    /// Emits the bursts whose time falls in `[a, b)` (cycle-relative seconds) and after
    /// `horizon` (older bursts are already dead), spending at most `budget` spawns.
    fn fire_bursts(
        &mut self,
        emitter: &ParticleEmitter,
        pose: &EmitterPose,
        (a, b): (f64, f64),
        horizon: f64,
        programs: &Programs<'_>,
        budget: &mut u32,
    ) {
        let bursts = emitter.active_bursts();
        let duration = f64::from(emitter.duration_clamped());
        if bursts.is_empty() || b <= a || (!emitter.looping && a >= duration) {
            return;
        }
        let lo = a.max(horizon);
        let first_cycle = (lo / duration).floor() as u64;
        let last_cycle = if emitter.looping {
            ((b / duration).floor() as u64).min(first_cycle + MAX_CYCLES_PER_UPDATE)
        } else {
            0
        };
        for cycle in first_cycle..=last_cycle {
            let start = cycle as f64 * duration;
            for burst in bursts {
                let time = f64::from(burst.time_clamped());
                let interval = f64::from(burst.interval_clamped());
                let cycles = burst.cycles_clamped();
                // Skip the repetitions before the window without walking them.
                let first = if interval > 0.0 {
                    ((lo - start - time) / interval)
                        .ceil()
                        .clamp(0.0, f64::from(cycles)) as u32
                } else {
                    0
                };
                for i in first..cycles {
                    let offset = time + interval * f64::from(i);
                    let at = start + offset;
                    if offset >= duration || at >= b {
                        break;
                    }
                    if at < lo {
                        if interval > 0.0 {
                            continue;
                        }
                        // Every repetition is at the same time.
                        break;
                    }
                    for _ in 0..burst.count_clamped() {
                        if *budget == 0 {
                            return;
                        }
                        *budget -= 1;
                        let pre_age = (b - at).max(0.0) as f32;
                        if !self.spawn(emitter, pose, pre_age, programs, Emission::NATIVE) {
                            return;
                        }
                    }
                }
            }
        }
    }

    /// Spawns one particle that has already lived `pre_age` seconds, placed as `emission`
    /// says; `false` when the emitter is full.
    fn spawn(
        &mut self,
        e: &ParticleEmitter,
        pose: &EmitterPose,
        pre_age: f32,
        programs: &Programs<'_>,
        emission: Emission,
    ) -> bool {
        let full = match &self.gpu {
            Some(g) => g.full(),
            None => self.particles.len() >= e.max_particles_clamped() as usize,
        };
        if full {
            return false;
        }
        let rng = &mut self.rng;
        // The spawn modules in stack order (the canonical order draws random numbers as
        // the emitter always did: shape, speed, lifetime, size, rotation, colour).
        let mut position = Vec3::ZERO;
        let mut direction = Vec3::Y;
        let mut world_velocity = Vec3::ZERO;
        let mut lifetime = e.lifetime_at(0.5);
        let mut size = e.size.sample(0.5).max(0.0);
        let (mut rotation, mut spin) = (0.0, 0.0);
        let mut base_color = e.color;
        for op in programs.spawn.ops() {
            match *op {
                SpawnOp::Nop => {}
                SpawnOp::Shape => {
                    let (at, dir) = shape_sample(&e.shape, rng);
                    let randomness = if e.direction_randomness.is_finite() {
                        e.direction_randomness.clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let random_dir = rng.unit_vector();
                    position = at;
                    direction = dir
                        .lerp(random_dir, randomness)
                        .try_normalize()
                        .unwrap_or(random_dir);
                }
                SpawnOp::Velocity => {
                    // The shape is stretched by the entity's scale; the speed is in world
                    // units.
                    let speed = e.speed.sample(rng.next_f32());
                    world_velocity += pose.rotation * (direction * speed);
                }
                SpawnOp::Lifetime => lifetime = e.lifetime_at(rng.next_f32()),
                SpawnOp::Size => size = e.size.sample(rng.next_f32()).max(0.0),
                SpawnOp::Rotation => {
                    rotation = e.rotation.sample(rng.next_f32()).to_radians();
                    spin = e.angular_velocity.sample(rng.next_f32()).to_radians();
                }
                SpawnOp::Color => {
                    let mix = rng.next_f32();
                    base_color = match e.color_alt {
                        Some(alt) if alt.is_finite() => e.color.lerp(alt, mix),
                        _ => e.color,
                    };
                }
                SpawnOp::AddVelocity(v) => world_velocity += v,
            }
        }
        let world_velocity = world_velocity + emission.velocity;
        let (position, velocity) = match (e.space, emission.origin) {
            (SimulationSpace::World, None) => {
                (pose.affine.transform_point3(position), world_velocity)
            }
            (SimulationSpace::World, Some(origin)) => (
                pose.affine.transform_vector3(position) + origin,
                world_velocity,
            ),
            (SimulationSpace::Local, None) => (position, pose.to_local * world_velocity),
            (SimulationSpace::Local, Some(origin)) => (
                position + pose.to_local * (origin - Vec3::from(pose.affine.translation)),
                pose.to_local * world_velocity,
            ),
        };
        let color = base_color * emission.color;
        let frames = e.flipbook.frame_count();
        let start_frame = if e.flipbook.random_start && frames > 1 {
            (rng.next_u64() % u64::from(frames)) as u32
        } else {
            0
        };
        // Only mesh particles draw an axis, so billboard effects keep their random stream.
        let axis = if e.mesh.is_some() {
            rng.unit_vector()
        } else {
            Vec3::Y
        };
        let mut p = Particle {
            position,
            velocity,
            age: 0.0,
            lifetime,
            size,
            rotation,
            spin,
            color: if color.is_finite() { color } else { Vec4::ONE },
            start_frame,
            axis,
            trail: NO_TRAIL,
            serial: self.born,
            gpu_slot: NO_GPU_SLOT,
        };
        self.born = self.born.wrapping_add(1);
        if pre_age > 0.0 {
            if pre_age >= lifetime {
                // Born and dead within this step: it still counted as emitted.
                return true;
            }
            p.age = pre_age;
            // The update modules over the part of the step it lived, without turbulence,
            // with the curves at its age now (good enough for a part of a step).
            let t = p.t();
            let (velocity, speed, spin) = programs
                .update
                .velocity(p.position, p.velocity, t, pre_age, None);
            p.velocity = velocity;
            p.position += p.velocity * (pre_age * speed);
            p.rotation += p.spin * pre_age * spin;
        }
        if p.position.is_finite() && p.velocity.is_finite() {
            if let Some(g) = &mut self.gpu {
                p.gpu_slot = g.take(p.lifetime - p.age);
            }
            let local = (e.space == SimulationSpace::Local).then_some(pose);
            record(
                &mut self.events,
                self.triggers,
                SubEmitterTrigger::Birth,
                p.position,
                p.velocity,
                p.color,
                local,
            );
            self.particles.push(p);
        }
        true
    }
}

/// An emitter's spawn and update modules compiled for one step (see
/// [`crate::particle_stack`]).
struct Programs<'a> {
    spawn: SpawnProgram,
    update: UpdateProgram<'a>,
}

impl<'a> Programs<'a> {
    /// The programs of `e` at `pose` for a step of `dt` seconds.
    fn new(e: &'a ParticleEmitter, pose: &EmitterPose, dt: f32) -> Self {
        Self {
            spawn: SpawnProgram::new(e, pose.rotation),
            update: UpdateProgram::new(e, &pose.sim_space(e.space), dt),
        }
    }
}

/// Collides particle `p`, which moved from `from` to its position this step (in its
/// emitter's space; `local` is the emitter's pose for local-space emitters), against `c`
/// (and `colliders` when given). On a hit, moves it out of the surface, applies the
/// response and returns its new world-space velocity and the speed it hit the surface with.
fn collide(
    c: &CollisionSetup,
    p: &mut Particle,
    from: Vec3,
    local: Option<&EmitterPose>,
    colliders: Option<&dyn ParticleColliders>,
) -> Option<(Vec3, f32)> {
    let (from_w, to_w, velocity_w) = match local {
        None => (from, p.position, p.velocity),
        Some(pose) => (
            pose.affine.transform_point3(from),
            pose.affine.transform_point3(p.position),
            pose.affine.transform_vector3(p.velocity),
        ),
    };
    let (rest, normal) = c.first_hit(from_w, to_w, colliders)?;
    let velocity = c.respond(velocity_w, normal);
    let (position, local_velocity) = match local {
        None => (rest, velocity),
        Some(pose) => (
            pose.to_local * (rest - Vec3::from(pose.affine.translation)),
            pose.to_local * velocity,
        ),
    };
    if !(position.is_finite() && local_velocity.is_finite()) {
        return None;
    }
    p.position = position;
    p.velocity = local_velocity;
    Some((velocity, (-velocity_w.dot(normal)).max(0.0)))
}

/// Records a sub-emitter event when the emitter has sub-emitters for `trigger` (`triggers`
/// holds their bits) and the bound allows; `position` and `velocity` are in the emitter's
/// space (`local` is its pose for local-space emitters) except a hit's `velocity`, which is
/// already in world space.
fn record(
    events: &mut Vec<SubEmitterEvent>,
    triggers: u8,
    trigger: SubEmitterTrigger,
    position: Vec3,
    velocity: Vec3,
    color: Vec4,
    local: Option<&EmitterPose>,
) {
    if triggers & trigger.bit() == 0 || events.len() >= MAX_SUB_EMITTER_EVENTS {
        return;
    }
    if events.capacity() == 0 {
        // Once, at its final size: the list never grows again.
        events.reserve_exact(MAX_SUB_EMITTER_EVENTS);
    }
    let world_velocity = trigger == SubEmitterTrigger::Collision;
    let (position, velocity) = match local {
        None => (position, velocity),
        Some(pose) => (
            pose.affine.transform_point3(position),
            if world_velocity {
                velocity
            } else {
                pose.affine.transform_vector3(velocity)
            },
        ),
    };
    events.push(SubEmitterEvent {
        trigger,
        position,
        velocity,
        color,
    });
}

/// A local position and direction for a new particle of `shape`.
fn shape_sample(shape: &EmitterShape, rng: &mut ParticleRng) -> (Vec3, Vec3) {
    let finite = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
    match *shape {
        EmitterShape::Point => (Vec3::ZERO, rng.unit_vector()),
        EmitterShape::Sphere { radius, surface } => {
            let dir = rng.unit_vector();
            let r = finite(radius).min(1e4);
            let d = if surface {
                r
            } else {
                r * rng.next_f32().cbrt()
            };
            (dir * d, dir)
        }
        EmitterShape::Cone { angle, radius } => {
            let r = finite(radius).min(1e4) * rng.next_f32().sqrt();
            let a = rng.next_f32() * std::f32::consts::TAU;
            let half = finite(angle).min(180.0).to_radians();
            // Uniform over the spherical cap of half angle `half` around +Y.
            let cos_t = 1.0 - rng.next_f32() * (1.0 - half.cos());
            let sin_t = (1.0 - cos_t * cos_t).max(0.0).sqrt();
            let phi = rng.next_f32() * std::f32::consts::TAU;
            (
                Vec3::new(r * a.cos(), 0.0, r * a.sin()),
                Vec3::new(sin_t * phi.cos(), cos_t, sin_t * phi.sin()),
            )
        }
        EmitterShape::Box { half_extents } => {
            let h = Vec3::new(
                finite(half_extents.x),
                finite(half_extents.y),
                finite(half_extents.z),
            )
            .min(Vec3::splat(1e4));
            let p = Vec3::new(
                (rng.next_f32() * 2.0 - 1.0) * h.x,
                (rng.next_f32() * 2.0 - 1.0) * h.y,
                (rng.next_f32() * 2.0 - 1.0) * h.z,
            );
            (p, Vec3::Y)
        }
    }
}

/// Simulates every emitter of a world. The game owns one (`GameState::particles`); the
/// editor owns a [`Self::preview`] one for edit mode.
#[derive(Debug, Default)]
pub struct ParticleSystem {
    /// Reused list of emitter entities.
    ids: Vec<EntityId>,
    /// Edit-mode preview: every emitter plays, whatever `play_on_start` says (except the
    /// targets of sub-emitters, which wait for their events like in a game).
    preview: bool,
    /// The sub-emitter targets of the preview's emitters (sorted, deduplicated).
    targets: Vec<EntityId>,
    /// The emitters with sub-emitter events this frame and how many they recorded.
    pending: Vec<(EntityId, usize)>,
    /// The events of the emitter being applied (room for [`MAX_SUB_EMITTER_EVENTS`]).
    events: Vec<SubEmitterEvent>,
    /// The sub-emitters of the emitter whose events are being applied.
    subs: Vec<SubEmitter>,
    /// A renderer draws this world and may simulate emitters on the GPU
    /// ([`Self::set_gpu`]).
    gpu: bool,
}

impl ParticleSystem {
    /// The system of a running game.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An edit-mode preview system: emitters play without waiting for a script.
    #[must_use]
    pub fn preview() -> Self {
        Self {
            preview: true,
            ..Self::default()
        }
    }

    /// Lets emitters with [`ParticleEmitter::gpu`] run on the GPU (`on`): set by hosts whose
    /// renderer draws this world every frame (the player, the editor's viewport), never by
    /// headless runs, which keep simulating every emitter on the CPU. An emitter using a
    /// CPU-only module ([`ParticleEmitter::gpu_unsupported_reason`]) stays on the CPU.
    pub fn set_gpu(&mut self, on: bool) {
        self.gpu = on;
    }

    /// Whether GPU simulation is allowed (see [`Self::set_gpu`]).
    #[must_use]
    pub fn gpu(&self) -> bool {
        self.gpu
    }

    /// Advances every active emitter of `world` by `dt` seconds (`unscaled_dt` for emitters
    /// with `unscaled_time`), creating states for new emitters and dropping states whose
    /// emitter component was removed. Particles collide with planes only; see
    /// [`Self::update_with`].
    pub fn update(&mut self, world: &mut World, dt: f64, unscaled_dt: f64) {
        self.update_with(world, dt, unscaled_dt, None);
    }

    /// [`Self::update`] with the physics colliders particles collide with (emitters with
    /// [`ember_core::ParticleCollision::colliders`]), then applies the sub-emitter events
    /// of the frame.
    pub fn update_with(
        &mut self,
        world: &mut World,
        dt: f64,
        unscaled_dt: f64,
        colliders: Option<&dyn ParticleColliders>,
    ) {
        self.ids.clear();
        self.ids.extend(
            world
                .ecs()
                .query::<(&Uid, &ParticleEmitter)>()
                .iter()
                .map(|(u, _)| u.0),
        );
        self.ids.sort_unstable();
        if self.preview {
            self.targets.clear();
            for e in world.ecs().query::<&ParticleEmitter>().iter() {
                self.targets
                    .extend(e.active_sub_emitters().map(|sub| sub.emitter));
            }
            self.targets.sort_unstable();
            self.targets.dedup();
        }
        for i in 0..self.ids.len() {
            let id = self.ids[i];
            if !world.is_active(id) {
                continue;
            }
            let preview = self.preview && self.targets.binary_search(&id).is_err();
            if !world.has::<ParticleState>(id) {
                let Some(state) = world
                    .get::<ParticleEmitter>(id)
                    .map(|e| initial_state(&e, world, id, preview || e.play_on_start))
                else {
                    continue;
                };
                let _ = world.insert_local(id, state);
            }
            // The live particles concern the emitter only: a local edit,
            // which the transform pass and the physics sync skip.
            let (Some(emitter), Some(mut state)) = (
                world.get::<ParticleEmitter>(id),
                world.get_mut_local::<ParticleState>(id),
            ) else {
                continue;
            };
            // Editing the space, seed or shape starts the preview over: particles would
            // otherwise jump (world ↔ local) or keep the old pattern.
            if preview && state.origin != StateOrigin::of(&emitter) {
                let play = !state.stopped;
                *state = initial_state(&emitter, world, id, play);
                state.stopped = !play;
            }
            // GPU or CPU: switching keeps emitting (and starts the pool over when its size
            // changed).
            let gpu = self.gpu && emitter.gpu && emitter.gpu_unsupported_reason().is_none();
            if state
                .gpu
                .as_ref()
                .is_some_and(|g| g.capacity != emitter.capacity(true))
            {
                state.set_gpu(false, &emitter);
            }
            state.set_gpu(gpu, &emitter);
            let step = if emitter.unscaled_time {
                unscaled_dt
            } else {
                dt
            };
            if preview {
                // Non-looping effects loop so they stay visible while edited (an emitter the
                // user stopped stays stopped).
                if !state.is_alive() && !state.stopped {
                    state.play(&emitter, world, id);
                }
            }
            if state.is_alive() {
                let pose = EmitterPose::of(world, id);
                state.step(&emitter, &pose, step as f32, colliders);
            }
            if !state.events.is_empty() {
                self.pending.push((id, state.events.len()));
            }
        }
        self.apply_sub_emitters(world);
        // States whose emitter was removed.
        self.ids.clear();
        self.ids.extend(
            world
                .ecs()
                .query::<(&Uid, &ParticleState)>()
                .without::<&ParticleEmitter>()
                .iter()
                .map(|(u, _)| u.0),
        );
        for &id in &self.ids {
            world.remove::<ParticleState>(id);
        }
    }
}

impl ParticleSystem {
    /// Spawns the particles of the frame's sub-emitter events in their targets, emitter by
    /// emitter in ascending id. Only the events recorded before this started are applied:
    /// the ones the spawned particles record fire next frame. Targets that are missing,
    /// inactive or have no state yet (never simulated) spawn nothing.
    fn apply_sub_emitters(&mut self, world: &World) {
        if self.events.capacity() < MAX_SUB_EMITTER_EVENTS {
            self.events.reserve_exact(MAX_SUB_EMITTER_EVENTS);
        }
        for &(id, count) in &self.pending {
            self.events.clear();
            self.subs.clear();
            {
                let (Some(e), Some(mut state)) = (
                    world.get::<ParticleEmitter>(id),
                    world.get_mut_local::<ParticleState>(id),
                ) else {
                    continue;
                };
                let count = count.min(state.events.len());
                self.events.extend(state.events.drain(..count));
                self.subs.extend(e.active_sub_emitters().copied());
            }
            for event in &self.events {
                for sub in self.subs.iter().filter(|s| s.trigger == event.trigger) {
                    spawn_sub_emission(world, sub, event);
                }
            }
        }
        self.pending.clear();
        self.events.clear();
    }
}

/// Spawns the particles `sub` emits for `event` in its target.
fn spawn_sub_emission(world: &World, sub: &SubEmitter, event: &SubEmitterEvent) {
    let target = sub.emitter;
    if !world.is_active(target) {
        return;
    }
    let (Some(e), Some(mut state)) = (
        world.get::<ParticleEmitter>(target),
        world.get_mut_local::<ParticleState>(target),
    ) else {
        return;
    };
    let pose = EmitterPose::of(world, target);
    let programs = Programs::new(&e, &pose, 0.0);
    state.triggers = e.sub_emitter_triggers();
    let emission = Emission {
        origin: Some(event.position),
        velocity: event.velocity * sub.inherit_velocity_clamped(),
        color: if sub.inherit_color && event.color.is_finite() {
            event.color
        } else {
            Vec4::ONE
        },
    };
    for _ in 0..sub.count_clamped() {
        if !state.spawn(&e, &pose, 0.0, &programs, emission) {
            break;
        }
    }
}

/// A new emitter's state: started (with prewarm) when `play`.
fn initial_state(
    emitter: &ParticleEmitter,
    world: &World,
    id: EntityId,
    play: bool,
) -> ParticleState {
    let mut state = ParticleState::new(emitter, id, false);
    if play {
        state.play(emitter, world, id);
    }
    state
}

/// Creates the state of `id`'s emitter when it has not been simulated yet, exactly as the
/// game's [`ParticleSystem`] would (playing and prewarmed when `play_on_start`), so scripts
/// can query and drive it in `on_start`. `Err` names the problem for script errors.
pub fn ensure_state(world: &mut World, id: EntityId) -> Result<(), String> {
    if world.has::<ParticleState>(id) {
        return Ok(());
    }
    let state = {
        let e = world
            .get::<ParticleEmitter>(id)
            .ok_or_else(|| format!("entity {id} has no particle_emitter component"))?;
        initial_state(&e, world, id, e.play_on_start)
    };
    world
        .insert_local(id, state)
        .map_err(|e| format!("entity {id}: {e}"))
}

/// What [`play`], [`stop`], [`clear`] and [`burst`] act on: the emitter component and its
/// state.
fn with_state<R>(
    world: &mut World,
    id: EntityId,
    f: impl FnOnce(&ParticleEmitter, &mut ParticleState, &World) -> R,
) -> Result<R, String> {
    ensure_state(world, id)?;
    let emitter = world
        .get::<ParticleEmitter>(id)
        .ok_or_else(|| format!("entity {id} has no particle_emitter component"))?;
    let mut state = world
        .get_mut_local::<ParticleState>(id)
        .ok_or_else(|| format!("entity {id} has no particle state"))?;
    Ok(f(&emitter, &mut state, world))
}

/// (Re)starts `id`'s emitter.
pub fn play(world: &mut World, id: EntityId) -> Result<(), String> {
    with_state(world, id, |e, s, w| s.play(e, w, id))
}

/// Stops `id`'s emitter (live particles finish).
pub fn stop(world: &mut World, id: EntityId) -> Result<(), String> {
    with_state(world, id, |_, s, _| s.stop())
}

/// Removes `id`'s live particles.
pub fn clear(world: &mut World, id: EntityId) -> Result<(), String> {
    with_state(world, id, |_, s, _| s.clear())
}

/// Emits `count` particles from `id` at once; returns how many were emitted.
pub fn burst(world: &mut World, id: EntityId, count: u32) -> Result<u32, String> {
    with_state(world, id, |e, s, w| s.burst(e, w, id, count))
}

/// `(playing, live particles)` of `id`'s emitter (`(false, 0)` before it first ran).
#[must_use]
pub fn status(world: &World, id: EntityId) -> (bool, usize) {
    world
        .get::<ParticleState>(id)
        .map_or((false, 0), |s| (s.is_playing(), s.live_count()))
}

/// Reusable buffers for [`extract`].
#[derive(Debug, Default)]
pub struct ParticleExtraction {
    ids: Vec<EntityId>,
    /// When set, only these emitters are drawn (the editor's local view, see
    /// [`crate::render::SceneRenderer::set_isolation`]).
    pub only: Option<std::sync::Arc<ember_core::IdSet>>,
    /// This frame's batches.
    pub batches: Vec<ParticleBatch>,
    /// This frame's particles.
    pub instances: Vec<ParticleInstance>,
    /// This frame's GPU-simulated emitters.
    pub gpu: Vec<GpuParticleEmitter>,
    /// The particles born in their pools since the last frame.
    pub gpu_spawns: Vec<GpuParticleSpawn>,
}

/// Collects the billboards of every active emitter of `world` (ascending entity id).
/// `transform_of` gives an entity's drawn world matrix (local-space particles follow it);
/// `texture` resolves a texture path to a GPU handle.
pub fn extract(
    world: &World,
    exposure_ev: f32,
    out: &mut ParticleExtraction,
    transform_of: &dyn Fn(EntityId) -> Mat4,
    texture: &mut dyn FnMut(&str) -> Option<TextureHandle>,
) {
    out.batches.clear();
    out.instances.clear();
    out.gpu.clear();
    out.gpu_spawns.clear();
    out.ids.clear();
    out.ids.extend(
        world
            .ecs()
            .query::<(&Uid, &ParticleEmitter, &ParticleState)>()
            .iter()
            .filter(|(_, e, s)| {
                // Mesh particles, trails-only emitters and a switched-off Sprite Renderer
                // draw no billboards.
                s.on_gpu() || (!s.particles.is_empty() && e.draws_billboards())
            })
            .map(|(u, _, _)| u.0),
    );
    out.ids.sort_unstable();
    for i in 0..out.ids.len() {
        let id = out.ids[i];
        if !world.is_active(id) || out.only.as_ref().is_some_and(|only| !only.contains(&id)) {
            continue;
        }
        let (Some(e), Some(state)) = (
            world.get::<ParticleEmitter>(id),
            world.get::<ParticleState>(id),
        ) else {
            continue;
        };
        if let Some(g) = &state.gpu {
            let texture = e.texture.as_deref().and_then(&mut *texture);
            extract_gpu(&e, &state, g, transform_of(id), texture, exposure_ev, out);
            continue;
        }
        let local = (e.space == SimulationSpace::Local).then(|| transform_of(id));
        let intensity = e.exposed_intensity(exposure_ev);
        let life = e.life_view();
        let first = out.instances.len() as u32;
        out.instances.extend(state.particles.iter().map(|p| {
            let t = p.t();
            let position = local.map_or(p.position, |m| m.transform_point3(p.position));
            ParticleInstance {
                position,
                size: p.size * life.size(t),
                color: p.color * life.color(t) * Vec4::new(intensity, intensity, intensity, 1.0),
                rotation: p.rotation,
                frame: e.flipbook.frame(t, p.age, p.start_frame),
            }
        }));
        let count = out.instances.len() as u32 - first;
        out.batches.push(ParticleBatch {
            texture: e.texture.as_deref().and_then(&mut *texture),
            blend: match e.blend {
                ParticleBlend::Additive => ParticleBlendMode::Additive,
                ParticleBlend::Alpha => ParticleBlendMode::Alpha,
            },
            flipbook: e.flipbook.grid(),
            first,
            count,
            soft_distance: e.soft_distance_clamped(),
            lit: e.lit_clamped(),
        });
    }
}

/// Adds GPU-simulated emitter `e` (state `state`, pool `g`, drawn at `world`) to `out`:
/// its parameters, its clock and its recent births (each renderer writes those its pool
/// does not hold yet). Reads only: several renderers may draw one world.
fn extract_gpu(
    e: &ParticleEmitter,
    state: &ParticleState,
    g: &GpuSlots,
    world: Mat4,
    texture: Option<TextureHandle>,
    exposure_ev: f32,
    out: &mut ParticleExtraction,
) {
    let first = out.gpu_spawns.len() as u32;
    out.gpu_spawns
        .extend(state.particles.iter().map(|p| GpuParticleSpawn {
            slot: p.gpu_slot,
            serial: p.serial,
            position: p.position,
            velocity: p.velocity,
            age: p.age,
            lifetime: p.lifetime,
            size: p.size,
            rotation: p.rotation,
            spin: p.spin,
            color: p.color,
            start_frame: p.start_frame,
        }));
    let curve = |c: &ember_core::ParticleCurve| {
        (!c.keys.is_empty()).then(|| ember_renderer::gpu_particles::sample_curve(|t| c.evaluate(t)))
    };
    let colored = !e.color_over_lifetime.keys.is_empty() || !e.alpha_over_lifetime.keys.is_empty();
    let local = e.space == SimulationSpace::Local;
    out.gpu.push(GpuParticleEmitter {
        pool: g.pool,
        capacity: g.capacity,
        active: g.active,
        clock: g.clock,
        generation: g.generation,
        spawns_first: first,
        spawns_count: out.gpu_spawns.len() as u32 - first,
        gravity: g.gravity,
        drag: e.drag_clamped(),
        noise: if e.noise.active() {
            GpuParticleNoise {
                strength: e.noise.strength,
                frequency: e.noise.frequency,
                scroll: e.noise.scroll,
                octaves: e.noise.octaves,
                time: state.noise_time,
            }
        } else {
            GpuParticleNoise::default()
        },
        curves: GpuParticleCurves {
            speed: curve(&e.speed_over_lifetime),
            spin: curve(&e.spin_over_lifetime),
            size: curve(&e.size_over_lifetime),
            color: colored
                .then(|| ember_renderer::gpu_particles::sample_curve(|t| e.lifetime_color(t))),
        },
        intensity: e.exposed_intensity(exposure_ev),
        to_world: if local { world } else { Mat4::IDENTITY },
        center: world.w_axis.truncate(),
        texture,
        blend: match e.blend {
            ParticleBlend::Additive => ParticleBlendMode::Additive,
            ParticleBlend::Alpha => ParticleBlendMode::Alpha,
        },
        flipbook: e.flipbook.grid(),
        flipbook_fps: e.flipbook.fps,
        soft_distance: e.soft_distance_clamped(),
        lit: e.lit_clamped(),
    });
}

/// Reusable buffers for [`extract_lights`].
#[derive(Debug, Default)]
pub struct ParticleLightExtraction {
    ids: Vec<EntityId>,
    /// This frame's candidate lights with their squared distance to the camera.
    candidates: Vec<(f32, PointLightDesc)>,
    /// Distance and index of each candidate, for picking the nearest.
    order: Vec<(f32, usize)>,
}

/// Appends the point lights carried by the particles of every active emitter with
/// [`ember_core::ParticleLights`] to `out`. Each emitter lights its oldest selected
/// particles, up to its `max_lights`; across emitters the `budget` lights nearest to
/// `camera` are kept (at most [`MAX_PARTICLE_LIGHTS`]; the caller passes what the scene's
/// own lights leave free, so particles never push a placed light out). Lights keep ascending
/// emitter id and particle order. `transform_of` gives an entity's drawn world matrix
/// (local-space particles follow it).
pub fn extract_lights(
    world: &World,
    scratch: &mut ParticleLightExtraction,
    transform_of: &dyn Fn(EntityId) -> Mat4,
    camera: Vec3,
    budget: usize,
    out: &mut Vec<PointLightDesc>,
) {
    scratch.candidates.clear();
    scratch.ids.clear();
    let budget = budget.min(MAX_PARTICLE_LIGHTS as usize);
    if budget == 0 {
        return;
    }
    scratch.ids.extend(
        world
            .ecs()
            .query::<(&Uid, &ParticleEmitter, &ParticleState)>()
            .iter()
            .filter(|(_, e, s)| e.lights_active() && !s.particles.is_empty())
            .map(|(u, _, _)| u.0),
    );
    scratch.ids.sort_unstable();
    for &id in &scratch.ids {
        if !world.is_active(id) {
            continue;
        }
        let (Some(e), Some(state)) = (
            world.get::<ParticleEmitter>(id),
            world.get::<ParticleState>(id),
        ) else {
            continue;
        };
        let l = &e.lights;
        let life = e.life_view();
        let local = (e.space == SimulationSpace::Local).then(|| transform_of(id));
        let fixed = if l.color.is_finite() {
            l.color.max(Vec3::ZERO)
        } else {
            Vec3::ONE
        };
        let mut left = l.max_lights_clamped();
        for p in &state.particles {
            if left == 0 {
                break;
            }
            if !l.carries(p.serial) {
                continue;
            }
            left -= 1;
            let t = p.t();
            let tint = p.color * life.color(t);
            let color = if l.use_particle_color {
                tint.truncate().max(Vec3::ZERO)
            } else {
                fixed
            };
            let mut intensity = l.intensity_clamped();
            if l.alpha_affects_intensity {
                intensity *= tint.w.clamp(0.0, 1.0);
            }
            let mut range = l.range_clamped();
            if l.size_affects_range {
                range *= (p.size * life.size(t)).max(0.0);
            }
            let position = local.map_or(p.position, |m| m.transform_point3(p.position));
            if !(intensity > 0.0 && range > 0.0 && color.max_element() > 0.0)
                || !position.is_finite()
                || !color.is_finite()
                || !range.is_finite()
            {
                continue;
            }
            scratch.candidates.push((
                position.distance_squared(camera),
                PointLightDesc {
                    position,
                    color,
                    intensity,
                    range: range.min(1000.0),
                    ..PointLightDesc::default()
                },
            ));
        }
    }
    let candidates = &scratch.candidates;
    if candidates.len() > budget {
        // Keep the nearest (ties broken by order, so the choice is deterministic), then
        // restore emitter and particle order.
        let order = &mut scratch.order;
        order.clear();
        order.extend(candidates.iter().enumerate().map(|(i, (d, _))| (*d, i)));
        order.select_nth_unstable_by(budget - 1, |a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let kept = &mut order[..budget];
        kept.sort_unstable_by_key(|&(_, i)| i);
        out.extend(kept.iter().map(|&(_, i)| candidates[i].1));
    } else {
        out.extend(candidates.iter().map(|(_, light)| *light));
    }
}

#[cfg(test)]
mod tests {
    use ember_core::particles::{
        FloatRange, MAX_LIFETIME, MAX_PARTICLES, ParticleBurst, ParticleCurve,
    };
    use ember_core::{Inactive, Transform};

    use super::*;

    fn world_with(e: ParticleEmitter) -> (World, EntityId) {
        let mut w = World::new();
        let id = w.spawn_named("Emitter");
        w.insert(id, Transform::default()).unwrap();
        w.insert(id, e).unwrap();
        w.update_global_transforms();
        (w, id)
    }

    fn count(w: &World, id: EntityId) -> usize {
        status(w, id).1
    }

    fn run(sys: &mut ParticleSystem, w: &mut World, frames: u32, dt: f64) {
        for _ in 0..frames {
            sys.update(w, dt, dt);
        }
    }

    #[test]
    fn rate_emits_the_expected_number() {
        let (mut w, id) = world_with(ParticleEmitter {
            rate: 30.0,
            lifetime: FloatRange::constant(10.0),
            ..ParticleEmitter::default()
        });
        let mut sys = ParticleSystem::new();
        run(&mut sys, &mut w, 60, 1.0 / 60.0);
        assert_eq!(count(&w, id), 30);
        // Frame rate independent: 10 frames of 0.1 s emit the same.
        let (mut w2, id2) = world_with(ParticleEmitter {
            rate: 30.0,
            lifetime: FloatRange::constant(10.0),
            ..ParticleEmitter::default()
        });
        run(&mut sys, &mut w2, 10, 0.1);
        assert_eq!(count(&w2, id2), 30);
    }

    #[test]
    fn particles_die_after_their_lifetime() {
        let (mut w, id) = world_with(ParticleEmitter {
            rate: 0.0,
            bursts: vec![ParticleBurst {
                count: 10,
                ..ParticleBurst::default()
            }],
            lifetime: FloatRange::constant(0.5),
            looping: false,
            ..ParticleEmitter::default()
        });
        let mut sys = ParticleSystem::new();
        sys.update(&mut w, 0.1, 0.1);
        assert_eq!(count(&w, id), 10);
        run(&mut sys, &mut w, 3, 0.1);
        assert_eq!(count(&w, id), 10);
        run(&mut sys, &mut w, 2, 0.1);
        assert_eq!(count(&w, id), 0);
    }

    #[test]
    fn bursts_fire_once_per_cycle_and_repeat() {
        let (mut w, id) = world_with(ParticleEmitter {
            rate: 0.0,
            duration: 1.0,
            bursts: vec![ParticleBurst {
                time: 0.25,
                count: 5,
                cycles: 2,
                interval: 0.5,
            }],
            lifetime: FloatRange::constant(100.0),
            ..ParticleEmitter::default()
        });
        let mut sys = ParticleSystem::new();
        run(&mut sys, &mut w, 2, 0.1);
        assert_eq!(count(&w, id), 0);
        run(&mut sys, &mut w, 2, 0.1);
        assert_eq!(count(&w, id), 5, "0.25 s");
        run(&mut sys, &mut w, 6, 0.1);
        assert_eq!(count(&w, id), 10, "0.75 s");
        // The next cycle fires again; a big step crossing two cycles fires both.
        sys.update(&mut w, 2.0, 2.0);
        assert_eq!(count(&w, id), 30);
    }

    #[test]
    fn non_looping_emitters_stop_after_one_cycle() {
        let (mut w, id) = world_with(ParticleEmitter {
            rate: 10.0,
            duration: 1.0,
            looping: false,
            lifetime: FloatRange::constant(0.2),
            ..ParticleEmitter::default()
        });
        let mut sys = ParticleSystem::new();
        run(&mut sys, &mut w, 11, 0.1);
        assert!(!status(&w, id).0, "stopped after the cycle");
        run(&mut sys, &mut w, 5, 0.1);
        assert_eq!(count(&w, id), 0, "and the last particles died");
        play(&mut w, id).unwrap();
        assert!(status(&w, id).0);
        run(&mut sys, &mut w, 5, 0.1);
        assert!(count(&w, id) > 0);
    }

    #[test]
    fn the_preview_loops_finished_effects_but_not_stopped_ones() {
        let (mut w, id) = world_with(ParticleEmitter {
            rate: 10.0,
            duration: 0.5,
            looping: false,
            lifetime: FloatRange::constant(0.2),
            ..ParticleEmitter::default()
        });
        let mut preview = ParticleSystem::preview();
        let mut phases = Vec::new();
        for _ in 0..20 {
            run(&mut preview, &mut w, 1, 0.1);
            phases.push(status(&w, id).0);
        }
        let ended = phases.iter().position(|p| !p).unwrap();
        assert!(
            phases[ended..].contains(&true),
            "restarted after the cycle ended: {phases:?}"
        );
        stop(&mut w, id).unwrap();
        run(&mut preview, &mut w, 20, 0.1);
        assert_eq!(
            status(&w, id),
            (false, 0),
            "a stopped emitter stays stopped"
        );
        assert!(w.get::<ParticleState>(id).unwrap().is_stopped());
        play(&mut w, id).unwrap();
        assert!(!w.get::<ParticleState>(id).unwrap().is_stopped());
        run(&mut preview, &mut w, 2, 0.1);
        assert!(count(&w, id) > 0);
    }

    #[test]
    fn start_delay_and_play_on_start() {
        let (mut w, id) = world_with(ParticleEmitter {
            rate: 10.0,
            start_delay: 0.5,
            lifetime: FloatRange::constant(10.0),
            ..ParticleEmitter::default()
        });
        let mut sys = ParticleSystem::new();
        run(&mut sys, &mut w, 5, 0.1);
        assert_eq!(count(&w, id), 0);
        run(&mut sys, &mut w, 5, 0.1);
        assert_eq!(count(&w, id), 5);

        let (mut w, id) = world_with(ParticleEmitter {
            play_on_start: false,
            ..ParticleEmitter::default()
        });
        run(&mut sys, &mut w, 30, 0.1);
        assert_eq!(status(&w, id), (false, 0));
        // The preview plays it anyway.
        let mut preview = ParticleSystem::preview();
        w.remove::<ParticleState>(id);
        run(&mut preview, &mut w, 30, 0.1);
        assert!(count(&w, id) > 0);
    }

    #[test]
    fn max_particles_is_a_hard_cap() {
        let (mut w, id) = world_with(ParticleEmitter {
            rate: 10_000.0,
            max_particles: 50,
            lifetime: FloatRange::constant(10.0),
            ..ParticleEmitter::default()
        });
        let mut sys = ParticleSystem::new();
        run(&mut sys, &mut w, 10, 0.1);
        assert_eq!(count(&w, id), 50);
        assert_eq!(burst(&mut w, id, 10).unwrap(), 0, "full");
        clear(&mut w, id).unwrap();
        assert_eq!(burst(&mut w, id, 1_000_000).unwrap(), 50);
    }

    #[test]
    fn simulation_is_deterministic_and_seeded() {
        let make = |seed| {
            let (mut w, id) = world_with(ParticleEmitter {
                seed,
                shape: EmitterShape::Sphere {
                    radius: 1.0,
                    surface: false,
                },
                gravity: Vec3::new(0.0, -9.81, 0.0),
                drag: 0.5,
                ..ParticleEmitter::default()
            });
            let mut sys = ParticleSystem::new();
            run(&mut sys, &mut w, 40, 1.0 / 60.0);
            w.get::<ParticleState>(id).unwrap().particles.clone()
        };
        assert_eq!(make(7), make(7));
        assert_ne!(make(7), make(8));
        // Seed 0 derives from the entity id, which is the same in both worlds.
        assert_eq!(make(0), make(0));
    }

    #[test]
    fn gravity_drag_and_shapes_move_particles() {
        let (mut w, id) = world_with(ParticleEmitter {
            rate: 0.0,
            speed: FloatRange::constant(0.0),
            gravity: Vec3::new(0.0, -10.0, 0.0),
            lifetime: FloatRange::constant(10.0),
            shape: EmitterShape::Point,
            ..ParticleEmitter::default()
        });
        let mut sys = ParticleSystem::new();
        sys.update(&mut w, 0.0, 0.0);
        burst(&mut w, id, 1).unwrap();
        run(&mut sys, &mut w, 10, 0.1);
        let p = w.get::<ParticleState>(id).unwrap().particles[0];
        assert!((p.velocity.y + 10.0).abs() < 1e-4, "{:?}", p.velocity);
        assert!(
            p.position.y < -4.0 && p.position.y > -6.0,
            "{:?}",
            p.position
        );

        // Shapes: cones go up within their angle, boxes stay inside, spheres at radius.
        let mut rng = ParticleRng::new(1);
        for _ in 0..500 {
            let (pos, dir) = shape_sample(
                &EmitterShape::Cone {
                    angle: 30.0,
                    radius: 0.5,
                },
                &mut rng,
            );
            assert!(dir.y >= 30f32.to_radians().cos() - 1e-5);
            assert!(pos.y == 0.0 && pos.length() <= 0.5 + 1e-5);
            let (pos, _) = shape_sample(
                &EmitterShape::Box {
                    half_extents: Vec3::new(1.0, 2.0, 3.0),
                },
                &mut rng,
            );
            assert!(pos.abs().cmple(Vec3::new(1.0, 2.0, 3.0)).all());
            let (pos, dir) = shape_sample(
                &EmitterShape::Sphere {
                    radius: 2.0,
                    surface: true,
                },
                &mut rng,
            );
            assert!((pos.length() - 2.0).abs() < 1e-4 && (dir.length() - 1.0).abs() < 1e-4);
            let (_, dir) = shape_sample(&EmitterShape::Point, &mut rng);
            assert!((dir.length() - 1.0).abs() < 1e-4);
        }
        // Garbage shapes produce finite samples.
        let (pos, dir) = shape_sample(
            &EmitterShape::Cone {
                angle: f32::NAN,
                radius: f32::INFINITY,
            },
            &mut rng,
        );
        assert!(pos.is_finite() && dir.is_finite());
    }

    #[test]
    fn world_and_local_space() {
        let emitter = ParticleEmitter {
            rate: 0.0,
            speed: FloatRange::constant(0.0),
            shape: EmitterShape::Point,
            lifetime: FloatRange::constant(10.0),
            ..ParticleEmitter::default()
        };
        for space in [SimulationSpace::World, SimulationSpace::Local] {
            let (mut w, id) = world_with(ParticleEmitter {
                space,
                ..emitter.clone()
            });
            w.insert(id, Transform::from_translation(Vec3::new(5.0, 0.0, 0.0)))
                .unwrap();
            w.update_global_transforms();
            let mut sys = ParticleSystem::new();
            sys.update(&mut w, 0.0, 0.0);
            burst(&mut w, id, 1).unwrap();
            // Move the emitter away; world particles stay, local ones follow.
            w.insert(id, Transform::from_translation(Vec3::new(9.0, 0.0, 0.0)))
                .unwrap();
            w.update_global_transforms();
            let mut out = ParticleExtraction::default();
            extract(
                &w,
                0.0,
                &mut out,
                &|e| w.global_transform(e).matrix(),
                &mut |_| None,
            );
            let x = out.instances[0].position.x;
            match space {
                SimulationSpace::World => assert!((x - 5.0).abs() < 1e-4),
                SimulationSpace::Local => assert!((x - 9.0).abs() < 1e-4),
            }
        }
    }

    /// A low exposure weight takes the scene exposure back out of the drawn colour, so a
    /// fire under a night exposure is not drawn many stops brighter.
    #[test]
    fn the_exposure_weight_reaches_the_drawn_colour() {
        let drawn = |weight: f32| {
            let (mut w, _) = world_with(ParticleEmitter {
                rate: 10.0,
                lifetime: FloatRange::constant(10.0),
                intensity: 2.0,
                exposure_weight: weight,
                ..ParticleEmitter::default()
            });
            let mut sys = ParticleSystem::new();
            run(&mut sys, &mut w, 3, 0.1);
            let mut out = ParticleExtraction::default();
            extract(&w, 4.0, &mut out, &|_| Mat4::IDENTITY, &mut |_| None);
            out.instances[0].color
        };
        let (physical, flat) = (drawn(1.0), drawn(0.0));
        assert!(
            (flat.x * 16.0 - physical.x).abs() < 1e-4,
            "{flat} vs {physical}"
        );
        assert_eq!(flat.w, physical.w, "alpha is untouched");
    }

    #[test]
    fn inactive_emitters_freeze_and_are_not_drawn() {
        let (mut w, id) = world_with(ParticleEmitter {
            rate: 10.0,
            lifetime: FloatRange::constant(10.0),
            ..ParticleEmitter::default()
        });
        let mut sys = ParticleSystem::new();
        run(&mut sys, &mut w, 5, 0.1);
        let before = count(&w, id);
        w.insert(id, Inactive {}).unwrap();
        run(&mut sys, &mut w, 5, 0.1);
        assert_eq!(count(&w, id), before);
        let mut out = ParticleExtraction::default();
        extract(&w, 0.0, &mut out, &|_| Mat4::IDENTITY, &mut |_| None);
        assert!(out.batches.is_empty());
        w.remove::<Inactive>(id);
        run(&mut sys, &mut w, 5, 0.1);
        assert!(count(&w, id) > before);
        // Paused (dt = 0): nothing moves.
        let snapshot = w.get::<ParticleState>(id).unwrap().particles.clone();
        run(&mut sys, &mut w, 5, 0.0);
        assert_eq!(w.get::<ParticleState>(id).unwrap().particles, snapshot);
        // Unscaled emitters keep going while paused.
        w.get_mut::<ParticleEmitter>(id).unwrap().unscaled_time = true;
        sys.update(&mut w, 0.0, 0.5);
        assert_ne!(w.get::<ParticleState>(id).unwrap().particles, snapshot);
    }

    #[test]
    fn extraction_applies_curves_gradients_and_flipbooks() {
        let (mut w, id) = world_with(ParticleEmitter {
            rate: 0.0,
            size: FloatRange::constant(2.0),
            lifetime: FloatRange::constant(1.0),
            size_over_lifetime: ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 0.0)]),
            color: Vec4::new(1.0, 0.5, 0.25, 1.0),
            intensity: 2.0,
            texture: Some("smoke.png".into()),
            blend: ParticleBlend::Alpha,
            flipbook: ember_core::Flipbook {
                columns: 2,
                rows: 2,
                fps: 0.0,
                random_start: false,
            },
            ..ParticleEmitter::default()
        });
        let mut sys = ParticleSystem::new();
        sys.update(&mut w, 0.0, 0.0);
        burst(&mut w, id, 3).unwrap();
        run(&mut sys, &mut w, 5, 0.1);
        let mut out = ParticleExtraction::default();
        let mut asked = Vec::new();
        extract(&w, 0.0, &mut out, &|_| Mat4::IDENTITY, &mut |p| {
            asked.push(p.to_string());
            None
        });
        assert_eq!(asked, vec!["smoke.png".to_string()]);
        assert_eq!(out.batches.len(), 1);
        let b = out.batches[0];
        assert_eq!(
            (b.count, b.blend, b.flipbook),
            (3, ParticleBlendMode::Alpha, (2, 2))
        );
        let p = out.instances[0];
        assert!((p.size - 1.0).abs() < 1e-4, "half way: size 2 × 0.5");
        assert_eq!(p.frame, 2);
        // The default gradient fades out after 15 % of the life (alpha 1 - 0.35 / 0.85 at the
        // half); intensity scales rgb only.
        let alpha = 1.0 - 0.35 / 0.85;
        assert!(
            p.color.abs_diff_eq(Vec4::new(2.0, 1.0, 0.5, alpha), 1e-4),
            "{:?}",
            p.color
        );
    }

    fn positions(w: &World, id: EntityId) -> Vec<Vec3> {
        let state = w.get::<ParticleState>(id).unwrap();
        state.particles().iter().map(|p| p.position).collect()
    }

    #[test]
    fn module_stacks_replay_old_effects_and_change_what_they_say() {
        use ember_core::particle_modules::{AddVelocityModule, ForceModule, ParticleModule};
        let base = ParticleEmitter {
            rate: 40.0,
            gravity: Vec3::new(0.0, -3.0, 0.0),
            drag: 0.5,
            noise: ember_core::particles::ParticleNoise {
                strength: 2.0,
                ..Default::default()
            },
            speed_over_lifetime: ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 0.3)]),
            seed: 7,
            ..ParticleEmitter::default()
        };
        let simulate = |e: ParticleEmitter| {
            let (mut w, id) = world_with(e);
            let mut sys = ParticleSystem::new();
            run(&mut sys, &mut w, 60, 1.0 / 60.0);
            (positions(&w, id), w, id)
        };
        // An effect saved before stacks and the same effect with its stack written out
        // replay the same particles.
        let (old, ..) = simulate(base.clone());
        let mut written = base.clone();
        written.materialize_modules();
        assert!(!written.modules.is_empty() && written.has_plain_stack());
        let (new, ..) = simulate(written.clone());
        assert!(!old.is_empty());
        assert_eq!(old, new);
        // Gravity switched off moves like no gravity at all.
        let gravity = written
            .module_stack()
            .iter()
            .position(|s| matches!(s.module, ParticleModule::Gravity))
            .unwrap();
        let mut off = written.clone();
        off.set_module_enabled(gravity, false).unwrap();
        let none = ParticleEmitter {
            gravity: Vec3::ZERO,
            ..base.clone()
        };
        assert_eq!(simulate(off).0, simulate(none).0);
        // A force in the stack pushes the particles; an added start velocity too.
        let mut pushed = written.clone();
        pushed
            .add_module(ParticleModule::Force(ForceModule {
                acceleration: Vec3::new(30.0, 0.0, 0.0),
                local: false,
            }))
            .unwrap();
        let mean_x = |p: &[Vec3]| p.iter().map(|p| p.x).sum::<f32>() / p.len() as f32;
        assert!(mean_x(&simulate(pushed).0) > mean_x(&old) + 1.0);
        let mut launched = written.clone();
        launched
            .add_module(ParticleModule::AddVelocity(AddVelocityModule {
                velocity: Vec3::new(0.0, 0.0, -5.0),
                local: false,
            }))
            .unwrap();
        let mean_z = |p: &[Vec3]| p.iter().map(|p| p.z).sum::<f32>() / p.len() as f32;
        assert!(mean_z(&simulate(launched).0) < mean_z(&old) - 1.0);
        // Rate off: nothing is born; Sprite Renderer off: nothing is drawn.
        let mut silent = written.clone();
        silent.set_module_enabled(0, false).unwrap();
        assert!(simulate(silent).0.is_empty());
        let mut hidden = written;
        let sprite = hidden
            .module_stack()
            .iter()
            .position(|s| matches!(s.module, ParticleModule::Sprite))
            .unwrap();
        assert_eq!(
            hidden.set_module_enabled(sprite, false),
            Err(ember_core::particle_modules::ModuleError::Required(
                "Sprite Renderer"
            )),
            "the Sprite Renderer stays on"
        );
        hidden.add_module(ParticleModule::Mesh).unwrap();
        let (_, w, _) = simulate(hidden);
        let mut out = ParticleExtraction::default();
        extract(&w, 0.0, &mut out, &|_| Mat4::IDENTITY, &mut |_| None);
        assert!(
            out.instances.is_empty(),
            "mesh particles draw no billboards"
        );
    }

    /// The Magic Swirl preset is what its stack says: the vortex's pull and the speed
    /// limit hold the motes on a ring about 0.6 m round the emitter while the force lifts
    /// them; without the speed limit the vortex flings them out.
    #[test]
    fn the_magic_swirl_preset_holds_a_rising_ring() {
        use ember_core::particle_modules::ParticleModule;
        let swirl = ember_core::EffectPreset::MagicSwirl.emitter();
        let simulate = |e: ParticleEmitter| {
            let (mut w, id) = world_with(e);
            let mut sys = ParticleSystem::new();
            run(&mut sys, &mut w, 150, 1.0 / 60.0);
            positions(&w, id)
        };
        let radius =
            |p: &[Vec3]| p.iter().map(|p| p.with_y(0.0).length()).sum::<f32>() / p.len() as f32;
        let ring = simulate(swirl.clone());
        assert!(ring.len() > 50);
        let r = radius(&ring);
        assert!((0.35..1.0).contains(&r), "a ring round the emitter: {r}");
        let high = ring.iter().map(|p| p.y).fold(f32::MIN, f32::max);
        assert!(high > 0.6, "the motes rise: {high}");
        let mut unlimited = swirl;
        let limit = unlimited
            .module_stack()
            .iter()
            .position(|s| matches!(s.module, ParticleModule::SpeedLimit(_)))
            .unwrap();
        unlimited.remove_module(limit).unwrap();
        let flung = radius(&simulate(unlimited));
        assert!(flung > 1.5 * r, "the limit keeps the ring: {flung} vs {r}");
    }

    #[test]
    fn speed_over_lifetime_scales_motion() {
        let still = ParticleEmitter {
            rate: 0.0,
            gravity: Vec3::ZERO,
            drag: 0.0,
            speed: FloatRange::constant(4.0),
            shape: EmitterShape::Cone {
                angle: 0.0,
                radius: 0.0,
            },
            lifetime: FloatRange::constant(10.0),
            speed_over_lifetime: ParticleCurve::from_keys(&[(0.0, 0.0)]),
            ..ParticleEmitter::default()
        };
        let (mut w, id) = world_with(still.clone());
        let mut sys = ParticleSystem::new();
        sys.update(&mut w, 0.0, 0.0);
        burst(&mut w, id, 4).unwrap();
        run(&mut sys, &mut w, 10, 0.1);
        let start = positions(&w, id);
        run(&mut sys, &mut w, 10, 0.1);
        assert_eq!(positions(&w, id), start, "speed × 0 holds them in place");
        // Half speed travels half as far as no curve.
        let (mut w1, a) = world_with(ParticleEmitter {
            speed_over_lifetime: ParticleCurve::default(),
            ..still.clone()
        });
        let (mut w2, b) = world_with(ParticleEmitter {
            speed_over_lifetime: ParticleCurve::from_keys(&[(0.0, 0.5)]),
            ..still
        });
        for (w, id) in [(&mut w1, a), (&mut w2, b)] {
            let mut sys = ParticleSystem::new();
            sys.update(w, 0.0, 0.0);
            burst(w, id, 1).unwrap();
            run(&mut sys, w, 10, 0.1);
        }
        let (full, half) = (positions(&w1, a)[0], positions(&w2, b)[0]);
        assert!(
            (half.length() * 2.0 - full.length()).abs() < 1e-3,
            "{half} {full}"
        );
    }

    #[test]
    fn spin_over_lifetime_scales_rotation() {
        let (mut w, id) = world_with(ParticleEmitter {
            rate: 0.0,
            lifetime: FloatRange::constant(10.0),
            angular_velocity: FloatRange::constant(90.0),
            rotation: FloatRange::constant(0.0),
            spin_over_lifetime: ParticleCurve::from_keys(&[(0.0, 0.0)]),
            ..ParticleEmitter::default()
        });
        let mut sys = ParticleSystem::new();
        sys.update(&mut w, 0.0, 0.0);
        burst(&mut w, id, 1).unwrap();
        run(&mut sys, &mut w, 10, 0.1);
        let state = w.get::<ParticleState>(id).unwrap();
        assert_eq!(state.particles()[0].rotation, 0.0);
    }

    #[test]
    fn rate_over_time_shapes_emission_over_the_cycle() {
        // rate·2t over a 1 s cycle: a quarter of the cycle's 100 in the first half.
        let (mut w, id) = world_with(ParticleEmitter {
            rate: 100.0,
            duration: 1.0,
            lifetime: FloatRange::constant(100.0),
            rate_over_time: ParticleCurve::from_keys(&[(0.0, 0.0), (1.0, 2.0)]),
            ..ParticleEmitter::default()
        });
        let mut sys = ParticleSystem::new();
        run(&mut sys, &mut w, 30, 1.0 / 60.0);
        assert_eq!(count(&w, id), 25);
        run(&mut sys, &mut w, 30, 1.0 / 60.0);
        assert_eq!(count(&w, id), 100);
        // The next cycle starts quiet again.
        run(&mut sys, &mut w, 6, 1.0 / 60.0);
        assert!(count(&w, id) <= 101, "{}", count(&w, id));
    }

    #[test]
    fn noise_moves_particles_deterministically() {
        let make = || {
            world_with(ParticleEmitter {
                rate: 0.0,
                gravity: Vec3::ZERO,
                speed: FloatRange::constant(0.0),
                lifetime: FloatRange::constant(10.0),
                noise: ember_core::ParticleNoise {
                    strength: 3.0,
                    ..ember_core::ParticleNoise::default()
                },
                ..ParticleEmitter::default()
            })
        };
        let mut runs = Vec::new();
        for _ in 0..2 {
            let (mut w, id) = make();
            let mut sys = ParticleSystem::new();
            sys.update(&mut w, 0.0, 0.0);
            burst(&mut w, id, 8).unwrap();
            let start = positions(&w, id);
            run(&mut sys, &mut w, 30, 1.0 / 30.0);
            let end = positions(&w, id);
            let moved = start
                .iter()
                .zip(&end)
                .filter(|(a, b)| a.distance(**b) > 0.05);
            assert!(moved.count() >= 6, "turbulence pushes the particles");
            runs.push(end);
        }
        assert_eq!(runs[0], runs[1], "same seed, same swirl");
    }

    #[test]
    fn extraction_applies_the_alpha_curve() {
        let (mut w, id) = world_with(ParticleEmitter {
            rate: 0.0,
            lifetime: FloatRange::constant(1.0),
            color_over_lifetime: ember_core::ParticleGradient::from_keys(&[(0.0, Vec4::ONE)]),
            alpha_over_lifetime: ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 0.0)]),
            ..ParticleEmitter::default()
        });
        let mut sys = ParticleSystem::new();
        sys.update(&mut w, 0.0, 0.0);
        burst(&mut w, id, 1).unwrap();
        run(&mut sys, &mut w, 5, 0.1);
        let mut out = ParticleExtraction::default();
        extract(&w, 0.0, &mut out, &|_| Mat4::IDENTITY, &mut |_| None);
        let a = out.instances[0].color.w;
        assert!((a - 0.5).abs() < 1e-3, "half way through: alpha {a}");
    }

    #[test]
    fn particles_carry_budgeted_lights_that_follow_and_fade_with_them() {
        use ember_core::ParticleLights;
        let lit = |lights: ParticleLights| ParticleEmitter {
            rate: 0.0,
            lifetime: FloatRange::constant(1.0),
            speed: FloatRange::constant(0.0),
            color: Vec4::new(1.0, 0.5, 0.25, 1.0),
            color_over_lifetime: ember_core::ParticleGradient::from_keys(&[(0.0, Vec4::ONE)]),
            alpha_over_lifetime: ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 0.0)]),
            lights,
            ..ParticleEmitter::default()
        };
        let on = ParticleLights {
            enabled: true,
            max_lights: 3,
            intensity: 4.0,
            range: 1.5,
            ..ParticleLights::default()
        };
        let (mut w, id) = world_with(lit(on));
        let mut sys = ParticleSystem::new();
        sys.update(&mut w, 0.0, 0.0);
        burst(&mut w, id, 10).unwrap();
        run(&mut sys, &mut w, 5, 0.1);
        let mut scratch = ParticleLightExtraction::default();
        let mut out = Vec::new();
        let ident = |_| Mat4::IDENTITY;
        extract_lights(&w, &mut scratch, &ident, Vec3::ZERO, 64, &mut out);
        assert_eq!(out.len(), 3, "the emitter's budget");
        let first = w.get::<ParticleState>(id).unwrap().particles()[0];
        assert_eq!(
            out[0].position, first.position,
            "the oldest particles keep lights"
        );
        assert_eq!(
            out[0].color,
            Vec3::new(1.0, 0.5, 0.25),
            "the particle's colour"
        );
        assert!(
            (out[0].intensity - 2.0).abs() < 1e-3,
            "faded with alpha: {}",
            out[0].intensity
        );
        assert_eq!(out[0].range, 1.5);
        // The frame budget keeps the nearest lights, in particle order.
        out.clear();
        extract_lights(&w, &mut scratch, &ident, first.position, 1, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].position, first.position);
        out.clear();
        extract_lights(&w, &mut scratch, &ident, Vec3::ZERO, 0, &mut out);
        assert!(out.is_empty(), "no free slots, no particle lights");
        // Local-space particles light from where the emitter is drawn.
        let moved = |_| Mat4::from_translation(Vec3::new(0.0, 0.0, 100.0));
        let (mut wl, idl) = world_with(ParticleEmitter {
            space: SimulationSpace::Local,
            ..lit(on)
        });
        sys.update(&mut wl, 0.0, 0.0);
        burst(&mut wl, idl, 1).unwrap();
        extract_lights(&wl, &mut scratch, &moved, Vec3::ZERO, 64, &mut out);
        assert!(out[0].position.z > 99.0, "{:?}", out[0].position);
        out.clear();
        // Fixed colour, size-scaled range, no fade.
        w.insert(
            id,
            lit(ParticleLights {
                use_particle_color: false,
                color: Vec3::new(0.0, 1.0, 0.0),
                size_affects_range: true,
                alpha_affects_intensity: false,
                ..on
            }),
        )
        .unwrap();
        extract_lights(&w, &mut scratch, &ident, Vec3::ZERO, 64, &mut out);
        assert_eq!(out[0].color, Vec3::Y);
        assert_eq!(out[0].intensity, 4.0);
        assert!((out[0].range - 1.5 * first.size).abs() < 1e-4);
        out.clear();
        // Off, inactive or without a share of particles: nothing.
        w.insert(id, lit(ParticleLights { ratio: 0.0, ..on }))
            .unwrap();
        extract_lights(&w, &mut scratch, &ident, Vec3::ZERO, 64, &mut out);
        assert!(out.is_empty());
        w.insert(id, lit(on)).unwrap();
        w.insert(id, Inactive {}).unwrap();
        extract_lights(&w, &mut scratch, &ident, Vec3::ZERO, 64, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn lights_do_not_change_the_effect_itself() {
        let base = ParticleEmitter {
            rate: 50.0,
            ..ParticleEmitter::default()
        };
        let (mut a, ia) = world_with(base.clone());
        let (mut b, ib) = world_with(ParticleEmitter {
            lights: ember_core::ParticleLights {
                enabled: true,
                ratio: 0.3,
                ..ember_core::ParticleLights::default()
            },
            ..base
        });
        let mut sa = ParticleSystem::new();
        let mut sb = ParticleSystem::new();
        run(&mut sa, &mut a, 20, 0.05);
        run(&mut sb, &mut b, 20, 0.05);
        assert_eq!(
            a.get::<ParticleState>(ia).unwrap().particles(),
            b.get::<ParticleState>(ib).unwrap().particles()
        );
    }

    #[test]
    fn states_follow_component_lifetime_and_errors_are_clear() {
        let (mut w, id) = world_with(ParticleEmitter::default());
        let mut sys = ParticleSystem::new();
        run(&mut sys, &mut w, 3, 0.1);
        assert!(w.has::<ParticleState>(id));
        w.remove::<ParticleEmitter>(id);
        sys.update(&mut w, 0.1, 0.1);
        assert!(!w.has::<ParticleState>(id));
        let err = play(&mut w, id).unwrap_err();
        assert!(err.contains("particle_emitter"), "{err}");
        assert_eq!(status(&w, id), (false, 0));
        // Scripts can drive an emitter before its first update.
        let (mut w, id) = world_with(ParticleEmitter {
            play_on_start: false,
            ..ParticleEmitter::default()
        });
        assert_eq!(burst(&mut w, id, 4).unwrap(), 4);
        assert_eq!(status(&w, id), (false, 4));
        stop(&mut w, id).unwrap();
    }

    #[test]
    fn prewarm_starts_fully_developed() {
        let make = |prewarm| {
            let (mut w, id) = world_with(ParticleEmitter {
                prewarm,
                rate: 20.0,
                lifetime: FloatRange::constant(2.0),
                ..ParticleEmitter::default()
            });
            let mut sys = ParticleSystem::new();
            sys.update(&mut w, 1.0 / 60.0, 1.0 / 60.0);
            count(&w, id)
        };
        assert!(make(false) <= 1);
        let warm = make(true);
        assert!((35..=41).contains(&warm), "{warm}");
    }

    #[test]
    fn hostile_settings_and_huge_steps_stay_cheap() {
        // Bursts born and dead within a step used to bypass the max_particles exit: 4 bursts
        // of 10 000 × 1000 repeats every 10 ms cost seconds per frame.
        let bursts = vec![
            ParticleBurst {
                time: 0.0,
                count: 10_000,
                cycles: 1000,
                interval: 0.0,
            };
            32
        ];
        let started = std::time::Instant::now();
        let (mut w, id) = world_with(ParticleEmitter {
            duration: 0.01,
            lifetime: FloatRange::constant(0.01),
            bursts,
            max_particles: u32::MAX,
            ..ParticleEmitter::default()
        });
        let mut sys = ParticleSystem::new();
        run(&mut sys, &mut w, 3, 1.0 / 60.0);
        assert!(count(&w, id) <= MAX_PARTICLES as usize);
        // A huge step at the highest rate only simulates the births still alive.
        let (mut w, id) = world_with(ParticleEmitter {
            rate: 100_000.0,
            lifetime: FloatRange::constant(0.01),
            max_particles: u32::MAX,
            ..ParticleEmitter::default()
        });
        sys.update(&mut w, 100.0, 100.0);
        assert!((900..=1000).contains(&count(&w, id)), "{}", count(&w, id));
        // Spaced repeats far in the past are not walked one by one.
        let (mut w, _) = world_with(ParticleEmitter {
            duration: MAX_LIFETIME,
            lifetime: FloatRange::constant(0.01),
            bursts: vec![
                ParticleBurst {
                    time: 0.0,
                    count: 10_000,
                    cycles: 1000,
                    interval: 0.001,
                };
                32
            ],
            max_particles: u32::MAX,
            ..ParticleEmitter::default()
        });
        run(&mut sys, &mut w, 3, 1.0 / 60.0);
        sys.update(&mut w, 100.0, 100.0);
        let elapsed = started.elapsed();
        // Generous for unoptimized builds on a loaded machine; the old code took minutes.
        assert!(elapsed.as_secs_f32() < 10.0, "{elapsed:?}");
    }

    #[test]
    fn spawns_per_step_are_bounded_by_max_particles() {
        // Every repetition fires at once 0.99 s before the end of the step, and lifetimes
        // between 0.01 and 1 s: nearly every particle is born and dead within the step, so
        // the emitter never fills and only the attempt budget stops the loop.
        let (mut w, id) = world_with(ParticleEmitter {
            rate: 0.0,
            duration: 2.0,
            lifetime: FloatRange::new(0.01, 1.0),
            bursts: vec![ParticleBurst {
                time: 0.01,
                count: 10_000,
                cycles: 1000,
                interval: 0.0,
            }],
            max_particles: 10,
            ..ParticleEmitter::default()
        });
        let mut sys = ParticleSystem::new();
        sys.update(&mut w, 0.0, 0.0);
        let rng = w.get::<ParticleState>(id).unwrap().rng;
        sys.update(&mut w, 1.0, 1.0);
        assert!(count(&w, id) < 10, "{}", count(&w, id));
        // Each attempt draws a fixed number of random values; count the draws.
        let after = w.get::<ParticleState>(id).unwrap().rng;
        let mut probe = rng;
        let mut draws = 0;
        while probe != after && draws < 10_000_000 {
            probe.next_u64();
            draws += 1;
        }
        assert!(draws > 0 && draws <= 10 * 16, "{draws} random draws");
    }

    #[test]
    fn long_running_loops_keep_their_rate() {
        // An f32 clock lost precision after hours and stopped emitting after a week.
        let (mut w, id) = world_with(ParticleEmitter {
            rate: 30.0,
            duration: 5.0,
            lifetime: FloatRange::constant(10.0),
            ..ParticleEmitter::default()
        });
        let mut sys = ParticleSystem::new();
        run(&mut sys, &mut w, 6000, 100.0);
        let time = w.get::<ParticleState>(id).unwrap().time();
        assert!(time < 5.0, "the cycle clock wraps: {time}");
        clear(&mut w, id).unwrap();
        run(&mut sys, &mut w, 60, 1.0 / 60.0);
        assert_eq!(count(&w, id), 30);
    }

    #[test]
    fn prewarm_covers_lifetimes_longer_than_a_cycle() {
        let (mut w, id) = world_with(ParticleEmitter {
            prewarm: true,
            rate: 20.0,
            duration: 1.0,
            lifetime: FloatRange::constant(5.0),
            ..ParticleEmitter::default()
        });
        let mut sys = ParticleSystem::new();
        sys.update(&mut w, 1.0 / 60.0, 1.0 / 60.0);
        let warm = count(&w, id);
        assert!(
            (98..=101).contains(&warm),
            "steady state is 100, got {warm}"
        );
        // Playing again while playing changes nothing (no fast-forward, no extra cost).
        let before = w.get::<ParticleState>(id).unwrap().particles.clone();
        play(&mut w, id).unwrap();
        assert_eq!(w.get::<ParticleState>(id).unwrap().particles, before);
        // Restarting a prewarmed emitter that still has particles does not fast-forward them.
        stop(&mut w, id).unwrap();
        play(&mut w, id).unwrap();
        assert_eq!(w.get::<ParticleState>(id).unwrap().particles, before);
        assert!(status(&w, id).0);
    }

    #[test]
    fn scaled_local_emitters_keep_world_units() {
        let emitter = ParticleEmitter {
            rate: 0.0,
            speed: FloatRange::constant(1.0),
            shape: EmitterShape::Box {
                half_extents: Vec3::ZERO,
            },
            gravity: Vec3::new(0.0, -9.0, 0.0),
            lifetime: FloatRange::constant(10.0),
            ..ParticleEmitter::default()
        };
        let drawn_after_one_second = |space| {
            let (mut w, id) = world_with(ParticleEmitter {
                space,
                ..emitter.clone()
            });
            w.insert(
                id,
                Transform {
                    scale: Vec3::new(3.0, 3.0, 2.0),
                    rotation: Quat::from_rotation_z(0.5),
                    ..Transform::default()
                },
            )
            .unwrap();
            w.update_global_transforms();
            let mut sys = ParticleSystem::new();
            sys.update(&mut w, 0.0, 0.0);
            burst(&mut w, id, 1).unwrap();
            run(&mut sys, &mut w, 100, 0.01);
            let mut out = ParticleExtraction::default();
            extract(
                &w,
                0.0,
                &mut out,
                &|e| w.global_transform(e).matrix(),
                &mut |_| None,
            );
            out.instances[0].position
        };
        let world = drawn_after_one_second(SimulationSpace::World);
        let local = drawn_after_one_second(SimulationSpace::Local);
        assert!(world.abs_diff_eq(local, 1e-3), "{world} vs {local}");
        // Speed 1 along the rotated +Y plus the fall under 9 m/s² (semi-implicit Euler).
        let up = Quat::from_rotation_z(0.5) * Vec3::Y;
        assert!((world - up).y < -4.0 && (world - up).y > -5.0, "{world}");
    }

    #[test]
    fn world_particles_spawn_at_the_interpolated_pose() {
        let (mut w, id) = world_with(ParticleEmitter {
            rate: 0.0,
            speed: FloatRange::constant(0.0),
            shape: EmitterShape::Point,
            lifetime: FloatRange::constant(10.0),
            ..ParticleEmitter::default()
        });
        let simulated = w.global_transform(id).0;
        w.insert(
            id,
            ember_core::InterpolatedPose {
                simulated,
                rendered: Affine3A::from_translation(Vec3::new(2.0, 0.0, 0.0)),
            },
        )
        .unwrap();
        burst(&mut w, id, 1).unwrap();
        let p = w.get::<ParticleState>(id).unwrap().particles[0];
        assert!((p.position.x - 2.0).abs() < 1e-5, "{:?}", p.position);
    }

    #[test]
    fn the_preview_restarts_when_space_seed_or_shape_change() {
        let (mut w, id) = world_with(ParticleEmitter {
            rate: 50.0,
            lifetime: FloatRange::constant(10.0),
            ..ParticleEmitter::default()
        });
        let mut preview = ParticleSystem::preview();
        run(&mut preview, &mut w, 60, 1.0 / 60.0);
        assert!(count(&w, id) >= 49);
        w.get_mut::<ParticleEmitter>(id).unwrap().space = SimulationSpace::Local;
        preview.update(&mut w, 1.0 / 60.0, 1.0 / 60.0);
        assert!(count(&w, id) <= 1, "started over: {}", count(&w, id));
        run(&mut preview, &mut w, 30, 1.0 / 60.0);
        w.get_mut::<ParticleEmitter>(id).unwrap().seed = 99;
        preview.update(&mut w, 1.0 / 60.0, 1.0 / 60.0);
        assert!(count(&w, id) <= 1);
        // A stopped effect stays stopped when restarted by an edit.
        stop(&mut w, id).unwrap();
        w.get_mut::<ParticleEmitter>(id).unwrap().shape = EmitterShape::Point;
        run(&mut preview, &mut w, 30, 1.0 / 60.0);
        assert_eq!(status(&w, id), (false, 0));
        // The game does not reset a running effect.
        let (mut w, id) = world_with(ParticleEmitter::default());
        let mut game = ParticleSystem::new();
        run(&mut game, &mut w, 30, 1.0 / 60.0);
        let n = count(&w, id);
        w.get_mut::<ParticleEmitter>(id).unwrap().seed = 5;
        game.update(&mut w, 1.0 / 60.0, 1.0 / 60.0);
        assert!(count(&w, id) >= n);
    }

    #[test]
    fn rng_is_uniform_enough() {
        let mut r = ParticleRng::new(0);
        let mut sum = 0.0;
        for _ in 0..10_000 {
            let v = r.next_f32();
            assert!((0.0..1.0).contains(&v));
            sum += v;
        }
        assert!((sum / 10_000.0 - 0.5).abs() < 0.02);
        assert_ne!(ParticleRng::new(1), ParticleRng::new(2));
    }
}

#[cfg(test)]
#[path = "particle_events_tests.rs"]
mod event_tests;

#[cfg(test)]
#[path = "particle_gpu_tests.rs"]
mod gpu_tests;
