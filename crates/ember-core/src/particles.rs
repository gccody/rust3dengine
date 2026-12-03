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

/// Hard cap of live particles per emitter, whatever `max_particles` says.
pub const MAX_PARTICLES: u32 = 100_000;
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

/// A value over a particle's life, linear between keys (sorted by `t`). Without keys the
/// value is 1 everywhere, so the curve multiplies nothing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParticleCurve {
    /// Keys in ascending `t` (keys out of order are evaluated in list order).
    pub keys: Vec<CurveKey>,
}

impl ParticleCurve {
    /// A curve through the given `(t, value)` keys.
    #[must_use]
    pub fn from_keys(keys: &[(f32, f32)]) -> Self {
        Self {
            keys: keys
                .iter()
                .map(|&(t, value)| CurveKey { t, value })
                .collect(),
        }
    }

    /// The value at normalized age `t` (clamped to `0..=1`). Keys with non-finite fields
    /// are skipped; past the first and last key the curve is constant.
    #[must_use]
    pub fn evaluate(&self, t: f32) -> f32 {
        let t = finite_or(t, 0.0).clamp(0.0, 1.0);
        let mut prev: Option<CurveKey> = None;
        for k in self.keys.iter().take(MAX_CURVE_KEYS) {
            if !k.t.is_finite() || !k.value.is_finite() {
                continue;
            }
            if t <= k.t {
                return match prev {
                    Some(p) if k.t > p.t => p.value + (k.value - p.value) * (t - p.t) / (k.t - p.t),
                    _ => k.value,
                };
            }
            prev = Some(*k);
        }
        prev.map_or(1.0, |p| p.value)
    }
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
        }
    }
}

impl ParticleEmitter {
    /// `max_particles` capped at [`MAX_PARTICLES`].
    #[must_use]
    pub fn max_particles_clamped(&self) -> u32 {
        self.max_particles.min(MAX_PARTICLES)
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

    /// The bursts that are used (the first [`MAX_BURSTS`]).
    #[must_use]
    pub fn active_bursts(&self) -> &[ParticleBurst] {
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
