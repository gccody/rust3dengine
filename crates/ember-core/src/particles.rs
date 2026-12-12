//! The [`ParticleEmitter`] component: everything an artist sets up for a particle effect
//! (fire, smoke, sparks, dust, magic), as plain data.
//!
//! Like every component it is plain data so scenes, prefabs, undo, JSON reflection and RPC
//! handle it generically. The runtime (`ember_runtime::particles`) simulates it on the CPU
//! and the renderer draws the result as camera-facing billboards; neither stores anything
//! here. Values arrive from scene files, the editor, RPC and scripts, so nothing in this
//! module trusts them: the evaluation helpers ([`FloatRange::sample`],
//! [`ParticleCurve::evaluate`], [`ParticleGradient::evaluate`]) and the `*_clamped`
//! accessors sanitize non-finite and out-of-range values instead of failing, and they never
//! allocate, because the simulation calls them for every particle every frame.

use glam::{Vec3, Vec4};
use serde::{Deserialize, Serialize};

use crate::components::MeshSource;
use crate::id::EntityId;

/// Hard cap of live particles per emitter, whatever `max_particles` says.
pub const MAX_PARTICLES: u32 = 100_000;
/// Most particles of one emitter drawn as meshes per frame (any beyond it are simulated
/// but not drawn). Mesh particles are GPU-instanced (one draw per emitter), but the CPU
/// still writes each one's draw data every frame: about 0.1 ms per thousand on a desktop
/// CPU (0.37 ms before instancing), against a fraction of that for billboards.
pub const MAX_MESH_PARTICLES: u32 = 50_000;
/// Mesh particles per emitter up to which the cost stays a small part of a 60 Hz frame
/// (about 1 ms); the inspector warns above it.
pub const RECOMMENDED_MESH_PARTICLES: u32 = 10_000;
/// Keys of a curve or gradient beyond this many are ignored.
pub const MAX_CURVE_KEYS: usize = 16;
/// Bursts beyond this many are ignored.
pub const MAX_BURSTS: usize = 32;
/// Largest particle count of one burst.
pub const MAX_BURST_COUNT: u32 = 10_000;
/// Most repetitions of one burst per cycle.
pub const MAX_BURST_CYCLES: u32 = 1000;
/// Longest particle lifetime and emitter duration (seconds).
pub const MAX_LIFETIME: f32 = 600.0;
/// Largest emission rate (particles per second).
pub const MAX_RATE: f32 = 100_000.0;
/// Largest flipbook grid edge (columns or rows).
pub const MAX_FLIPBOOK_EDGE: u32 = 64;
/// Most points a particle's trail keeps (its live head not counted).
pub const MAX_TRAIL_POINTS: u32 = 64;
/// Largest trail width, segment distance and texture tile length (m).
pub const MAX_TRAIL_LENGTH: f32 = 10_000.0;
/// Collision planes beyond this many are ignored.
pub const MAX_COLLISION_PLANES: usize = 8;
/// Most collider queries (ray casts against the physics world) one emitter makes per
/// simulation step. Past it, the remaining particles only test the planes that step; the
/// emitter starts the next step's queries where this one stopped, so every particle is
/// tested in turn.
pub const MAX_COLLISION_QUERIES: u32 = 4096;
/// Slowest speed into a surface (m/s) that counts as an impact: slower contacts (a particle
/// resting on the floor, pressed into it by gravity every step) neither fire
/// [`SubEmitterTrigger::Collision`] sub-emitters nor cost [`ParticleCollision::lifetime_loss`].
pub const MIN_IMPACT_SPEED: f32 = 0.5;
/// Sub-emitters beyond this many are ignored.
pub const MAX_SUB_EMITTERS: usize = 8;
/// Largest particle count one sub-emitter event spawns.
pub const MAX_SUB_EMITTER_COUNT: u32 = 100;
/// Most sub-emitter events (births, deaths, hits) one emitter records per frame; later
/// ones in the same frame are dropped.
pub const MAX_SUB_EMITTER_EVENTS: usize = 1024;

/// Replaces a non-finite value by `fallback`.
fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

/// A value picked uniformly between `min` and `max` for each particle.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FloatRange {
    /// Smallest value.
    pub min: f32,
    /// Largest value (may be below `min`; the range is then reversed).
    pub max: f32,
}

impl Default for FloatRange {
    fn default() -> Self {
        Self::constant(1.0)
    }
}

impl FloatRange {
    /// A range of one value.
    #[must_use]
    pub const fn constant(v: f32) -> Self {
        Self { min: v, max: v }
    }

    /// A range between two values.
    #[must_use]
    pub const fn new(min: f32, max: f32) -> Self {
        Self { min, max }
    }

    /// The value at `u` in `0..=1` between `min` and `max`; non-finite bounds count as 0.
    #[must_use]
    pub fn sample(&self, u: f32) -> f32 {
        let a = finite_or(self.min, 0.0);
        let b = finite_or(self.max, 0.0);
        a + (b - a) * u.clamp(0.0, 1.0)
    }
}

/// Where new particles appear and which way they start moving, in the emitter's local space
/// (the emission axis is local +Y).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum EmitterShape {
    /// From the emitter's origin, in every direction.
    Point,
    /// From inside the sphere (or on its surface), moving away from the centre.
    Sphere {
        /// Radius (m).
        radius: f32,
        /// Emit from the surface only.
        surface: bool,
    },
    /// From a disc of `radius` around the origin, moving within `angle` degrees of +Y
    /// (a fountain, a torch flame, a jet).
    Cone {
        /// Half angle of the cone in degrees (0 = straight up, 90 = a flat disc).
        angle: f32,
        /// Radius of the emitting disc (m).
        radius: f32,
    },
    /// From inside a box, moving along +Y (rain, snow, dust in a room).
    Box {
        /// Half size of the box along each local axis (m).
        half_extents: Vec3,
    },
}

impl Default for EmitterShape {
    fn default() -> Self {
        Self::Cone {
            angle: 25.0,
            radius: 0.1,
        }
    }
}

impl EmitterShape {
    /// Short lowercase name: `"point"`, `"sphere"`, `"cone"` or `"box"`.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Point => "point",
            Self::Sphere { .. } => "sphere",
            Self::Cone { .. } => "cone",
            Self::Box { .. } => "box",
        }
    }
}

/// How particles combine with what is behind them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ParticleBlend {
    /// Light is added (fire, sparks, magic, glows): order independent, never darkens.
    #[default]
    Additive,
    /// Alpha blending (smoke, dust, leaves): sorted back to front every frame.
    Alpha,
}

/// The space particles live in once emitted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SimulationSpace {
    /// Particles stay where they were emitted when the emitter moves (trails, smoke).
    #[default]
    World,
    /// Particles move with the emitter (a jet flame, an aura).
    Local,
}

/// A number of particles emitted at once, at `time` seconds into each emitter cycle, and
/// optionally repeated.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParticleBurst {
    /// Seconds into the cycle.
    pub time: f32,
    /// Particles emitted (at most [`MAX_BURST_COUNT`]).
    pub count: u32,
    /// How many times the burst fires per cycle, `1..=MAX_BURST_CYCLES` (0 counts as 1).
    pub cycles: u32,
    /// Seconds between repetitions.
    pub interval: f32,
}

impl Default for ParticleBurst {
    fn default() -> Self {
        Self {
            time: 0.0,
            count: 30,
            cycles: 1,
            interval: 0.5,
        }
    }
}

impl ParticleBurst {
    /// Repetitions per cycle, `cycles` clamped to `1..=MAX_BURST_CYCLES`.
    #[must_use]
    pub fn cycles_clamped(&self) -> u32 {
        self.cycles.clamp(1, MAX_BURST_CYCLES)
    }

    /// Time of the first repetition in the cycle (s, non-negative and finite).
    #[must_use]
    pub fn time_clamped(&self) -> f32 {
        finite_or(self.time, 0.0).max(0.0)
    }

    /// Seconds between repetitions (non-negative and finite; 0 fires them all at once).
    #[must_use]
    pub fn interval_clamped(&self) -> f32 {
        finite_or(self.interval, 0.0).max(0.0)
    }

    /// The time of repetition `i` (sanitized), or `None` past the last repetition.
    #[must_use]
    pub fn fire_time(&self, i: u32) -> Option<f32> {
        if i >= self.cycles_clamped() {
            return None;
        }
        Some(self.time_clamped() + self.interval_clamped() * i as f32)
    }

    /// Particle count, capped at [`MAX_BURST_COUNT`].
    #[must_use]
    pub fn count_clamped(&self) -> u32 {
        self.count.min(MAX_BURST_COUNT)
    }
}

/// One key of a [`ParticleCurve`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CurveKey {
    /// Normalized particle age (0 = born, 1 = dies).
    pub t: f32,
    /// Value at that age.
    pub value: f32,
}

/// How a [`ParticleCurve`] goes from one key to the next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CurveInterpolation {
    /// Straight lines between keys (sharp corners at the keys).
    #[default]
    Linear,
    /// A smooth monotone cubic through the keys: it never overshoots (a curve between 0
    /// and 1 stays between 0 and 1, a rising run of keys never dips) and is flat at the
    /// first and last key, so two keys ease in and out.
    Smooth,
}

impl CurveInterpolation {
    /// Every interpolation, in menu order.
    pub const ALL: [Self; 2] = [Self::Linear, Self::Smooth];

    /// Display name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Linear => "Linear",
            Self::Smooth => "Smooth",
        }
    }
}

/// A value over a particle's life through its keys (sorted by `t`), linear or smooth
/// ([`CurveInterpolation`]). Without keys the value is 1 everywhere, so the curve multiplies
/// nothing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParticleCurve {
    /// Keys in ascending `t` (keys out of order are evaluated in list order).
    pub keys: Vec<CurveKey>,
    /// Linear or smooth between keys.
    pub interpolation: CurveInterpolation,
}

impl ParticleCurve {
    /// A linear curve through the given `(t, value)` keys.
    #[must_use]
    pub fn from_keys(keys: &[(f32, f32)]) -> Self {
        Self {
            keys: keys
                .iter()
                .map(|&(t, value)| CurveKey { t, value })
                .collect(),
            interpolation: CurveInterpolation::Linear,
        }
    }

    /// The same keys with another interpolation.
    #[must_use]
    pub fn with_interpolation(mut self, interpolation: CurveInterpolation) -> Self {
        self.interpolation = interpolation;
        self
    }

    /// The value at normalized age `t` (clamped to `0..=1`). Only the first
    /// [`MAX_CURVE_KEYS`] keys count and keys with non-finite fields are skipped; past the
    /// first and last key the curve is constant. Never allocates (the simulation calls it
    /// for every particle every frame).
    #[must_use]
    pub fn evaluate(&self, t: f32) -> f32 {
        let t = finite_or(t, 0.0).clamp(0.0, 1.0);
        // The usable keys, on the stack.
        let mut keys = [CurveKey::default(); MAX_CURVE_KEYS];
        let mut n = 0;
        for k in self.keys.iter().take(MAX_CURVE_KEYS) {
            if k.t.is_finite() && k.value.is_finite() {
                keys[n] = *k;
                n += 1;
            }
        }
        let keys = &keys[..n];
        let Some(first) = keys.first() else {
            return 1.0;
        };
        // The first key at or after `t` (list order).
        let Some(i) = keys.iter().position(|k| t <= k.t) else {
            return keys[n - 1].value;
        };
        if i == 0 {
            return first.value;
        }
        let (p, k) = (keys[i - 1], keys[i]);
        if k.t <= p.t {
            return k.value;
        }
        let u = (t - p.t) / (k.t - p.t);
        match self.interpolation {
            CurveInterpolation::Linear => p.value + (k.value - p.value) * u,
            CurveInterpolation::Smooth => {
                let h = k.t - p.t;
                let m0 = monotone_tangent(keys, i - 1);
                let m1 = monotone_tangent(keys, i);
                let (u2, u3) = (u * u, u * u * u);
                let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
                let h10 = u3 - 2.0 * u2 + u;
                let h01 = -2.0 * u3 + 3.0 * u2;
                let h11 = u3 - u2;
                let v = h00 * p.value + h10 * h * m0 + h01 * k.value + h11 * h * m1;
                // Rounding must not step outside the segment's range (monotone).
                if v.is_finite() {
                    v.clamp(p.value.min(k.value), p.value.max(k.value))
                } else {
                    p.value + (k.value - p.value) * u
                }
            }
        }
    }
}

/// Slope of a monotone cubic at key `i` (Fritsch–Butland weighted harmonic mean of the
/// neighbouring secants): zero at the ends, at local extrema and next to flat or
/// zero-length segments, which keeps every segment monotone.
fn monotone_tangent(keys: &[CurveKey], i: usize) -> f32 {
    if i == 0 || i + 1 >= keys.len() {
        return 0.0;
    }
    let (a, b, c) = (keys[i - 1], keys[i], keys[i + 1]);
    let (h0, h1) = (b.t - a.t, c.t - b.t);
    if h0 <= 0.0 || h1 <= 0.0 {
        return 0.0;
    }
    let (d0, d1) = ((b.value - a.value) / h0, (c.value - b.value) / h1);
    if d0 * d1 <= 0.0 || !d0.is_finite() || !d1.is_finite() {
        return 0.0;
    }
    let (w0, w1) = (2.0 * h1 + h0, h1 + 2.0 * h0);
    let m = (w0 + w1) / (w0 / d0 + w1 / d1);
    if m.is_finite() { m } else { 0.0 }
}

/// One key of a [`ParticleGradient`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GradientKey {
    /// Normalized particle age (0 = born, 1 = dies).
    pub t: f32,
    /// Linear RGBA color at that age.
    pub color: Vec4,
}

impl Default for GradientKey {
    fn default() -> Self {
        Self {
            t: 0.0,
            color: Vec4::ONE,
        }
    }
}

/// A color over a particle's life, linear between keys (sorted by `t`). Without keys the
/// color is white, so the gradient multiplies nothing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParticleGradient {
    /// Keys in ascending `t` (keys out of order are evaluated in list order).
    pub keys: Vec<GradientKey>,
}

impl ParticleGradient {
    /// A gradient through the given `(t, color)` keys.
    #[must_use]
    pub fn from_keys(keys: &[(f32, Vec4)]) -> Self {
        Self {
            keys: keys
                .iter()
                .map(|&(t, color)| GradientKey { t, color })
                .collect(),
        }
    }

    /// The color at normalized age `t` (clamped to `0..=1`). Keys with non-finite fields
    /// are skipped; past the first and last key the gradient is constant.
    #[must_use]
    pub fn evaluate(&self, t: f32) -> Vec4 {
        let t = finite_or(t, 0.0).clamp(0.0, 1.0);
        let mut prev: Option<GradientKey> = None;
        for k in self.keys.iter().take(MAX_CURVE_KEYS) {
            if !k.t.is_finite() || !k.color.is_finite() {
                continue;
            }
            if t <= k.t {
                return match prev {
                    Some(p) if k.t > p.t => p.color.lerp(k.color, (t - p.t) / (k.t - p.t)),
                    _ => k.color,
                };
            }
            prev = Some(*k);
        }
        prev.map_or(Vec4::ONE, |p| p.color)
    }
}

/// What a trail follows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrailMode {
    /// Every particle draws the path it travelled (sparks, comets, magic missiles).
    #[default]
    PerParticle,
    /// One ribbon through all live particles from the oldest to the newest (a sword
    /// swipe, a smoke ribbon, a laser through a swarm).
    Ribbon,
}

impl TrailMode {
    /// Every mode, in menu order.
    pub const ALL: [Self; 2] = [Self::PerParticle, Self::Ribbon];

    /// Display name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::PerParticle => "Per particle",
            Self::Ribbon => "Ribbon",
        }
    }
}

/// How a trail's texture runs along it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrailTextureMode {
    /// Once over the whole trail (head to tail).
    #[default]
    Stretch,
    /// Repeated every `tile_length` metres.
    Tile,
}

/// Trails or ribbons behind an emitter's particles, drawn as camera-facing strips. Off by
/// default.
///
/// A per-particle trail records the particle's position whenever it moved `min_distance`
/// from the last recorded point (at most `max_points` kept); points older than `lifetime`
/// seconds fade away and the trail ends with its particle. Along the trail, `x` runs from 0
/// at the head (the particle) to 1 at the tail: per particle it is the age of the point
/// over `lifetime`, for a ribbon the position in the particle list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParticleTrails {
    /// Draw trails.
    pub enabled: bool,
    /// Per-particle trails or one ribbon through the particles.
    pub mode: TrailMode,
    /// Most recorded points per trail (`2..=MAX_TRAIL_POINTS`).
    pub max_points: u32,
    /// Distance the particle moves before a new point is recorded (m).
    pub min_distance: f32,
    /// Seconds a recorded point lasts.
    pub lifetime: f32,
    /// Width of the strip (m).
    pub width: f32,
    /// Multiply the width by the particle's current size.
    pub inherit_size: bool,
    /// Width multiplier along the trail (0 = head, 1 = tail; no keys = 1).
    pub width_over_trail: ParticleCurve,
    /// Multiply the colour by the particle's current colour (start colour, colour over
    /// lifetime and intensity).
    pub inherit_color: bool,
    /// Colour along the trail (0 = head, 1 = tail; alpha is coverage).
    pub color_over_trail: ParticleGradient,
    /// Project path of the strip texture (PNG/JPEG; U along the trail, V across). None
    /// draws a soft-edged strip.
    pub texture: Option<String>,
    /// Stretch the texture over the trail or tile it.
    pub texture_mode: TrailTextureMode,
    /// Length of one texture repetition in [`TrailTextureMode::Tile`] (m).
    pub tile_length: f32,
    /// Keep drawing the particles themselves (off: only the trails show).
    pub show_particles: bool,
}

impl Default for ParticleTrails {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: TrailMode::PerParticle,
            max_points: 16,
            min_distance: 0.1,
            lifetime: 0.5,
            width: 0.1,
            inherit_size: false,
            width_over_trail: ParticleCurve::default(),
            inherit_color: true,
            color_over_trail: ParticleGradient::from_keys(&[
                (0.0, Vec4::ONE),
                (1.0, Vec4::new(1.0, 1.0, 1.0, 0.0)),
            ]),
            texture: None,
            texture_mode: TrailTextureMode::Stretch,
            tile_length: 1.0,
            show_particles: true,
        }
    }
}

impl ParticleTrails {
    /// `max_points` clamped to `2..=MAX_TRAIL_POINTS`.
    #[must_use]
    pub fn max_points_clamped(&self) -> u32 {
        self.max_points.clamp(2, MAX_TRAIL_POINTS)
    }

    /// `min_distance` finite and in `0..=MAX_TRAIL_LENGTH`.
    #[must_use]
    pub fn min_distance_clamped(&self) -> f32 {
        finite_or(self.min_distance, 0.1).clamp(0.0, MAX_TRAIL_LENGTH)
    }

    /// `lifetime` finite and in `0.01..=MAX_LIFETIME`.
    #[must_use]
    pub fn lifetime_clamped(&self) -> f32 {
        finite_or(self.lifetime, 0.5).clamp(0.01, MAX_LIFETIME)
    }

    /// `width` finite and in `0..=MAX_TRAIL_LENGTH`.
    #[must_use]
    pub fn width_clamped(&self) -> f32 {
        finite_or(self.width, 0.1).clamp(0.0, MAX_TRAIL_LENGTH)
    }

    /// `tile_length` finite and in `0.01..=MAX_TRAIL_LENGTH`.
    #[must_use]
    pub fn tile_length_clamped(&self) -> f32 {
        finite_or(self.tile_length, 1.0).clamp(0.01, MAX_TRAIL_LENGTH)
    }

    /// Whether the emitter's particles themselves are drawn (always without trails).
    #[must_use]
    pub fn draws_particles(&self) -> bool {
        !self.enabled || self.show_particles
    }
}

/// Which way a mesh particle faces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MeshParticleAlign {
    /// A random axis per particle; the particle's rotation and spin turn the mesh about it
    /// (tumbling debris, leaves, rocks).
    #[default]
    Random,
    /// The mesh's forward (-Z) points along the velocity; rotation and spin roll it about
    /// that axis (arrows, shards, sparks with a direction).
    Velocity,
}

impl MeshParticleAlign {
    /// Every alignment, in menu order.
    pub const ALL: [Self; 2] = [Self::Random, Self::Velocity];

    /// Display name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Random => "Random tumble",
            Self::Velocity => "Along velocity",
        }
    }
}

/// Draws each particle as a mesh instead of a billboard: lit and shadowed like any mesh
/// renderer, scaled by the particle's size (a size of 1 draws the mesh at its own size),
/// with the particle's colour tinting the material's base colour.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParticleMesh {
    /// The mesh (a primitive or one node of a glTF model).
    pub mesh: MeshSource,
    /// Optional `.material.ron` asset (the model's own materials, or a white material for
    /// primitives, without one).
    pub material: Option<String>,
    /// How the mesh is oriented.
    pub align: MeshParticleAlign,
    /// Whether the particles cast shadows.
    pub cast_shadows: bool,
}

impl Default for ParticleMesh {
    fn default() -> Self {
        Self {
            mesh: MeshSource::default(),
            material: None,
            align: MeshParticleAlign::Random,
            cast_shadows: true,
        }
    }
}

/// An infinite plane particles bounce off (world space): particles on the side the normal
/// points to stay there.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CollisionPlane {
    /// A point on the plane.
    pub point: Vec3,
    /// The side particles stay on (normalized when used; a zero or non-finite normal turns
    /// the plane off).
    pub normal: Vec3,
}

impl Default for CollisionPlane {
    fn default() -> Self {
        Self {
            point: Vec3::ZERO,
            normal: Vec3::Y,
        }
    }
}

impl CollisionPlane {
    /// `(unit normal, offset)` with `normal · p = offset` on the plane, or `None` for a
    /// degenerate plane.
    #[must_use]
    pub fn equation(&self) -> Option<(Vec3, f32)> {
        let n = self.normal.try_normalize()?;
        let offset = n.dot(self.point);
        offset.is_finite().then_some((n, offset))
    }
}

/// How particles collide with the world: infinite [`CollisionPlane`]s and, with
/// `colliders`, the physics colliders (one ray cast per particle and step along its motion,
/// at most [`MAX_COLLISION_QUERIES`] per emitter and step). A hit pushes the particle out of
/// the surface, reflects its velocity (`bounce`), slows it along the surface (`friction`)
/// and can shorten its life or kill it. Off by default.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParticleCollision {
    /// Particles collide.
    pub enabled: bool,
    /// World-space planes (a floor, walls); the first [`MAX_COLLISION_PLANES`] are used.
    pub planes: Vec<CollisionPlane>,
    /// Also collide with the physics colliders (static level geometry, bodies) on `layers`.
    pub colliders: bool,
    /// Physics layer mask of the colliders particles hit (bit `i` = layer `i + 1`).
    pub layers: u32,
    /// Radius of a particle for collisions (m): how far from a surface it rests.
    pub radius: f32,
    /// Share of the speed into the surface kept after a hit, `0..=1` (0 = no bounce).
    pub bounce: f32,
    /// Share of the speed along the surface lost per hit, `0..=1`.
    pub friction: f32,
    /// Share of a particle's lifetime lost per impact (at least [`MIN_IMPACT_SPEED`] into
    /// the surface), `0..=1` (sparks fading as they bounce).
    pub lifetime_loss: f32,
    /// Any contact kills the particle (rain drops, bullets).
    pub kill_on_hit: bool,
}

impl Default for ParticleCollision {
    fn default() -> Self {
        Self {
            enabled: false,
            planes: Vec::new(),
            colliders: true,
            layers: crate::physics::ALL_LAYERS,
            radius: 0.05,
            bounce: 0.3,
            friction: 0.2,
            lifetime_loss: 0.0,
            kill_on_hit: false,
        }
    }
}

impl ParticleCollision {
    /// Whether particles test anything (enabled, with planes or colliders).
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.enabled
            && (self.colliders || self.active_planes().iter().any(|p| p.equation().is_some()))
    }

    /// The planes that are used (the first [`MAX_COLLISION_PLANES`]).
    #[must_use]
    pub fn active_planes(&self) -> &[CollisionPlane] {
        &self.planes[..self.planes.len().min(MAX_COLLISION_PLANES)]
    }

    /// Particle radius in `0..=100` m.
    #[must_use]
    pub fn radius_clamped(&self) -> f32 {
        finite_or(self.radius, 0.0).clamp(0.0, 100.0)
    }

    /// Bounce in `0..=1`.
    #[must_use]
    pub fn bounce_clamped(&self) -> f32 {
        finite_or(self.bounce, 0.0).clamp(0.0, 1.0)
    }

    /// Friction in `0..=1`.
    #[must_use]
    pub fn friction_clamped(&self) -> f32 {
        finite_or(self.friction, 0.0).clamp(0.0, 1.0)
    }

    /// Lifetime loss per hit in `0..=1`.
    #[must_use]
    pub fn lifetime_loss_clamped(&self) -> f32 {
        finite_or(self.lifetime_loss, 0.0).clamp(0.0, 1.0)
    }
}

/// When a [`SubEmitter`] fires.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SubEmitterTrigger {
    /// When a particle is born (a trail of puffs behind each firework rocket).
    Birth,
    /// When a particle dies, of age or by a hit (the firework's explosion).
    #[default]
    Death,
    /// When a particle hits a collision plane or collider at [`MIN_IMPACT_SPEED`] or faster
    /// (splashes, sparks; resting contact does not fire).
    Collision,
}

impl SubEmitterTrigger {
    /// Every trigger, in menu order.
    pub const ALL: [Self; 3] = [Self::Birth, Self::Death, Self::Collision];

    /// Display name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Birth => "Birth",
            Self::Death => "Death",
            Self::Collision => "Collision",
        }
    }

    /// Bit of the trigger in a mask of triggers.
    #[must_use]
    pub fn bit(self) -> u8 {
        match self {
            Self::Birth => 1,
            Self::Death => 2,
            Self::Collision => 4,
        }
    }
}

/// Spawns particles of another emitter where this emitter's particles are born, die or hit
/// something. The other emitter (usually a child that does not play on its own) emits from
/// its own shape, rotated like that entity, centred on the event. Events are bounded
/// ([`MAX_SUB_EMITTER_EVENTS`] per emitter and frame, [`MAX_SUB_EMITTER_COUNT`] particles
/// each, the target's `max_particles`) and applied at the end of the frame's particle
/// update, in emitter order; particles a sub-emitter spawns fire their own sub-emitters in
/// the next frame, so chains cannot loop within one frame.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubEmitter {
    /// What fires it.
    pub trigger: SubEmitterTrigger,
    /// The entity whose particle emitter spawns the particles.
    pub emitter: EntityId,
    /// Particles spawned per event.
    pub count: u32,
    /// Share of the triggering particle's velocity added to the new particles, `0..=1`.
    pub inherit_velocity: f32,
    /// Multiply the new particles' start colour by the triggering particle's.
    pub inherit_color: bool,
}

impl Default for SubEmitter {
    fn default() -> Self {
        Self {
            trigger: SubEmitterTrigger::Death,
            emitter: EntityId::INVALID,
            count: 10,
            inherit_velocity: 0.0,
            inherit_color: false,
        }
    }
}

impl SubEmitter {
    /// Particles per event in `0..=MAX_SUB_EMITTER_COUNT`.
    #[must_use]
    pub fn count_clamped(&self) -> u32 {
        self.count.min(MAX_SUB_EMITTER_COUNT)
    }

    /// Inherited velocity share in `0..=1`.
    #[must_use]
    pub fn inherit_velocity_clamped(&self) -> f32 {
        finite_or(self.inherit_velocity, 0.0).clamp(0.0, 1.0)
    }
}

/// A texture sheet of `columns × rows` animation frames, read left to right, top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Flipbook {
    /// Frames per row (1 = no flipbook).
    pub columns: u32,
    /// Rows of frames.
    pub rows: u32,
    /// Frames per second; 0 plays the whole sheet once over each particle's life.
    pub fps: f32,
    /// Start every particle on a random frame (varied smoke puffs).
    pub random_start: bool,
}

impl Default for Flipbook {
    fn default() -> Self {
        Self {
            columns: 1,
            rows: 1,
            fps: 0.0,
            random_start: false,
        }
    }
}

impl Flipbook {
    /// `(columns, rows)` clamped to `1..=MAX_FLIPBOOK_EDGE`.
    #[must_use]
    pub fn grid(&self) -> (u32, u32) {
        (
            self.columns.clamp(1, MAX_FLIPBOOK_EDGE),
            self.rows.clamp(1, MAX_FLIPBOOK_EDGE),
        )
    }

    /// Number of frames in the sheet.
    #[must_use]
    pub fn frame_count(&self) -> u32 {
        let (c, r) = self.grid();
        c * r
    }

    /// The frame shown by a particle of normalized age `t` that has lived `age` seconds and
    /// started on frame `start`.
    #[must_use]
    pub fn frame(&self, t: f32, age: f32, start: u32) -> u32 {
        let frames = self.frame_count();
        if frames <= 1 {
            return 0;
        }
        let fps = finite_or(self.fps, 0.0).max(0.0);
        let advanced = if fps > 0.0 {
            (finite_or(age, 0.0).max(0.0) * fps) as u64
        } else {
            ((finite_or(t, 0.0).clamp(0.0, 1.0) * frames as f32) as u64).min(u64::from(frames) - 1)
        };
        ((u64::from(start) + advanced) % u64::from(frames)) as u32
    }
}

/// Emits, simulates and draws particles at the entity's position.
///
/// The emitter runs in cycles of `duration` seconds: `rate` particles per second plus the
/// `bursts` of each cycle. A looping emitter repeats cycles forever, otherwise it stops
/// emitting after one cycle (live particles finish their life). Each particle gets a
/// lifetime, speed, size, rotation and color picked from the ranges by a random generator
/// seeded from `seed` (or the entity id when it is 0), so a run is reproducible for the same
/// sequence of frame times. Size and color then follow the curves over the particle's life.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParticleEmitter {
    /// Start emitting when the game starts (or the entity is spawned); otherwise wait for a
    /// script's `play_particles()`.
    pub play_on_start: bool,
    /// Repeat the cycle forever.
    pub looping: bool,
    /// Length of one cycle (s).
    pub duration: f32,
    /// A looping emitter starts as if it had already run for the longest particle lifetime
    /// (fully developed, no build-up).
    pub prewarm: bool,
    /// Seconds before the first particle after the emitter starts playing.
    pub start_delay: f32,
    /// Particles emitted per second while playing.
    pub rate: f32,
    /// Extra particles emitted at once at fixed times of each cycle.
    pub bursts: Vec<ParticleBurst>,
    /// Most particles alive at once (older ones keep living; new ones are not emitted).
    pub max_particles: u32,
    /// Seconds each particle lives.
    pub lifetime: FloatRange,
    /// Initial speed along the shape's direction (m/s).
    pub speed: FloatRange,
    /// Where particles appear and which way they move.
    pub shape: EmitterShape,
    /// 0 = directions follow the shape, 1 = completely random directions.
    pub direction_randomness: f32,
    /// Initial width and height of each billboard (m; the entity's scale does not change
    /// it).
    pub size: FloatRange,
    /// Initial rotation of each billboard (degrees).
    pub rotation: FloatRange,
    /// Spin of each billboard (degrees per second).
    pub angular_velocity: FloatRange,
    /// Linear RGBA start color.
    pub color: Vec4,
    /// When set, each particle's start color is picked between `color` and this one.
    pub color_alt: Option<Vec4>,
    /// Brightness multiplier (above 1 glows through bloom).
    pub intensity: f32,
    /// How much the scene's exposure brightens or darkens the particles, like the
    /// exposure weight of Unity's emissive materials: 1 (the default) is physical, the
    /// same light as a lamp of this brightness, so a night exposure several stops up
    /// blows a fire out to white; 0 looks the same on screen at any exposure (as authored
    /// at 0 EV); in between follows the exposure that fraction of its stops. Self-lit
    /// effects meant to read in day and night scenes alike (fire, magic) use a low weight.
    pub exposure_weight: f32,
    /// World-space acceleration (m/s²), e.g. `(0, -9.81, 0)` for falling sparks.
    pub gravity: Vec3,
    /// Air resistance: the velocity decays by `exp(-drag · dt)` (1/s).
    pub drag: f32,
    /// Size multiplier over each particle's life.
    pub size_over_lifetime: ParticleCurve,
    /// Color multiplier over each particle's life (fade in/out with alpha keys).
    pub color_over_lifetime: ParticleGradient,
    /// Project path of the particle texture (PNG/JPEG, alpha used); none draws a soft dot.
    pub texture: Option<String>,
    /// Animation frames in the texture.
    pub flipbook: Flipbook,
    /// Additive (glows) or alpha blending (smoke).
    pub blend: ParticleBlend,
    /// Whether particles stay in the world or move with the emitter. The entity's scale
    /// stretches the emission shape in both spaces; speeds and gravity stay in world units
    /// (a scaled local-space emitter does not make particles fly or fall faster).
    pub space: SimulationSpace,
    /// Random seed; 0 derives one from the entity id.
    pub seed: u64,
    /// Advance with real time, so the effect keeps playing while the game is paused with
    /// `time.set_scale(0)` (menu effects).
    pub unscaled_time: bool,
    /// Soft particles: distance (world units) over which particles fade out in front of
    /// the surface behind them, hiding hard intersection lines (0 = off).
    pub soft_distance: f32,
    /// How much scene lighting (sky, sun with shadows, other lights) shades the particles:
    /// 0 unlit (emissive), 1 fully lit (smoke, dust).
    pub lit: f32,
    /// Draw each particle as a mesh instead of a billboard (`None`: billboards).
    pub mesh: Option<ParticleMesh>,
    /// Trails or a ribbon behind the particles (off by default).
    pub trails: ParticleTrails,
    /// Collisions with planes and physics colliders (off by default).
    pub collision: ParticleCollision,
    /// Other emitters fired by this one's particles (births, deaths, hits).
    pub sub_emitters: Vec<SubEmitter>,
    /// Emission rate multiplier over each cycle (`t` = time in the cycle / duration):
    /// a fire that flares up, a fountain that sputters out. No keys: 1.
    pub rate_over_time: ParticleCurve,
    /// Speed multiplier over each particle's life (sparks that shoot out and stall). No
    /// keys: 1.
    pub speed_over_lifetime: ParticleCurve,
    /// Spin multiplier over each particle's life (smoke that turns slower as it spreads).
    /// No keys: 1.
    pub spin_over_lifetime: ParticleCurve,
    /// Opacity multiplier over each particle's life, on top of the colour gradient's alpha.
    /// No keys: 1.
    pub alpha_over_lifetime: ParticleCurve,
    /// Turbulence: a smooth random force field that makes smoke curl and dust swirl (off
    /// by default).
    pub noise: ParticleNoise,
    /// Point lights carried by some particles (off by default).
    pub lights: ParticleLights,
    /// Simulate the particles on the GPU (a compute shader) instead of the CPU, for effects
    /// with tens or hundreds of thousands of particles. Only when a renderer draws the
    /// world and the emitter uses no CPU-only module (see
    /// [`Self::gpu_unsupported_reason`]); otherwise the CPU simulates it as usual. Spawning
    /// (rate, bursts, shapes, random ranges) stays on the CPU, so the same seed emits the
    /// same particles either way and live counts stay exact; the GPU moves, ages and draws
    /// them. Up to [`MAX_GPU_PARTICLES`] particles.
    pub gpu: bool,
    /// The module stack: the order modules run in, which are on, and the stackable
    /// modules with their settings (see [`crate::particle_modules`]). Empty: the canonical
    /// stack of the settings above (every file saved before stacks existed).
    pub modules: Vec<crate::particle_modules::ModuleSlot>,
    /// The shared effect asset (`*.vfx.ron`, see [`crate::effect_asset`]) this emitter
    /// follows; `None`: an emitter of its own (every file saved before effect assets).
    /// The emitter still carries every setting, so a game never needs the asset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effect: Option<String>,
    /// The settings (field names) this emitter keeps its own values for instead of the
    /// shared effect's; ignored without [`ParticleEmitter::effect`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub overrides: Vec<String>,
}

/// Hard cap of live particles of an emitter simulated on the GPU
/// ([`ParticleEmitter::gpu`]).
pub const MAX_GPU_PARTICLES: u32 = 1 << 20;

/// Turbulence of a [`ParticleEmitter`]: a smooth, deterministic random acceleration field
/// (value noise, a few octaves) the particles move through, scrolling over time.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParticleNoise {
    /// Strongest acceleration (m/s²); 0 = off.
    pub strength: f32,
    /// Spatial frequency (features per metre): low = broad swirls, high = jitter.
    pub frequency: f32,
    /// How fast the field changes (per second).
    pub scroll: f32,
    /// Detail layers (1 to [`MAX_NOISE_OCTAVES`]), each twice as fine and half as strong.
    pub octaves: u32,
}

/// Most octaves of [`ParticleNoise`].
pub const MAX_NOISE_OCTAVES: u32 = 4;

/// Most lights one emitter's [`ParticleLights`] may carry at once.
pub const MAX_PARTICLE_LIGHTS_PER_EMITTER: u32 = 64;

/// Most particle lights drawn in one frame, across every emitter (the nearest to the
/// camera win, and scene lights keep priority over them).
pub const MAX_PARTICLE_LIGHTS: u32 = 32;

/// Point lights carried by some of a [`ParticleEmitter`]'s particles: sparks that light
/// the floor they bounce on, embers that glow on a wall. Each light follows its particle,
/// takes its colour and fades with its alpha.
///
/// Lights cost far more than particles, so they are budgeted twice: `max_lights` per
/// emitter (the oldest selected particles keep theirs, so lights do not jump between
/// particles) and [`MAX_PARTICLE_LIGHTS`] per frame (the nearest to the camera). Which
/// particles carry one is decided from their birth order, not the random stream, so turning
/// lights on does not change the effect itself.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParticleLights {
    /// Give particles lights.
    pub enabled: bool,
    /// Fraction of the particles that carry a light (0..=1).
    pub ratio: f32,
    /// Most lights of this emitter at once (`1..=MAX_PARTICLE_LIGHTS_PER_EMITTER`).
    pub max_lights: u32,
    /// Distance at which a light fades to zero (m).
    pub range: f32,
    /// Multiply the range by the particle's current size.
    pub size_affects_range: bool,
    /// Luminous intensity of each light (the illuminance at 1 m, like a point light's).
    pub intensity: f32,
    /// Tint each light with its particle's colour (start colour times colour over
    /// lifetime); off uses `color`.
    pub use_particle_color: bool,
    /// Linear RGB colour when `use_particle_color` is off.
    pub color: Vec3,
    /// Multiply the intensity by the particle's alpha, so lights fade with their particles.
    pub alpha_affects_intensity: bool,
}

impl Default for ParticleLights {
    fn default() -> Self {
        Self {
            enabled: false,
            ratio: 1.0,
            max_lights: 4,
            range: 2.0,
            size_affects_range: false,
            intensity: 2.0,
            use_particle_color: true,
            color: Vec3::ONE,
            alpha_affects_intensity: true,
        }
    }
}

impl ParticleLights {
    /// Whether any particle gets a light (enabled, a positive ratio, budget and intensity).
    #[must_use]
    pub fn active(&self) -> bool {
        self.enabled
            && self.ratio_clamped() > 0.0
            && self.max_lights > 0
            && self.intensity_clamped() > 0.0
    }

    /// `ratio` in `0..=1`.
    #[must_use]
    pub fn ratio_clamped(&self) -> f32 {
        finite_or(self.ratio, 0.0).clamp(0.0, 1.0)
    }

    /// `max_lights` capped at [`MAX_PARTICLE_LIGHTS_PER_EMITTER`].
    #[must_use]
    pub fn max_lights_clamped(&self) -> u32 {
        self.max_lights.min(MAX_PARTICLE_LIGHTS_PER_EMITTER)
    }

    /// Range in `0.01..=1000` metres.
    #[must_use]
    pub fn range_clamped(&self) -> f32 {
        finite_or(self.range, 2.0).clamp(0.01, 1000.0)
    }

    /// Intensity in `0..=100000`.
    #[must_use]
    pub fn intensity_clamped(&self) -> f32 {
        finite_or(self.intensity, 0.0).clamp(0.0, 100_000.0)
    }

    /// Whether the particle born `serial`-th carries a light: a fixed hash of the birth
    /// number against `ratio`, so the same particles light up on every run and ratio 1
    /// selects all of them.
    #[must_use]
    pub fn carries(&self, serial: u32) -> bool {
        let ratio = self.ratio_clamped();
        if ratio >= 1.0 {
            return true;
        }
        // splitmix32-style finalizer: neighbouring serials land far apart.
        let mut h = serial.wrapping_mul(0x9E37_79B9) ^ 0x85EB_CA6B;
        h ^= h >> 16;
        h = h.wrapping_mul(0x7FEB_352D);
        h ^= h >> 15;
        h = h.wrapping_mul(0x846C_A68B);
        h ^= h >> 16;
        ((h >> 8) as f32 / (1u32 << 24) as f32) < ratio
    }
}

impl Default for ParticleNoise {
    fn default() -> Self {
        Self {
            strength: 0.0,
            frequency: 0.8,
            scroll: 0.4,
            octaves: 2,
        }
    }
}

impl ParticleNoise {
    /// Whether the noise moves particles (a finite, non-zero strength).
    #[must_use]
    pub fn active(&self) -> bool {
        self.strength.is_finite() && self.strength != 0.0
    }

    /// The acceleration (m/s²) at `position` and field time `time` (seconds). Smooth in both,
    /// each component in `-strength..=strength`; non-finite settings or inputs count as 0.
    /// Never allocates (the simulation calls it for every particle every step).
    #[must_use]
    pub fn acceleration(&self, position: Vec3, time: f32) -> Vec3 {
        if !self.active() {
            return Vec3::ZERO;
        }
        let strength = self.strength.clamp(-1000.0, 1000.0);
        let freq = finite_or(self.frequency, 0.0).clamp(0.0, 100.0);
        let scroll = finite_or(self.scroll, 0.0).clamp(-100.0, 100.0);
        let p = if position.is_finite() {
            position
        } else {
            Vec3::ZERO
        };
        let w = finite_or(time, 0.0) * scroll;
        let mut sum = Vec3::ZERO;
        let mut amp = 1.0;
        let mut norm = 0.0;
        let mut f = freq;
        for octave in 0..self.octaves.clamp(1, MAX_NOISE_OCTAVES) {
            let q = p * f;
            // One field per axis, decorrelated by large offsets; the time moves each
            // field along a different diagonal so the motion does not look like a slide.
            let o = octave as f32 * 17.31;
            sum += amp
                * Vec3::new(
                    value_noise(q + Vec3::new(w + o, 0.0, 0.0)),
                    value_noise(q + Vec3::new(31.7, w + 47.2 + o, 0.0)),
                    value_noise(q + Vec3::new(0.0, 59.3, w + 13.9 + o)),
                );
            norm += amp;
            amp *= 0.5;
            f *= 2.0;
        }
        sum / norm * strength
    }
}

/// Smooth value noise in `-1..=1` (trilinear between hashed lattice values, smoothstep
/// weights): deterministic on every platform, no allocation. Drives [`ParticleNoise`] and
/// the built-in particle textures. Non-finite points give 0.
#[must_use]
pub fn value_noise(p: Vec3) -> f32 {
    if !p.is_finite() {
        return 0.0;
    }
    // Far coordinates lose precision; wrap them (the field repeats every 4096 units).
    let p = Vec3::new(p.x % 4096.0, p.y % 4096.0, p.z % 4096.0);
    let i = p.floor();
    let f = p - i;
    let u = f * f * (Vec3::splat(3.0) - 2.0 * f);
    let (x, y, z) = (i.x as i32, i.y as i32, i.z as i32);
    let h = |dx: i32, dy: i32, dz: i32| lattice(x + dx, y + dy, z + dz);
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let x00 = lerp(h(0, 0, 0), h(1, 0, 0), u.x);
    let x10 = lerp(h(0, 1, 0), h(1, 1, 0), u.x);
    let x01 = lerp(h(0, 0, 1), h(1, 0, 1), u.x);
    let x11 = lerp(h(0, 1, 1), h(1, 1, 1), u.x);
    lerp(lerp(x00, x10, u.y), lerp(x01, x11, u.y), u.z)
}

/// A random value in `-1..=1` for a lattice point.
fn lattice(x: i32, y: i32, z: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343)
        ^ (y as u32).wrapping_mul(0xd816_3841)
        ^ (z as u32).wrapping_mul(0xcb1a_b31f);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297a_2d39);
    h ^= h >> 15;
    (h >> 8) as f32 / ((1u32 << 24) - 1) as f32 * 2.0 - 1.0
}

/// Prefix of the engine's built-in particle textures (`builtin:smoke`); see
/// [`BuiltinParticleTexture`].
pub const BUILTIN_TEXTURE_PREFIX: &str = "builtin:";

/// A particle texture the engine generates itself, so the effect presets look like fire
/// and smoke without any image in the project. Referenced as `builtin:<id>` in
/// [`ParticleEmitter::texture`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BuiltinParticleTexture {
    /// A soft round glow (like no texture, with a softer edge).
    Soft,
    /// A wispy, uneven smoke puff.
    Smoke,
    /// Flame tongues: a 4×4 flipbook of flickering frames.
    Flame,
    /// A four-pointed glint with a hot centre (sparkles, magic).
    Spark,
    /// A small irregular speck (dust, debris, snow).
    Dust,
}

impl BuiltinParticleTexture {
    /// Every built-in texture, in menu order.
    pub const ALL: [Self; 5] = [
        Self::Soft,
        Self::Smoke,
        Self::Flame,
        Self::Spark,
        Self::Dust,
    ];

    /// The id after `builtin:`.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Soft => "soft",
            Self::Smoke => "smoke",
            Self::Flame => "flame",
            Self::Spark => "spark",
            Self::Dust => "dust",
        }
    }

    /// Name shown in menus.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Soft => "Soft glow",
            Self::Smoke => "Smoke puff",
            Self::Flame => "Flame (flipbook)",
            Self::Spark => "Spark",
            Self::Dust => "Dust speck",
        }
    }

    /// The reference stored in [`ParticleEmitter::texture`] (`builtin:smoke`).
    #[must_use]
    pub fn path(self) -> String {
        format!("{BUILTIN_TEXTURE_PREFIX}{}", self.id())
    }

    /// The flipbook grid the texture is laid out in (`(1, 1)`: a single image).
    #[must_use]
    pub fn grid(self) -> (u32, u32) {
        match self {
            Self::Flame => (4, 4),
            _ => (1, 1),
        }
    }

    /// The built-in texture `path` names, if it names one.
    #[must_use]
    pub fn from_path(path: &str) -> Option<Self> {
        let id = path.strip_prefix(BUILTIN_TEXTURE_PREFIX)?;
        Self::ALL.into_iter().find(|t| t.id() == id)
    }
}

impl Default for ParticleEmitter {
    fn default() -> Self {
        Self {
            play_on_start: true,
            looping: true,
            duration: 5.0,
            prewarm: false,
            start_delay: 0.0,
            rate: 20.0,
            bursts: Vec::new(),
            max_particles: 1000,
            lifetime: FloatRange::new(1.0, 2.0),
            speed: FloatRange::new(1.0, 2.0),
            shape: EmitterShape::default(),
            direction_randomness: 0.0,
            size: FloatRange::new(0.15, 0.3),
            rotation: FloatRange::new(0.0, 360.0),
            angular_velocity: FloatRange::constant(0.0),
            color: Vec4::new(1.0, 0.7, 0.35, 1.0),
            color_alt: None,
            intensity: 1.0,
            exposure_weight: 1.0,
            gravity: Vec3::ZERO,
            drag: 0.0,
            size_over_lifetime: ParticleCurve::default(),
            color_over_lifetime: ParticleGradient::from_keys(&[
                (0.0, Vec4::new(1.0, 1.0, 1.0, 0.0)),
                (0.15, Vec4::ONE),
                (1.0, Vec4::new(1.0, 1.0, 1.0, 0.0)),
            ]),
            texture: None,
            flipbook: Flipbook::default(),
            blend: ParticleBlend::default(),
            space: SimulationSpace::default(),
            seed: 0,
            unscaled_time: false,
            soft_distance: 0.0,
            lit: 0.0,
            mesh: None,
            trails: ParticleTrails::default(),
            collision: ParticleCollision::default(),
            sub_emitters: Vec::new(),
            rate_over_time: ParticleCurve::default(),
            speed_over_lifetime: ParticleCurve::default(),
            spin_over_lifetime: ParticleCurve::default(),
            alpha_over_lifetime: ParticleCurve::default(),
            noise: ParticleNoise::default(),
            lights: ParticleLights::default(),
            gpu: false,
            modules: Vec::new(),
            effect: None,
            overrides: Vec::new(),
        }
    }
}

impl ParticleEmitter {
    /// Why the GPU cannot simulate this emitter (a module only the CPU runs), or `None`
    /// when it can. Mesh particles, trails, collisions, sub-emitters and particle lights
    /// read every particle on the CPU each frame.
    #[must_use]
    pub fn gpu_unsupported_reason(&self) -> Option<&'static str> {
        if self.mesh.is_some() {
            Some("mesh particles")
        } else if self.trails.enabled {
            Some("trails")
        } else if self.collision.enabled {
            Some("collisions")
        } else if self.active_sub_emitters().next().is_some() {
            Some("sub-emitters")
        } else if self.lights.enabled {
            Some("particle lights")
        } else if !self.has_plain_stack() {
            Some("a customised module stack (reordered, switched off or added modules)")
        } else {
            None
        }
    }

    /// The most live particles: `max_particles` capped at [`MAX_GPU_PARTICLES`] on the
    /// GPU (`gpu`), at [`MAX_PARTICLES`] on the CPU.
    #[must_use]
    pub fn capacity(&self, gpu: bool) -> u32 {
        if gpu {
            self.max_particles.min(MAX_GPU_PARTICLES)
        } else {
            self.max_particles_clamped()
        }
    }

    /// `max_particles` capped at [`MAX_PARTICLES`].
    #[must_use]
    pub fn max_particles_clamped(&self) -> u32 {
        self.max_particles.min(MAX_PARTICLES)
    }

    /// Why this emitter's mesh particles may cost too much CPU time, if they may: drawn as
    /// meshes with room for more than [`RECOMMENDED_MESH_PARTICLES`] particles.
    #[must_use]
    pub fn mesh_particle_warning(&self) -> Option<String> {
        let max = self.max_particles_clamped();
        if self.mesh.is_none() || max <= RECOMMENDED_MESH_PARTICLES {
            return None;
        }
        let drawn = max.min(MAX_MESH_PARTICLES);
        let capped = if max > MAX_MESH_PARTICLES {
            format!(" Only {MAX_MESH_PARTICLES} are drawn per frame.")
        } else {
            String::new()
        };
        Some(format!(
            "Up to {drawn} mesh particles cost about {:.1} ms of CPU per frame; keep Max particles at or below {RECOMMENDED_MESH_PARTICLES} (billboards are far cheaper).{capped}",
            drawn as f32 / 10_000.0
        ))
    }

    /// Cycle length in `0.01..=MAX_LIFETIME` seconds.
    #[must_use]
    pub fn duration_clamped(&self) -> f32 {
        finite_or(self.duration, 5.0).clamp(0.01, MAX_LIFETIME)
    }

    /// Start delay in `0..=MAX_LIFETIME` seconds.
    #[must_use]
    pub fn start_delay_clamped(&self) -> f32 {
        finite_or(self.start_delay, 0.0).clamp(0.0, MAX_LIFETIME)
    }

    /// Soft-particle fade distance in `0..=100` world units.
    #[must_use]
    pub fn soft_distance_clamped(&self) -> f32 {
        finite_or(self.soft_distance, 0.0).clamp(0.0, 100.0)
    }

    /// Lit amount in `0..=1`.
    #[must_use]
    pub fn lit_clamped(&self) -> f32 {
        finite_or(self.lit, 0.0).clamp(0.0, 1.0)
    }

    /// Emission rate in `0..=MAX_RATE` particles per second.
    #[must_use]
    pub fn rate_clamped(&self) -> f32 {
        finite_or(self.rate, 0.0).clamp(0.0, MAX_RATE)
    }

    /// Drag in `0..=1000` per second.
    #[must_use]
    pub fn drag_clamped(&self) -> f32 {
        finite_or(self.drag, 0.0).clamp(0.0, 1000.0)
    }

    /// Gravity with non-finite components zeroed and each axis within ±1000 m/s².
    #[must_use]
    pub fn gravity_clamped(&self) -> Vec3 {
        let g = self.gravity;
        Vec3::new(
            finite_or(g.x, 0.0),
            finite_or(g.y, 0.0),
            finite_or(g.z, 0.0),
        )
        .clamp(Vec3::splat(-1000.0), Vec3::splat(1000.0))
    }

    /// Brightness multiplier in `0..=1000`.
    #[must_use]
    pub fn intensity_clamped(&self) -> f32 {
        finite_or(self.intensity, 1.0).clamp(0.0, 1000.0)
    }

    /// [`Self::exposure_weight`] made finite and within `0..=1`.
    pub fn exposure_weight_clamped(&self) -> f32 {
        finite_or(self.exposure_weight, 1.0).clamp(0.0, 1.0)
    }

    /// The brightness the particles are drawn with under a scene exposure of
    /// `exposure_ev` stops: [`Self::intensity_clamped`] taken back by the part of the
    /// exposure the [`Self::exposure_weight`] leaves out, so a weight of 0 shows the same
    /// on screen at any exposure.
    pub fn exposed_intensity(&self, exposure_ev: f32) -> f32 {
        let ev = finite_or(exposure_ev, 0.0).clamp(-30.0, 30.0);
        self.intensity_clamped() * (-(1.0 - self.exposure_weight_clamped()) * ev).exp2()
    }

    /// The sub-emitters that are used (the first [`MAX_SUB_EMITTERS`] with a valid target,
    /// none while the Sub-emitters module is off).
    pub fn active_sub_emitters(&self) -> impl Iterator<Item = &SubEmitter> {
        let on = self.module_enabled(&crate::particle_modules::ParticleModule::SubEmitters);
        let n = if on {
            self.sub_emitters.len().min(MAX_SUB_EMITTERS)
        } else {
            0
        };
        self.sub_emitters[..n]
            .iter()
            .filter(|s| s.emitter.is_valid() && s.count_clamped() > 0)
    }

    /// The [`SubEmitterTrigger::bit`]s of the active sub-emitters.
    #[must_use]
    pub fn sub_emitter_triggers(&self) -> u8 {
        self.active_sub_emitters()
            .fold(0, |mask, s| mask | s.trigger.bit())
    }

    /// The bursts that are used (the first [`MAX_BURSTS`]; none while the Spawn Bursts
    /// module is off).
    #[must_use]
    pub fn active_bursts(&self) -> &[ParticleBurst] {
        if !self.module_enabled(&crate::particle_modules::ParticleModule::SpawnBursts) {
            return &[];
        }
        &self.bursts[..self.bursts.len().min(MAX_BURSTS)]
    }

    /// Lifetime of a particle for the random value `u`, in `0.01..=MAX_LIFETIME` seconds.
    #[must_use]
    pub fn lifetime_at(&self, u: f32) -> f32 {
        self.lifetime.sample(u).clamp(0.01, MAX_LIFETIME)
    }

    /// The longest lifetime any particle can get (seconds).
    #[must_use]
    pub fn max_lifetime(&self) -> f32 {
        self.lifetime_at(0.0).max(self.lifetime_at(1.0))
    }

    /// The colour multiplier at normalized age `t`: the colour gradient with its alpha
    /// scaled by the opacity curve (never negative), as far as their modules run. For many
    /// particles use [`Self::life_view`].
    #[must_use]
    pub fn lifetime_color(&self, t: f32) -> Vec4 {
        self.life_view().color(t)
    }

    /// The emission rate (particles per second) at `t` in `0..=1` of the cycle: the rate
    /// scaled by the rate curve (never negative).
    #[must_use]
    pub fn rate_at(&self, t: f32) -> f32 {
        if !self.module_enabled(&crate::particle_modules::ParticleModule::SpawnRate) {
            return 0.0;
        }
        let rate = self.rate_clamped();
        if self.rate_over_time.keys.is_empty() {
            rate
        } else {
            (rate * self.rate_over_time.evaluate(t).max(0.0)).min(MAX_RATE)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The exposure weight: 1 follows the scene's exposure (physical), 0 cancels it out
    /// (the same on screen at any exposure), and odd values are tamed.
    #[test]
    fn the_exposure_weight_takes_back_part_of_the_exposure() {
        let mut e = ParticleEmitter {
            intensity: 2.0,
            ..ParticleEmitter::default()
        };
        assert_eq!(e.exposed_intensity(5.0), 2.0, "physical by default");
        e.exposure_weight = 0.0;
        assert!((e.exposed_intensity(5.0) - 2.0 / 32.0).abs() < 1e-6);
        assert!((e.exposed_intensity(-2.0) - 8.0).abs() < 1e-5);
        e.exposure_weight = 0.5;
        assert!((e.exposed_intensity(4.0) - 0.5).abs() < 1e-6);
        e.exposure_weight = f32::NAN;
        assert_eq!(e.exposure_weight_clamped(), 1.0);
        e.exposure_weight = 7.0;
        assert_eq!(e.exposure_weight_clamped(), 1.0);
        assert!(e.exposed_intensity(f32::INFINITY).is_finite());
        // Older files without the field stay physical.
        let old: ParticleEmitter = ron::from_str("(intensity: 3.0)").unwrap();
        assert_eq!(old.exposure_weight, 1.0);
    }

    #[test]
    fn ranges_sample_between_bounds_and_survive_garbage() {
        let r = FloatRange::new(2.0, 4.0);
        assert_eq!(r.sample(0.0), 2.0);
        assert_eq!(r.sample(1.0), 4.0);
        assert_eq!(r.sample(0.5), 3.0);
        assert_eq!(r.sample(7.0), 4.0, "u is clamped");
        assert_eq!(FloatRange::new(f32::NAN, 2.0).sample(0.0), 0.0);
        assert_eq!(
            FloatRange::new(5.0, 1.0).sample(1.0),
            1.0,
            "reversed ranges work"
        );
    }

    #[test]
    fn curves_interpolate_and_clamp() {
        let c = ParticleCurve::from_keys(&[(0.0, 0.0), (0.5, 2.0), (1.0, 1.0)]);
        assert_eq!(c.evaluate(0.0), 0.0);
        assert!((c.evaluate(0.25) - 1.0).abs() < 1e-6);
        assert!((c.evaluate(0.75) - 1.5).abs() < 1e-6);
        assert_eq!(c.evaluate(2.0), 1.0);
        assert_eq!(c.evaluate(f32::NAN), 0.0);
        assert_eq!(ParticleCurve::default().evaluate(0.3), 1.0, "empty = 1");
        // Constant before the first and after the last key.
        let mid = ParticleCurve::from_keys(&[(0.4, 3.0), (0.6, 5.0)]);
        assert_eq!(mid.evaluate(0.1), 3.0);
        assert_eq!(mid.evaluate(0.9), 5.0);
        // Garbage keys are skipped, duplicate times do not divide by zero.
        let bad = ParticleCurve::from_keys(&[(f32::NAN, 9.0), (0.5, 1.0), (0.5, 2.0)]);
        assert!(bad.evaluate(0.7).is_finite());
        assert_eq!(bad.evaluate(0.2), 1.0);
    }

    #[test]
    fn smooth_curves_ease_and_never_overshoot() {
        let grow = ParticleCurve::from_keys(&[(0.0, 0.0), (1.0, 1.0)])
            .with_interpolation(CurveInterpolation::Smooth);
        assert_eq!(grow.evaluate(0.0), 0.0);
        assert_eq!(grow.evaluate(1.0), 1.0);
        assert!((grow.evaluate(0.5) - 0.5).abs() < 1e-6, "symmetric");
        assert!(grow.evaluate(0.1) < 0.1, "eases in (flat start)");
        assert!(grow.evaluate(0.9) > 0.9, "eases out");
        // A sharp peak and steps: monotone between keys, never outside the key values.
        let spiky = ParticleCurve::from_keys(&[
            (0.0, 0.0),
            (0.1, 5.0),
            (0.2, 5.0),
            (0.25, 0.0),
            (0.6, 0.1),
            (1.0, 3.0),
        ])
        .with_interpolation(CurveInterpolation::Smooth);
        let mut last = spiky.evaluate(0.6);
        for i in 0..=400 {
            let t = i as f32 / 400.0;
            let v = spiky.evaluate(t);
            assert!((0.0..=5.0).contains(&v), "t={t} v={v}");
            if t >= 0.6 {
                assert!(v >= last - 1e-6, "rising run never dips at {t}");
                last = v;
            }
            if (0.1..=0.2).contains(&t) {
                assert!((v - 5.0).abs() < 1e-5, "flat segment stays flat at {t}");
            }
        }
        // Keys pass through exactly.
        assert!(spiky.evaluate(0.25).abs() < 1e-6);
        assert!((spiky.evaluate(0.6) - 0.1).abs() < 1e-6);
        // Garbage keys and duplicate times stay finite.
        let bad = ParticleCurve::from_keys(&[
            (f32::NAN, 9.0),
            (0.5, 1.0),
            (0.5, 2.0),
            (0.7, 1e30),
            (0.8, -1e30),
        ])
        .with_interpolation(CurveInterpolation::Smooth);
        for i in 0..=20 {
            assert!(bad.evaluate(i as f32 / 20.0).is_finite());
        }
        assert_eq!(
            ParticleCurve::default()
                .with_interpolation(CurveInterpolation::Smooth)
                .evaluate(0.4),
            1.0
        );
    }

    #[test]
    fn curves_without_interpolation_load_as_linear() {
        let c: ParticleCurve = ron::from_str("(keys: [(t: 0.0, value: 1.0)])").unwrap();
        assert_eq!(c.interpolation, CurveInterpolation::Linear);
        assert_eq!(c.evaluate(0.5), 1.0);
    }

    #[test]
    fn gradients_interpolate_colors() {
        let g = ParticleGradient::from_keys(&[(0.0, Vec4::ZERO), (1.0, Vec4::ONE)]);
        assert!(g.evaluate(0.25).abs_diff_eq(Vec4::splat(0.25), 1e-6));
        assert_eq!(ParticleGradient::default().evaluate(0.5), Vec4::ONE);
        let e = ParticleEmitter::default();
        assert_eq!(
            e.color_over_lifetime.evaluate(0.0).w,
            0.0,
            "default fades in"
        );
        assert_eq!(e.color_over_lifetime.evaluate(1.0).w, 0.0, "and out");
        assert_eq!(e.color_over_lifetime.evaluate(0.15).w, 1.0);
    }

    #[test]
    fn trail_settings_are_clamped_and_off_by_default() {
        let e = ParticleEmitter::default();
        assert!(!e.trails.enabled);
        assert!(e.mesh.is_none());
        assert!(e.trails.draws_particles());
        let silly = ParticleTrails {
            enabled: true,
            show_particles: false,
            max_points: 100_000,
            min_distance: f32::NAN,
            lifetime: -4.0,
            width: f32::INFINITY,
            tile_length: 0.0,
            ..ParticleTrails::default()
        };
        assert_eq!(silly.max_points_clamped(), MAX_TRAIL_POINTS);
        assert_eq!(silly.min_distance_clamped(), 0.1);
        assert_eq!(silly.lifetime_clamped(), 0.01);
        assert_eq!(silly.width_clamped(), 0.1);
        assert_eq!(silly.tile_length_clamped(), 0.01);
        assert!(!silly.draws_particles());
        assert_eq!(
            ParticleTrails {
                max_points: 0,
                ..silly
            }
            .max_points_clamped(),
            2
        );
    }

    #[test]
    fn old_emitters_load_without_trails_or_meshes() {
        let e: ParticleEmitter = ron::from_str("(rate: 5.0)").unwrap();
        assert_eq!(e.rate, 5.0);
        assert_eq!(e.trails, ParticleTrails::default());
        assert!(e.mesh.is_none());
        let m: ParticleEmitter =
            ron::from_str("(mesh: Some((mesh: Primitive(Sphere), align: Velocity)))").unwrap();
        let mesh = m.mesh.unwrap();
        assert_eq!(mesh.align, MeshParticleAlign::Velocity);
        assert!(mesh.cast_shadows);
    }

    #[test]
    fn many_keys_are_capped() {
        let keys: Vec<(f32, f32)> = (0..100).map(|i| (i as f32 / 99.0, i as f32)).collect();
        let c = ParticleCurve::from_keys(&keys);
        // Only the first MAX_CURVE_KEYS keys count: past them the curve holds the last one.
        assert_eq!(c.evaluate(1.0), (MAX_CURVE_KEYS - 1) as f32);
    }

    #[test]
    fn flipbook_frames() {
        let f = Flipbook {
            columns: 4,
            rows: 2,
            fps: 0.0,
            random_start: false,
        };
        assert_eq!(f.frame_count(), 8);
        assert_eq!(f.frame(0.0, 0.0, 0), 0);
        assert_eq!(f.frame(0.5, 0.0, 0), 4);
        assert_eq!(f.frame(1.0, 0.0, 0), 7, "the last frame at death");
        assert_eq!(f.frame(0.5, 0.0, 6), 2, "wraps from the start frame");
        let timed = Flipbook { fps: 10.0, ..f };
        assert_eq!(timed.frame(0.0, 0.35, 0), 3);
        assert_eq!(timed.frame(0.0, 1.0, 0), 2, "loops");
        let silly = Flipbook {
            columns: 0,
            rows: 1000,
            fps: f32::NAN,
            random_start: true,
        };
        assert_eq!(silly.grid(), (1, MAX_FLIPBOOK_EDGE));
        assert!(silly.frame(0.5, 1.0, 3) < silly.frame_count());
        assert_eq!(Flipbook::default().frame(0.7, 3.0, 0), 0);
    }

    #[test]
    fn bursts_repeat_and_clamp() {
        let b = ParticleBurst {
            time: 1.0,
            count: 1_000_000,
            cycles: 3,
            interval: 0.5,
        };
        assert_eq!(b.fire_time(0), Some(1.0));
        assert_eq!(b.fire_time(2), Some(2.0));
        assert_eq!(b.fire_time(3), None);
        assert_eq!(b.count_clamped(), MAX_BURST_COUNT);
        let zero = ParticleBurst { cycles: 0, ..b };
        assert_eq!(zero.fire_time(0), Some(1.0), "at least one cycle");
        assert_eq!(zero.fire_time(1), None);
        let many = ParticleBurst {
            cycles: u32::MAX,
            ..b
        };
        assert_eq!(many.cycles_clamped(), MAX_BURST_CYCLES);
        assert!(many.fire_time(MAX_BURST_CYCLES).is_none());
        let garbage = ParticleBurst {
            time: f32::NAN,
            interval: -3.0,
            ..b
        };
        assert_eq!(garbage.fire_time(1), Some(0.0));
    }

    #[test]
    fn clamped_accessors_sanitize() {
        let e = ParticleEmitter {
            max_particles: u32::MAX,
            duration: f32::INFINITY,
            rate: -5.0,
            drag: f32::NAN,
            gravity: Vec3::new(f32::NAN, -1e9, 2.0),
            intensity: f32::NAN,
            lifetime: FloatRange::new(-1.0, 1e9),
            bursts: vec![ParticleBurst::default(); 100],
            soft_distance: f32::INFINITY,
            lit: -2.0,
            ..ParticleEmitter::default()
        };
        assert_eq!(e.soft_distance_clamped(), 0.0);
        assert_eq!(e.lit_clamped(), 0.0);
        assert_eq!(e.max_particles_clamped(), MAX_PARTICLES);
        assert!(e.mesh_particle_warning().is_none(), "billboards are cheap");
        assert_eq!(e.duration_clamped(), 5.0);
        assert_eq!(e.rate_clamped(), 0.0);
        assert_eq!(e.drag_clamped(), 0.0);
        assert_eq!(e.gravity_clamped(), Vec3::new(0.0, -1000.0, 2.0));
        assert_eq!(e.intensity_clamped(), 1.0);
        assert_eq!(e.lifetime_at(0.0), 0.01);
        assert_eq!(e.max_lifetime(), MAX_LIFETIME);
        assert_eq!(e.active_bursts().len(), MAX_BURSTS);
    }

    #[test]
    fn many_mesh_particles_are_flagged() {
        let mut e = ParticleEmitter {
            mesh: Some(ParticleMesh::default()),
            max_particles: RECOMMENDED_MESH_PARTICLES,
            ..ParticleEmitter::default()
        };
        assert_eq!(e.mesh_particle_warning(), None);
        e.max_particles = 25_000;
        let w = e.mesh_particle_warning().unwrap();
        assert!(w.contains("2.5 ms") && !w.contains("Only"), "{w}");
        e.max_particles = 100_000;
        let w = e.mesh_particle_warning().unwrap();
        assert!(w.contains(&format!("Only {MAX_MESH_PARTICLES}")), "{w}");
        e.mesh = None;
        assert_eq!(e.mesh_particle_warning(), None);
    }

    #[test]
    fn ron_round_trip_and_defaults() {
        let e = ParticleEmitter {
            shape: EmitterShape::Box {
                half_extents: Vec3::new(1.0, 0.5, 2.0),
            },
            bursts: vec![ParticleBurst::default()],
            texture: Some("textures/smoke.png".into()),
            blend: ParticleBlend::Alpha,
            space: SimulationSpace::Local,
            color_alt: Some(Vec4::ONE),
            ..ParticleEmitter::default()
        };
        let text = ron::to_string(&e).unwrap();
        assert_eq!(ron::from_str::<ParticleEmitter>(&text).unwrap(), e);
        let json = serde_json::to_value(&e).unwrap();
        assert_eq!(serde_json::from_value::<ParticleEmitter>(json).unwrap(), e);
        // Missing fields take their defaults.
        let sparse: ParticleEmitter =
            ron::from_str("(rate: 5.0, shape: Sphere(radius: 2.0, surface: true))").unwrap();
        assert_eq!(sparse.rate, 5.0);
        assert_eq!(sparse.max_particles, 1000);
        assert_eq!(sparse.shape.name(), "sphere");
    }

    #[test]
    fn collision_settings_are_sanitized() {
        let c = ParticleCollision {
            enabled: true,
            colliders: false,
            planes: vec![CollisionPlane {
                point: Vec3::new(0.0, 2.0, 0.0),
                normal: Vec3::new(0.0, 3.0, 0.0),
            }],
            radius: f32::NAN,
            bounce: 4.0,
            friction: -1.0,
            lifetime_loss: f32::INFINITY,
            ..ParticleCollision::default()
        };
        assert!(c.is_active());
        assert_eq!(c.planes[0].equation(), Some((Vec3::Y, 2.0)));
        assert_eq!(c.radius_clamped(), 0.0);
        assert_eq!(c.bounce_clamped(), 1.0);
        assert_eq!(c.friction_clamped(), 0.0);
        assert_eq!(c.lifetime_loss_clamped(), 0.0);
        // Degenerate planes are off; without colliders nothing is left to test.
        let flat = ParticleCollision {
            planes: vec![CollisionPlane {
                point: Vec3::ZERO,
                normal: Vec3::ZERO,
            }],
            ..c.clone()
        };
        assert_eq!(flat.planes[0].equation(), None);
        assert!(!flat.is_active());
        assert!(!ParticleCollision::default().is_active(), "off by default");
        let many = ParticleCollision {
            planes: vec![CollisionPlane::default(); MAX_COLLISION_PLANES + 3],
            ..ParticleCollision::default()
        };
        assert_eq!(many.active_planes().len(), MAX_COLLISION_PLANES);
    }

    #[test]
    fn sub_emitters_need_a_target_and_are_bounded() {
        let target = EntityId(7);
        let mut e = ParticleEmitter {
            sub_emitters: vec![
                SubEmitter {
                    trigger: SubEmitterTrigger::Birth,
                    emitter: EntityId::INVALID,
                    ..SubEmitter::default()
                },
                SubEmitter {
                    trigger: SubEmitterTrigger::Collision,
                    emitter: target,
                    count: 1_000_000,
                    inherit_velocity: f32::NAN,
                    ..SubEmitter::default()
                },
            ],
            ..ParticleEmitter::default()
        };
        assert_eq!(e.active_sub_emitters().count(), 1, "no target: unused");
        assert_eq!(e.sub_emitter_triggers(), SubEmitterTrigger::Collision.bit());
        let s = e.sub_emitters[1];
        assert_eq!(s.count_clamped(), MAX_SUB_EMITTER_COUNT);
        assert_eq!(s.inherit_velocity_clamped(), 0.0);
        e.sub_emitters = vec![
            SubEmitter {
                emitter: target,
                ..SubEmitter::default()
            };
            MAX_SUB_EMITTERS + 4
        ];
        assert_eq!(e.active_sub_emitters().count(), MAX_SUB_EMITTERS);
        let text = ron::to_string(&e).unwrap();
        assert_eq!(ron::from_str::<ParticleEmitter>(&text).unwrap(), e);
    }

    #[test]
    fn lifetime_curves_default_to_no_change_and_scale_when_set() {
        let mut e = ParticleEmitter::default();
        assert_eq!(e.lifetime_color(0.5), e.color_over_lifetime.evaluate(0.5));
        assert_eq!(e.rate_at(0.3), e.rate_clamped());
        e.alpha_over_lifetime = ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 0.0)]);
        let c = e.lifetime_color(0.75);
        assert!((c.w - e.color_over_lifetime.evaluate(0.75).w * 0.25).abs() < 1e-5);
        e.alpha_over_lifetime = ParticleCurve::from_keys(&[(0.0, -3.0)]);
        assert_eq!(e.lifetime_color(0.2).w, 0.0, "negative alpha clamps");
        e.rate = 40.0;
        e.rate_over_time = ParticleCurve::from_keys(&[(0.0, 0.0), (1.0, 2.0)]);
        assert!((e.rate_at(0.5) - 40.0).abs() < 1e-4);
        assert_eq!(e.rate_at(0.0), 0.0);
        e.rate_over_time = ParticleCurve::from_keys(&[(0.0, 1e30)]);
        assert_eq!(
            e.rate_at(0.5),
            MAX_RATE,
            "the multiplied rate stays bounded"
        );
    }

    #[test]
    fn particle_lights_are_off_by_default_bounded_and_pick_a_stable_share() {
        let e = ParticleEmitter::default();
        assert!(!e.lights.active(), "existing effects gain no lights");
        // A scene written before particle lights loads with them off.
        let old: ParticleEmitter = ron::from_str("(rate: 5.0)").unwrap();
        assert_eq!(old.lights, ParticleLights::default());
        let on = ParticleLights {
            enabled: true,
            ..ParticleLights::default()
        };
        assert!(on.active());
        assert!(
            (0..100).all(|s| on.carries(s)),
            "ratio 1 lights every particle"
        );
        let garbage = ParticleLights {
            enabled: true,
            ratio: f32::NAN,
            range: f32::INFINITY,
            intensity: -3.0,
            max_lights: u32::MAX,
            ..ParticleLights::default()
        };
        assert!(!garbage.active());
        assert_eq!(garbage.ratio_clamped(), 0.0);
        assert_eq!(garbage.range_clamped(), 2.0);
        assert_eq!(
            garbage.max_lights_clamped(),
            MAX_PARTICLE_LIGHTS_PER_EMITTER
        );
        // A quarter of the particles, the same ones every time.
        let quarter = ParticleLights { ratio: 0.25, ..on };
        let picked: Vec<u32> = (0..4000).filter(|&s| quarter.carries(s)).collect();
        assert!((900..1100).contains(&picked.len()), "{}", picked.len());
        let again: Vec<u32> = (0..4000).filter(|&s| quarter.carries(s)).collect();
        assert_eq!(picked, again);
        // Not every fourth: neighbouring births are independent.
        assert!(picked.windows(2).any(|w| w[1] - w[0] == 1));
        let back: ParticleLights = ron::from_str(&ron::to_string(&quarter).unwrap()).unwrap();
        assert_eq!(back, quarter);
    }

    #[test]
    fn noise_is_off_by_default_smooth_bounded_and_deterministic() {
        let off = ParticleNoise::default();
        assert!(!off.active());
        assert_eq!(off.acceleration(Vec3::ONE, 3.0), Vec3::ZERO);
        let n = ParticleNoise {
            strength: 2.0,
            frequency: 1.3,
            scroll: 0.7,
            octaves: 3,
        };
        let mut seen_nonzero = false;
        let mut prev = n.acceleration(Vec3::ZERO, 0.0);
        for i in 1..400 {
            let p = Vec3::new(i as f32 * 0.01, i as f32 * 0.007, -(i as f32) * 0.013);
            let a = n.acceleration(p, i as f32 * 0.01);
            assert!(a.is_finite());
            assert!(a.abs().max_element() <= 2.0 + 1e-4, "bounded: {a}");
            assert!((a - prev).length() < 0.5, "smooth between nearby samples");
            assert_eq!(a, n.acceleration(p, i as f32 * 0.01), "deterministic");
            seen_nonzero |= a.length() > 0.2;
            prev = a;
        }
        assert!(seen_nonzero, "the field actually pushes");
        // The time scrolls the field.
        let p = Vec3::new(0.3, 0.2, 0.1);
        assert_ne!(n.acceleration(p, 0.0), n.acceleration(p, 1.0));
        // Garbage in: still finite.
        let bad = ParticleNoise {
            strength: 1.0,
            frequency: f32::NAN,
            scroll: f32::INFINITY,
            octaves: 99,
        };
        assert!(
            bad.acceleration(Vec3::splat(f32::NAN), f32::NAN)
                .is_finite()
        );
        assert!(n.acceleration(Vec3::splat(1e30), 1e30).is_finite());
        let nan = ParticleNoise {
            strength: f32::NAN,
            ..n
        };
        assert!(!nan.active());
    }

    #[test]
    fn builtin_textures_round_trip_their_paths() {
        for t in BuiltinParticleTexture::ALL {
            assert_eq!(BuiltinParticleTexture::from_path(&t.path()), Some(t));
        }
        assert_eq!(BuiltinParticleTexture::Flame.grid(), (4, 4));
        assert_eq!(BuiltinParticleTexture::from_path("builtin:nope"), None);
        assert_eq!(
            BuiltinParticleTexture::from_path("textures/smoke.png"),
            None
        );
    }

    #[test]
    fn old_emitters_load_with_the_new_fields_defaulted() {
        let text = "(rate: 12.0)";
        let e: ParticleEmitter = ron::from_str(text).unwrap();
        assert!(e.speed_over_lifetime.keys.is_empty());
        assert!(e.alpha_over_lifetime.keys.is_empty());
        assert!(!e.noise.active());
        let mut e = e;
        e.noise.strength = 1.5;
        e.spin_over_lifetime = ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 0.2)]);
        let back: ParticleEmitter = ron::from_str(&ron::to_string(&e).unwrap()).unwrap();
        assert_eq!(back, e);
    }

    #[test]
    fn gpu_emitters_name_what_keeps_them_on_the_cpu() {
        let mut e = ParticleEmitter {
            gpu: true,
            max_particles: 5_000_000,
            ..ParticleEmitter::default()
        };
        assert_eq!(e.gpu_unsupported_reason(), None);
        assert_eq!(e.capacity(true), MAX_GPU_PARTICLES);
        assert_eq!(e.capacity(false), MAX_PARTICLES);
        e.collision.enabled = true;
        assert_eq!(e.gpu_unsupported_reason(), Some("collisions"));
        e.mesh = Some(ParticleMesh::default());
        assert_eq!(e.gpu_unsupported_reason(), Some("mesh particles"));
        // Old scenes load with the CPU path.
        let old: ParticleEmitter = ron::from_str("(rate: 5.0)").unwrap();
        assert!(!old.gpu);
    }
}
