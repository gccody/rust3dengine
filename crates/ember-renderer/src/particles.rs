//! Particle billboards: what a frame tells the renderer about particle systems.
//!
//! Particles are simulated elsewhere (the runtime does it on the CPU, so gameplay can read
//! and drive them deterministically); the renderer only needs each particle's final state
//! for this frame. A [`ParticleBatch`] is one system (one texture and blend mode) whose
//! particles are a range of [`crate::FrameDesc::particles`]. Every particle is drawn as a
//! camera-facing quad by one instanced draw per batch: alpha-blended batches are sorted back
//! to front per particle and batches are ordered back to front by their centre, after the
//! opaque scene, the sky and alpha-blended meshes (see `docs/renderer.md`, *Particles*).
//!
//! The helpers here are CPU-only so the sorting and flipbook math are unit tested without a
//! GPU.

use glam::{Vec3, Vec4};

use crate::frame::TextureHandle;

/// Most particle instances drawn in one frame; the rest are skipped (logged once).
pub const MAX_PARTICLE_INSTANCES: usize = 1 << 20;
/// Largest flipbook grid edge the renderer accepts (larger values are clamped).
pub const MAX_FLIPBOOK_EDGE: u32 = 64;

/// How a particle batch combines with the image behind it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ParticleBlendMode {
    /// `dst + src · alpha`: order independent, for fire, sparks and glows.
    #[default]
    Additive,
    /// Premultiplied alpha blending, sorted back to front: smoke, dust, leaves.
    Alpha,
}

/// One particle of this frame, in world space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParticleInstance {
    /// Centre of the billboard.
    pub position: Vec3,
    /// Width and height of the billboard (world units).
    pub size: f32,
    /// Linear RGBA color (values above 1 are allowed and glow through bloom). Multiplied by
    /// the texture; alpha is the coverage.
    pub color: Vec4,
    /// Rotation of the billboard around the view axis (radians, counter-clockwise).
    pub rotation: f32,
    /// Flipbook frame (row-major, wrapped to the batch's frame count).
    pub frame: u32,
}

impl Default for ParticleInstance {
    fn default() -> Self {
        Self {
            position: Vec3::ZERO,
            size: 1.0,
            color: Vec4::ONE,
            rotation: 0.0,
            frame: 0,
        }
    }
}

/// One particle system of this frame: its particles are
/// `FrameDesc::particles[first .. first + count]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParticleBatch {
    /// sRGB color texture; `None` draws a soft round dot.
    pub texture: Option<TextureHandle>,
    /// Additive or alpha blending.
    pub blend: ParticleBlendMode,
    /// Flipbook grid `(columns, rows)` of the texture (`(1, 1)`: the whole texture).
    pub flipbook: (u32, u32),
    /// First particle of the batch.
    pub first: u32,
    /// Number of particles. Ranges outside the slice are clipped.
    pub count: u32,
    /// Soft particles: distance (world units) over which a particle fades out in front of
    /// the opaque surface behind it, hiding the hard line where the quad cuts geometry.
    /// `0` disables the fade. Clamped to [`MAX_SOFT_DISTANCE`].
    pub soft_distance: f32,
    /// How much the scene's lights (sky, sun with shadows, directional, point and spot
    /// lights) modulate the particle color: `0` unlit (emissive, the default), `1` fully lit
    /// like a translucent diffuse puff.
    pub lit: f32,
}

/// Largest soft-particle fade distance accepted (world units).
pub const MAX_SOFT_DISTANCE: f32 = 1000.0;

impl Default for ParticleBatch {
    fn default() -> Self {
        Self {
            texture: None,
            blend: ParticleBlendMode::Additive,
            flipbook: (1, 1),
            first: 0,
            count: 0,
            soft_distance: 0.0,
            lit: 0.0,
        }
    }
}

impl ParticleBatch {
    /// The batch's particles within `all` (clipped to the slice).
    #[must_use]
    pub fn instances<'a>(&self, all: &'a [ParticleInstance]) -> &'a [ParticleInstance] {
        let start = (self.first as usize).min(all.len());
        let end = start.saturating_add(self.count as usize).min(all.len());
        &all[start..end]
    }

    /// `(soft distance, lit)` with non-finite values replaced by 0 and clamped to their
    /// ranges.
    #[must_use]
    pub fn shading(&self) -> (f32, f32) {
        let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
        (
            finite(self.soft_distance).clamp(0.0, MAX_SOFT_DISTANCE),
            finite(self.lit).clamp(0.0, 1.0),
        )
    }

    /// The flipbook grid clamped to `1..=MAX_FLIPBOOK_EDGE`.
    #[must_use]
    pub fn grid(&self) -> (u32, u32) {
        (
            self.flipbook.0.clamp(1, MAX_FLIPBOOK_EDGE),
            self.flipbook.1.clamp(1, MAX_FLIPBOOK_EDGE),
        )
    }
}

/// Texture-space rectangle `[u, v, width, height]` of flipbook `frame` in a
/// `columns × rows` sheet (frames run left to right, top to bottom, and wrap).
#[must_use]
pub fn flipbook_rect(frame: u32, columns: u32, rows: u32) -> [f32; 4] {
    let columns = columns.clamp(1, MAX_FLIPBOOK_EDGE);
    let rows = rows.clamp(1, MAX_FLIPBOOK_EDGE);
    let frame = frame % (columns * rows);
    let (w, h) = (1.0 / columns as f32, 1.0 / rows as f32);
    [
        (frame % columns) as f32 * w,
        (frame / columns) as f32 * h,
        w,
        h,
    ]
}

/// Whether a particle can be drawn (finite position, size and color).
#[must_use]
pub fn is_drawable(p: &ParticleInstance) -> bool {
    p.position.is_finite() && p.size.is_finite() && p.size > 0.0 && p.color.is_finite()
}

/// Sorts `order` (`(depth, index)` pairs, depth along the view direction) back to front:
/// the farthest first. Ties keep a stable, index-based order so frames do not flicker.
pub fn sort_back_to_front(order: &mut [(f32, u32)]) {
    order.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_shading_is_sanitized() {
        let batch = ParticleBatch {
            soft_distance: f32::NAN,
            lit: 3.0,
            ..ParticleBatch::default()
        };
        assert_eq!(batch.shading(), (0.0, 1.0));
        let batch = ParticleBatch {
            soft_distance: 1e9,
            lit: -1.0,
            ..ParticleBatch::default()
        };
        assert_eq!(batch.shading(), (MAX_SOFT_DISTANCE, 0.0));
        assert_eq!(ParticleBatch::default().shading(), (0.0, 0.0));
    }

    #[test]
    fn flipbook_rects_tile_the_sheet() {
        assert_eq!(flipbook_rect(0, 1, 1), [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(flipbook_rect(0, 4, 2), [0.0, 0.0, 0.25, 0.5]);
        assert_eq!(flipbook_rect(5, 4, 2), [0.25, 0.5, 0.25, 0.5]);
        assert_eq!(
            flipbook_rect(8, 4, 2),
            flipbook_rect(0, 4, 2),
            "frames wrap"
        );
        assert_eq!(
            flipbook_rect(3, 0, 0),
            [0.0, 0.0, 1.0, 1.0],
            "grids clamp to 1"
        );
        let r = flipbook_rect(u32::MAX, 1000, 1000);
        assert!(r.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
    }

    #[test]
    fn batch_ranges_are_clipped() {
        let all = [ParticleInstance::default(); 4];
        let b = ParticleBatch {
            first: 2,
            count: 10,
            ..ParticleBatch::default()
        };
        assert_eq!(b.instances(&all).len(), 2);
        let past = ParticleBatch {
            first: 10,
            count: u32::MAX,
            ..ParticleBatch::default()
        };
        assert!(past.instances(&all).is_empty());
        assert_eq!(
            ParticleBatch {
                flipbook: (0, 500),
                ..b
            }
            .grid(),
            (1, MAX_FLIPBOOK_EDGE)
        );
    }

    #[test]
    fn back_to_front_order_is_stable() {
        let mut order = vec![(1.0, 0), (5.0, 1), (f32::NAN, 2), (5.0, 3), (-2.0, 4)];
        sort_back_to_front(&mut order);
        let idx: Vec<u32> = order.iter().map(|o| o.1).collect();
        // NaN sorts as the largest value under total_cmp (first), then 5, 5, 1, -2.
        assert_eq!(idx, vec![2, 1, 3, 0, 4]);
    }

    #[test]
    fn drawable_particles() {
        assert!(is_drawable(&ParticleInstance::default()));
        for bad in [
            ParticleInstance {
                size: 0.0,
                ..ParticleInstance::default()
            },
            ParticleInstance {
                position: Vec3::NAN,
                ..ParticleInstance::default()
            },
            ParticleInstance {
                color: Vec4::splat(f32::INFINITY),
                ..ParticleInstance::default()
            },
        ] {
            assert!(!is_drawable(&bad));
        }
    }
}
