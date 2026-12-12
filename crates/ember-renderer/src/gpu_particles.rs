//! GPU-simulated particle emitters: what a frame tells the renderer about them.
//!
//! **Why.** CPU particles cost the CPU every particle every frame: integrating it, turning
//! it into an instance, sorting and uploading it. That is fine for the hundreds to few
//! thousands of an ordinary effect, but a snowstorm or a swarm of a hundred thousand
//! sparks spends milliseconds there. A GPU emitter keeps its particles in a storage buffer
//! that a compute shader moves and ages every frame and the billboard pass draws from
//! directly, so the per-particle work never touches the CPU or the bus.
//!
//! **Who decides what.** Spawning stays with the caller (the runtime): emission rate,
//! bursts, shapes and random ranges are evaluated on the CPU, so the same seed emits the
//! same particles whether the CPU or the GPU simulates them and live counts stay exact.
//! Each frame the caller sends its recent births ([`GpuParticleSpawn`], already in their
//! pool slot, numbered by birth) and the emitter's simulation clock
//! ([`GpuParticleEmitter::clock`]); the renderer keeps the pool between frames, keyed by
//! [`GpuParticleEmitter::pool`], with the clock it last advanced to and the last birth it
//! wrote. The compute pass first advances every live slot by the clock's progress (age,
//! gravity, drag, turbulence, the speed and spin curves), then writes the births it has
//! not written yet, so a particle born this frame is not advanced twice. Nothing is
//! consumed by drawing: several renderers of one world (the editor's quad view) each keep
//! their own pool in step. The vertex shader applies the size curve, the colour over lifetime and the
//! flipbook frame, exactly like the CPU extraction does for CPU particles; curves arrive as
//! [`GPU_CURVE_SAMPLES`] samples.
//!
//! **Limits.** Pools hold at most [`MAX_GPU_POOL`] particles; pools the frames stop
//! mentioning are freed after [`GPU_POOL_GRACE_FRAMES`]. Alpha-blended GPU emitters are
//! drawn in slot order, not sorted back to front per particle (sorting a million particles
//! a frame is its own GPU pass); additive blending, which needs no order, is the natural
//! fit. Every CPU helper here is pure so it is unit tested without a GPU.

use glam::{Mat4, Vec3, Vec4};

use crate::frame::TextureHandle;
use crate::particles::ParticleBlendMode;

/// Samples of each lifetime curve sent with a GPU emitter (linear in between).
pub const GPU_CURVE_SAMPLES: usize = 32;
/// Largest pool of one GPU emitter (particles).
pub const MAX_GPU_POOL: u32 = 1 << 20;
/// Frames a pool survives without being mentioned before its buffers are freed.
pub const GPU_POOL_GRACE_FRAMES: u64 = 120;

/// A particle born this frame, written into slot `slot` of its emitter's pool (replacing
/// whatever was there).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpuParticleSpawn {
    /// Pool slot (`< capacity`; others are ignored).
    pub slot: u32,
    /// Birth number in its emitter (wrapping): births the pool already holds are skipped.
    pub serial: u32,
    /// Position in the emitter's simulation space.
    pub position: Vec3,
    /// Velocity (m/s, simulation space).
    pub velocity: Vec3,
    /// Seconds already lived.
    pub age: f32,
    /// Seconds it lives.
    pub lifetime: f32,
    /// Start size (scaled by the size curve).
    pub size: f32,
    /// Rotation around the view axis (radians).
    pub rotation: f32,
    /// Spin (radians per second).
    pub spin: f32,
    /// Start colour (multiplied by the colour over lifetime).
    pub color: Vec4,
    /// First flipbook frame.
    pub start_frame: u32,
}

/// Lifetime curves of a GPU emitter, sampled at `GPU_CURVE_SAMPLES` evenly spaced ages
/// (`i / (GPU_CURVE_SAMPLES - 1)`). `None`: the multiplier is 1 (the curve has no keys).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuParticleCurves {
    /// Speed multiplier.
    pub speed: Option<[f32; GPU_CURVE_SAMPLES]>,
    /// Spin multiplier.
    pub spin: Option<[f32; GPU_CURVE_SAMPLES]>,
    /// Size multiplier.
    pub size: Option<[f32; GPU_CURVE_SAMPLES]>,
    /// Colour (gradient times opacity) multiplier.
    pub color: Option<[Vec4; GPU_CURVE_SAMPLES]>,
}

/// Samples `f` at the curve sample ages.
#[must_use]
pub fn sample_curve<T: Copy + Default>(f: impl Fn(f32) -> T) -> [T; GPU_CURVE_SAMPLES] {
    let mut out = [T::default(); GPU_CURVE_SAMPLES];
    for (i, v) in out.iter_mut().enumerate() {
        *v = f(i as f32 / (GPU_CURVE_SAMPLES - 1) as f32);
    }
    out
}

/// Reads a sampled curve at normalized age `t` (clamped), linear between samples: what
/// the shaders do.
#[must_use]
pub fn curve_at(samples: &[f32; GPU_CURVE_SAMPLES], t: f32) -> f32 {
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let x = t * (GPU_CURVE_SAMPLES - 1) as f32;
    let i = (x.floor() as usize).min(GPU_CURVE_SAMPLES - 2);
    let f = x - i as f32;
    samples[i] + (samples[i + 1] - samples[i]) * f
}

/// Turbulence of a GPU emitter (see `ember_core::ParticleNoise`; strength 0 = off).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuParticleNoise {
    /// Acceleration (m/s²).
    pub strength: f32,
    /// Swirls per metre.
    pub frequency: f32,
    /// How fast the field changes.
    pub scroll: f32,
    /// Octaves (1..=4).
    pub octaves: u32,
    /// The field's clock at the end of this frame's step (s).
    pub time: f32,
}

/// One GPU emitter of this frame (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpuParticleEmitter {
    /// Identifies the pool across frames (a fresh id starts an empty pool).
    pub pool: u64,
    /// Slots in the pool (`1..=MAX_GPU_POOL`). Changing it starts the pool over.
    pub capacity: u32,
    /// Slots that may hold a live particle (`slot < active`): only these are simulated and
    /// drawn (the caller hands out low slots first).
    pub active: u32,
    /// The emitter's simulation clock (s): the pool advances by its progress since the
    /// renderer last saw it (at most a second per frame).
    pub clock: f64,
    /// Changes when the effect is cleared: the pool is emptied first.
    pub generation: u32,
    /// The spawns of this emitter: `FrameDesc::gpu_particle_spawns[first..first + count]`.
    pub spawns_first: u32,
    /// Number of spawns.
    pub spawns_count: u32,
    /// Acceleration in simulation space (m/s²).
    pub gravity: Vec3,
    /// Velocity lost per second.
    pub drag: f32,
    /// Turbulence.
    pub noise: GpuParticleNoise,
    /// Lifetime curves.
    pub curves: GpuParticleCurves,
    /// Colour intensity (multiplies RGB).
    pub intensity: f32,
    /// Simulation space to world (identity for world-space emitters).
    pub to_world: Mat4,
    /// Where the effect is, for ordering it among the frame's other transparent draws.
    pub center: Vec3,
    /// sRGB texture; `None` draws a soft round dot.
    pub texture: Option<TextureHandle>,
    /// Additive or alpha blending.
    pub blend: ParticleBlendMode,
    /// Flipbook grid `(columns, rows)`.
    pub flipbook: (u32, u32),
    /// Flipbook frames per second (0: the frames span each particle's life).
    pub flipbook_fps: f32,
    /// Soft-particle fade distance (world units, 0 = hard).
    pub soft_distance: f32,
    /// How much scene light modulates the colour (0..=1).
    pub lit: f32,
}

impl Default for GpuParticleEmitter {
    fn default() -> Self {
        Self {
            pool: 0,
            capacity: 0,
            active: 0,
            clock: 0.0,
            generation: 0,
            spawns_first: 0,
            spawns_count: 0,
            gravity: Vec3::ZERO,
            drag: 0.0,
            noise: GpuParticleNoise::default(),
            curves: GpuParticleCurves::default(),
            intensity: 1.0,
            to_world: Mat4::IDENTITY,
            center: Vec3::ZERO,
            texture: None,
            blend: ParticleBlendMode::Additive,
            flipbook: (1, 1),
            flipbook_fps: 0.0,
            soft_distance: 0.0,
            lit: 0.0,
        }
    }
}

impl GpuParticleEmitter {
    /// The capacity clamped to `1..=MAX_GPU_POOL`.
    #[must_use]
    pub fn capacity_clamped(&self) -> u32 {
        self.capacity.clamp(1, MAX_GPU_POOL)
    }

    /// The active slots clamped to the capacity.
    #[must_use]
    pub fn active_clamped(&self) -> u32 {
        self.active.min(self.capacity_clamped())
    }

    /// The emitter's spawns within `all` (clipped to the slice).
    #[must_use]
    pub fn spawns<'a>(&self, all: &'a [GpuParticleSpawn]) -> &'a [GpuParticleSpawn] {
        let start = (self.spawns_first as usize).min(all.len());
        let end = start
            .saturating_add(self.spawns_count as usize)
            .min(all.len());
        &all[start..end]
    }

    /// The step from clock `since` to this frame's clock in seconds: finite, `0..=1` (a
    /// long hitch does not throw particles across the level in one step).
    #[must_use]
    pub fn step_since(&self, since: f64) -> f32 {
        let dt = self.clock - since;
        if dt.is_finite() {
            dt.clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }
}

/// Whether birth number `serial` comes after `last` (wrapping: fewer than 2³¹ births
/// apart).
#[must_use]
pub fn born_after(serial: u32, last: u32) -> bool {
    (serial.wrapping_sub(last) as i32) > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curves_are_sampled_and_read_back_linearly() {
        let ramp = sample_curve(|t| t * 2.0);
        assert_eq!(ramp[0], 0.0);
        assert_eq!(ramp[GPU_CURVE_SAMPLES - 1], 2.0);
        for t in [0.0, 0.1, 0.37, 0.5, 0.99, 1.0] {
            assert!((curve_at(&ramp, t) - t * 2.0).abs() < 1e-5, "{t}");
        }
        assert_eq!(curve_at(&ramp, -3.0), 0.0);
        assert_eq!(curve_at(&ramp, 7.0), 2.0);
        assert_eq!(curve_at(&ramp, f32::NAN), 0.0);
    }

    #[test]
    fn births_compare_across_the_wrap() {
        assert!(born_after(5, 4));
        assert!(!born_after(4, 4));
        assert!(!born_after(3, 4));
        assert!(born_after(2, u32::MAX - 1));
    }

    #[test]
    fn emitter_inputs_are_clamped() {
        let e = GpuParticleEmitter {
            capacity: u32::MAX,
            active: u32::MAX,
            clock: f64::INFINITY,
            spawns_first: 2,
            spawns_count: 10,
            ..GpuParticleEmitter::default()
        };
        assert_eq!(e.capacity_clamped(), MAX_GPU_POOL);
        assert_eq!(e.active_clamped(), MAX_GPU_POOL);
        assert_eq!(e.step_since(0.0), 0.0);
        let spawn = GpuParticleSpawn {
            slot: 0,
            serial: 0,
            position: Vec3::ZERO,
            velocity: Vec3::ZERO,
            age: 0.0,
            lifetime: 1.0,
            size: 1.0,
            rotation: 0.0,
            spin: 0.0,
            color: Vec4::ONE,
            start_frame: 0,
        };
        assert_eq!(e.spawns(&[spawn; 4]).len(), 2);
        let later = GpuParticleEmitter { clock: 9.0, ..e };
        assert_eq!(later.step_since(8.75), 0.25);
        assert_eq!(later.step_since(0.0), 1.0);
        assert_eq!(later.step_since(10.0), 0.0);
        assert_eq!(GpuParticleEmitter::default().capacity_clamped(), 1);
    }
}
