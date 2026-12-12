//! Particle trails and ribbons: the recorded paths of particles and their extraction into
//! the renderer's camera-facing strips ([`ember_renderer::trails`]).
//!
//! **Recording.** A per-particle trail is a ring of the particle's past positions. Rings
//! live in one [`TrailPool`] per emitter state, `max_points` samples per slot: a particle
//! takes a slot the first step it lives and gives it back when it dies, so the pool's
//! memory is reused as particles come and go. The pool reserves room for `max_particles`
//! trails when trails are switched on (like the particles themselves), so recording never
//! allocates afterwards (`tests/particles_alloc.rs`). A sample is added when the particle
//! moved `min_distance` from the newest one (a fast particle gets more points, a resting one
//! none) and samples older than the trail's `lifetime` are dropped from the tail. The pool
//! is capped at [`MAX_POOL_SAMPLES`]: particles beyond it simply have no trail, so a hostile
//! `max_particles × max_points` cannot exhaust memory.
//!
//! **Ribbons** need no history: the strip runs through the live particles themselves,
//! newest to oldest (the particle list keeps spawn order).
//!
//! **Extraction** writes one strip per trail (the particle's current position first, then
//! its samples newest to oldest) with the width, colour and texture coordinate of each
//! point, in world space (local-space emitters are transformed by the drawn matrix like
//! their billboards). Its buffers are reserved for the most points the emitters can have
//! and the frame is capped at the renderer's [`MAX_TRAIL_POINTS_PER_FRAME`], so it does
//! not allocate in a steady state either.

use ember_core::glam::{Mat4, Vec3, Vec4};
use ember_core::particle_modules::LifeView;
use ember_core::particles::{
    ParticleBlend, ParticleEmitter, ParticleTrails, SimulationSpace, TrailMode, TrailTextureMode,
};
use ember_core::{EntityId, World, world::Uid};
use ember_renderer::trails::MAX_TRAIL_POINTS_PER_FRAME;
use ember_renderer::{ParticleBlendMode, TextureHandle, TrailBatch, TrailPoint, TrailStrip};

use crate::particles::{Particle, ParticleState};

/// The slot index of a particle without a trail.
pub const NO_TRAIL: u32 = u32::MAX;
/// Most trail samples one emitter keeps (all its trails together).
pub const MAX_POOL_SAMPLES: usize = 1 << 20;

/// One recorded point of a trail.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TrailSample {
    /// Where the particle was (in the particles' space).
    pub position: Vec3,
    /// The particle's age when it was there (s).
    pub age: f32,
}

/// Ring buffers of every trail of one emitter (see the module docs).
#[derive(Clone, Debug, Default)]
pub struct TrailPool {
    /// Samples per slot.
    stride: usize,
    samples: Vec<TrailSample>,
    /// Index (within the slot) of the newest sample, per slot.
    heads: Vec<u16>,
    /// Samples in use, per slot.
    lens: Vec<u16>,
    /// Slots not owned by a particle.
    free: Vec<u32>,
}

impl TrailPool {
    /// Samples per slot.
    #[must_use]
    pub fn stride(&self) -> usize {
        self.stride
    }

    /// Slots ever created (owned or free).
    #[must_use]
    pub fn slots(&self) -> usize {
        self.heads.len()
    }

    /// Forgets every trail and switches to `stride` samples per slot; the memory is kept.
    pub fn reset(&mut self, stride: usize) {
        self.stride = stride.clamp(1, u16::MAX as usize);
        self.samples.clear();
        self.heads.clear();
        self.lens.clear();
        self.free.clear();
    }

    /// Makes room for `slots` trails (as far as [`MAX_POOL_SAMPLES`] allows) so acquiring
    /// them does not allocate. A no-op once the room exists.
    pub fn reserve(&mut self, slots: usize) {
        if self.stride == 0 {
            return;
        }
        let slots = slots.min(MAX_POOL_SAMPLES / self.stride);
        let samples = slots * self.stride;
        self.samples
            .reserve(samples.saturating_sub(self.samples.len()));
        self.heads.reserve(slots.saturating_sub(self.heads.len()));
        self.lens.reserve(slots.saturating_sub(self.lens.len()));
        self.free.reserve(slots.saturating_sub(self.free.len()));
    }

    /// A slot for a new trail, or [`NO_TRAIL`] when the pool is full or unconfigured.
    pub fn acquire(&mut self) -> u32 {
        if let Some(slot) = self.free.pop() {
            self.lens[slot as usize] = 0;
            return slot;
        }
        if self.stride == 0 || self.samples.len() + self.stride > MAX_POOL_SAMPLES {
            return NO_TRAIL;
        }
        let slot = self.heads.len() as u32;
        self.samples
            .resize(self.samples.len() + self.stride, TrailSample::default());
        self.heads.push(0);
        self.lens.push(0);
        slot
    }

    /// Returns a dead particle's slot.
    pub fn release(&mut self, slot: u32) {
        if let Some(len) = self.lens.get_mut(slot as usize) {
            *len = 0;
            self.free.push(slot);
        }
    }

    /// Records `sample` as the newest point of `slot` when it is at least `min_distance`
    /// from the current newest one (the first sample always counts). A full ring drops its
    /// oldest sample.
    pub fn record(&mut self, slot: u32, sample: TrailSample, min_distance: f32) {
        let s = slot as usize;
        if s >= self.heads.len() || !sample.position.is_finite() {
            return;
        }
        let base = s * self.stride;
        let len = self.lens[s] as usize;
        if len > 0 {
            let newest = self.samples[base + self.heads[s] as usize];
            if newest.position.distance_squared(sample.position) < min_distance * min_distance {
                return;
            }
        }
        let head = if len == 0 {
            0
        } else {
            (self.heads[s] as usize + 1) % self.stride
        };
        self.samples[base + head] = sample;
        self.heads[s] = head as u16;
        self.lens[s] = (len + 1).min(self.stride) as u16;
    }

    /// Drops the samples of `slot` recorded before `oldest_age`.
    pub fn expire(&mut self, slot: u32, oldest_age: f32) {
        let s = slot as usize;
        if s >= self.heads.len() {
            return;
        }
        let base = s * self.stride;
        while self.lens[s] > 0 {
            let len = self.lens[s] as usize;
            let tail = (self.heads[s] as usize + self.stride + 1 - len) % self.stride;
            if self.samples[base + tail].age >= oldest_age {
                break;
            }
            self.lens[s] -= 1;
        }
    }

    /// The samples of `slot`, newest first.
    pub fn newest_first(&self, slot: u32) -> impl Iterator<Item = &TrailSample> + '_ {
        let s = slot as usize;
        let (len, head, base) = match self.heads.get(s) {
            Some(&head) => (self.lens[s] as usize, head as usize, s * self.stride),
            None => (0, 0, 0),
        };
        let stride = self.stride.max(1);
        (0..len).map(move |k| &self.samples[base + (head + stride - k) % stride])
    }
}

/// Records this step's trail points of `particles` (after they moved). Trails that are off
/// or in ribbon mode release their slots; a changed `max_points` starts every trail over.
/// `max_particles` is the emitter's cap (the pool reserves a trail for each).
pub(crate) fn update(
    pool: &mut TrailPool,
    particles: &mut [Particle],
    trails: &ParticleTrails,
    active: bool,
    max_particles: u32,
) {
    if !active || !trails.enabled || trails.mode == TrailMode::Ribbon {
        if pool.slots() > 0 {
            pool.reset(pool.stride());
            for p in particles.iter_mut() {
                p.trail = NO_TRAIL;
            }
        }
        return;
    }
    let stride = trails.max_points_clamped() as usize;
    if pool.stride() != stride {
        pool.reset(stride);
        for p in particles.iter_mut() {
            p.trail = NO_TRAIL;
        }
    }
    pool.reserve(max_particles as usize);
    let min_distance = trails.min_distance_clamped();
    let lifetime = trails.lifetime_clamped();
    for p in particles.iter_mut() {
        if p.trail == NO_TRAIL {
            p.trail = pool.acquire();
        }
        pool.record(
            p.trail,
            TrailSample {
                position: p.position,
                age: p.age,
            },
            min_distance,
        );
        pool.expire(p.trail, p.age - lifetime);
    }
}

/// Reusable buffers for [`extract`].
#[derive(Debug, Default)]
pub struct TrailExtraction {
    ids: Vec<EntityId>,
    /// When set, only these emitters' trails are drawn (the editor's local view, see
    /// [`crate::render::SceneRenderer::set_isolation`]).
    pub only: Option<std::sync::Arc<ember_core::IdSet>>,
    /// This frame's trail batches (one per emitter).
    pub batches: Vec<TrailBatch>,
    /// This frame's strips.
    pub strips: Vec<TrailStrip>,
    /// This frame's trail points.
    pub points: Vec<TrailPoint>,
}

/// The current colour and size of a particle (as its billboard would be drawn).
fn particle_look(e: &ParticleEmitter, life: &LifeView<'_>, p: &Particle) -> (Vec4, f32) {
    let t = p.t();
    let i = e.intensity_clamped();
    (
        p.color * life.color(t) * Vec4::new(i, i, i, 1.0),
        p.size * life.size(t),
    )
}

/// Appends one trail point at `x` along the trail.
#[allow(clippy::too_many_arguments)]
fn push_point(
    out: &mut Vec<TrailPoint>,
    cfg: &ParticleTrails,
    local: Option<Mat4>,
    position: Vec3,
    x: f32,
    distance: f32,
    look: (Vec4, f32),
) {
    let x = x.clamp(0.0, 1.0);
    let width = cfg.width_clamped()
        * cfg.width_over_trail.evaluate(x).max(0.0)
        * if cfg.inherit_size { look.1 } else { 1.0 };
    let base = if cfg.inherit_color { look.0 } else { Vec4::ONE };
    let u = match cfg.texture_mode {
        TrailTextureMode::Stretch => x,
        TrailTextureMode::Tile => distance / cfg.tile_length_clamped(),
    };
    out.push(TrailPoint {
        position: local.map_or(position, |m| m.transform_point3(position)),
        width,
        color: base * cfg.color_over_trail.evaluate(x),
        u,
    });
}

/// Collects the trails of every active emitter of `world` with trails on (ascending entity
/// id). `transform_of` gives an entity's drawn world matrix; `texture` resolves a texture
/// path.
pub fn extract(
    world: &World,
    out: &mut TrailExtraction,
    transform_of: &dyn Fn(EntityId) -> Mat4,
    texture: &mut dyn FnMut(&str) -> Option<TextureHandle>,
) {
    out.batches.clear();
    out.strips.clear();
    out.points.clear();
    out.ids.clear();
    out.ids.extend(
        world
            .ecs()
            .query::<(&Uid, &ParticleEmitter, &ParticleState)>()
            .iter()
            .filter(|(_, e, s)| e.trails_active() && !s.particles().is_empty())
            .map(|(u, _, _)| u.0),
    );
    out.ids.sort_unstable();
    // Room for the most points and strips these emitters can produce (bounded by the
    // frame budget), so a new peak of live particles does not reallocate.
    let (mut points, mut strips) = (0usize, 0usize);
    for &id in &out.ids {
        if let Some(e) = world.get::<ParticleEmitter>(id) {
            let max = e.max_particles_clamped() as usize;
            let (p, s) = match e.trails.mode {
                TrailMode::PerParticle => (max * (e.trails.max_points_clamped() as usize + 1), max),
                TrailMode::Ribbon => (max, 1),
            };
            points = points.saturating_add(p);
            strips = strips.saturating_add(s);
        }
    }
    let points = points.min(MAX_TRAIL_POINTS_PER_FRAME);
    out.points.reserve(points);
    out.strips.reserve(strips.min(points / 2));
    for &id in &out.ids {
        if !world.is_active(id) || out.only.as_ref().is_some_and(|only| !only.contains(&id)) {
            continue;
        }
        let (Some(e), Some(state)) = (
            world.get::<ParticleEmitter>(id),
            world.get::<ParticleState>(id),
        ) else {
            continue;
        };
        let cfg = &e.trails;
        let life = e.life_view();
        let local = (e.space == SimulationSpace::Local).then(|| transform_of(id));
        let first_strip = out.strips.len() as u32;
        let particles = state.particles();
        match cfg.mode {
            TrailMode::PerParticle => {
                let lifetime = cfg.lifetime_clamped();
                let pool = state.trail_pool();
                let longest = pool.stride() + 1;
                for p in particles {
                    if out.points.len() + longest > MAX_TRAIL_POINTS_PER_FRAME {
                        break;
                    }
                    if p.trail == NO_TRAIL {
                        continue;
                    }
                    let first = out.points.len() as u32;
                    let look = particle_look(&e, &life, p);
                    push_point(&mut out.points, cfg, local, p.position, 0.0, 0.0, look);
                    let mut prev = p.position;
                    let mut distance = 0.0;
                    for s in pool.newest_first(p.trail) {
                        distance += prev.distance(s.position);
                        prev = s.position;
                        let x = (p.age - s.age) / lifetime;
                        push_point(&mut out.points, cfg, local, s.position, x, distance, look);
                    }
                    let count = out.points.len() as u32 - first;
                    if count >= 2 {
                        out.strips.push(TrailStrip { first, count });
                    } else {
                        out.points.truncate(first as usize);
                    }
                }
            }
            TrailMode::Ribbon => {
                let first = out.points.len() as u32;
                let n = particles
                    .len()
                    .min(MAX_TRAIL_POINTS_PER_FRAME.saturating_sub(out.points.len()));
                let mut prev: Option<Vec3> = None;
                let mut distance = 0.0;
                for (k, p) in particles.iter().rev().take(n).enumerate() {
                    if let Some(q) = prev {
                        distance += q.distance(p.position);
                    }
                    prev = Some(p.position);
                    let x = if n > 1 {
                        k as f32 / (n - 1) as f32
                    } else {
                        0.0
                    };
                    let look = particle_look(&e, &life, p);
                    push_point(&mut out.points, cfg, local, p.position, x, distance, look);
                }
                let count = out.points.len() as u32 - first;
                if count >= 2 {
                    out.strips.push(TrailStrip { first, count });
                } else {
                    out.points.truncate(first as usize);
                }
            }
        }
        let count = out.strips.len() as u32 - first_strip;
        if count == 0 {
            continue;
        }
        out.batches.push(TrailBatch {
            texture: cfg.texture.as_deref().and_then(&mut *texture),
            blend: match e.blend {
                ParticleBlend::Additive => ParticleBlendMode::Additive,
                ParticleBlend::Alpha => ParticleBlendMode::Alpha,
            },
            first: first_strip,
            count,
            soft_distance: e.soft_distance_clamped(),
            lit: e.lit_clamped(),
        });
    }
}

#[cfg(test)]
mod tests {

    use ember_core::particles::{
        EmitterShape, FloatRange, MAX_TRAIL_POINTS, ParticleCurve, ParticleGradient,
    };
    use ember_core::{Inactive, Transform, World};

    use super::*;
    use crate::particles::ParticleSystem;

    /// A world with one emitter shooting particles along +X at 2 m/s.
    fn world_with(trails: ParticleTrails) -> (World, EntityId) {
        let mut w = World::new();
        let id = w.spawn_named("Sparks");
        w.insert(id, Transform::default()).unwrap();
        w.insert(
            id,
            ParticleEmitter {
                rate: 4.0,
                lifetime: FloatRange::constant(2.0),
                speed: FloatRange::constant(2.0),
                shape: EmitterShape::Cone {
                    angle: 0.0,
                    radius: 0.0,
                },
                gravity: Vec3::ZERO,
                drag: 0.0,
                trails,
                ..ParticleEmitter::default()
            },
        )
        .unwrap();
        // The cone points up its entity's +Y.
        w.update_global_transforms();
        (w, id)
    }

    fn run(w: &mut World, frames: u32) {
        let mut sys = ParticleSystem::new();
        for _ in 0..frames {
            sys.update(w, 1.0 / 30.0, 1.0 / 30.0);
        }
    }

    fn trails() -> ParticleTrails {
        ParticleTrails {
            enabled: true,
            min_distance: 0.05,
            lifetime: 0.5,
            width: 0.2,
            ..ParticleTrails::default()
        }
    }

    #[test]
    fn particles_leave_trails_that_fade_from_head_to_tail() {
        let (mut w, id) = world_with(trails());
        run(&mut w, 30);
        let mut out = TrailExtraction::default();
        extract(&w, &mut out, &|_| Mat4::IDENTITY, &mut |_| None);
        assert_eq!(out.batches.len(), 1);
        let batch = out.batches[0];
        let live = w.get::<ParticleState>(id).unwrap().particles().len();
        assert!(
            batch.count as usize >= live - 1,
            "{} strips, {live} particles",
            batch.count
        );
        // The oldest particle (first in the list) has the longest trail.
        let strip = out.strips[batch.first as usize];
        assert!(strip.count >= 3, "{strip:?}");
        let pts = strip.points(&out.points);
        // Head at the particle, tail behind it (lower: the particles rise), all within
        // the trail's half second of travel at 2 m/s.
        assert!(pts[0].position.y > pts[pts.len() - 1].position.y);
        assert!(pts[0].position.y - pts[pts.len() - 1].position.y <= 1.0 + 0.1);
        assert!(pts.len() <= 17, "at most max_points + the head");
        assert!(
            pts[0].color.w > pts[pts.len() - 1].color.w,
            "the default gradient fades out"
        );
        assert!((pts[0].width - 0.2).abs() < 1e-5);
        assert_eq!(pts[0].u, 0.0);
    }

    #[test]
    fn ribbons_connect_the_live_particles_newest_first() {
        let (mut w, id) = world_with(ParticleTrails {
            mode: TrailMode::Ribbon,
            texture_mode: TrailTextureMode::Tile,
            tile_length: 0.5,
            ..trails()
        });
        run(&mut w, 30);
        let mut out = TrailExtraction::default();
        extract(&w, &mut out, &|_| Mat4::IDENTITY, &mut |_| None);
        let state = w.get::<ParticleState>(id).unwrap();
        assert_eq!(state.trail_pool().slots(), 0, "ribbons record no history");
        assert_eq!(out.strips.len(), 1);
        let pts = out.strips[0].points(&out.points);
        assert_eq!(pts.len(), state.particles().len());
        assert!(
            pts[0].position.y < pts[1].position.y,
            "the newest particle first"
        );
        // Tiled texture coordinates count metres over the tile length.
        let d = pts[0].position.distance(pts[1].position);
        assert!((pts[1].u - d / 0.5).abs() < 1e-4);
    }

    #[test]
    fn inactive_or_disabled_emitters_draw_no_trails_and_settings_are_sanitised() {
        let (mut w, id) = world_with(trails());
        run(&mut w, 10);
        w.insert(id, Inactive {}).unwrap();
        let mut out = TrailExtraction::default();
        extract(&w, &mut out, &|_| Mat4::IDENTITY, &mut |_| None);
        assert!(out.batches.is_empty() && out.points.is_empty());
        w.remove::<Inactive>(id);

        // Hostile settings: NaN widths and spacing, no curve keys, huge point counts.
        w.get_mut::<ParticleEmitter>(id).unwrap().trails = ParticleTrails {
            enabled: true,
            max_points: u32::MAX,
            min_distance: f32::NAN,
            lifetime: f32::INFINITY,
            width: f32::NAN,
            width_over_trail: ParticleCurve::from_keys(&[]),
            color_over_trail: ParticleGradient::from_keys(&[]),
            ..ParticleTrails::default()
        };
        run(&mut w, 10);
        extract(&w, &mut out, &|_| Mat4::IDENTITY, &mut |_| None);
        assert!(out.points.iter().all(TrailPoint::is_drawable));
        let state = w.get::<ParticleState>(id).unwrap();
        assert_eq!(state.trail_pool().stride(), MAX_TRAIL_POINTS as usize);

        // Switching trails off releases the history.
        drop(state);
        w.get_mut::<ParticleEmitter>(id).unwrap().trails.enabled = false;
        run(&mut w, 1);
        assert_eq!(w.get::<ParticleState>(id).unwrap().trail_pool().slots(), 0);
        extract(&w, &mut out, &|_| Mat4::IDENTITY, &mut |_| None);
        assert!(out.batches.is_empty());
    }

    fn sample(x: f32, age: f32) -> TrailSample {
        TrailSample {
            position: Vec3::new(x, 0.0, 0.0),
            age,
        }
    }

    #[test]
    fn rings_record_by_distance_and_drop_the_oldest() {
        let mut pool = TrailPool::default();
        assert_eq!(pool.acquire(), NO_TRAIL, "no stride yet");
        pool.reset(3);
        let a = pool.acquire();
        let b = pool.acquire();
        assert_eq!((a, b), (0, 1));
        pool.record(a, sample(0.0, 0.0), 0.5);
        pool.record(a, sample(0.2, 0.1), 0.5); // too close
        pool.record(a, sample(1.0, 0.2), 0.5);
        pool.record(a, sample(2.0, 0.3), 0.5);
        pool.record(a, sample(3.0, 0.4), 0.5); // the ring is full: 0.0 drops
        let xs: Vec<f32> = pool.newest_first(a).map(|s| s.position.x).collect();
        assert_eq!(xs, vec![3.0, 2.0, 1.0]);
        assert_eq!(pool.newest_first(b).count(), 0, "slots are separate");
        pool.expire(a, 0.25);
        let xs: Vec<f32> = pool.newest_first(a).map(|s| s.position.x).collect();
        assert_eq!(xs, vec![3.0, 2.0]);
        // Released slots are reused empty.
        pool.release(a);
        assert_eq!(pool.acquire(), a);
        assert_eq!(pool.newest_first(a).count(), 0);
        // Garbage is ignored.
        pool.record(a, sample(f32::NAN, 0.0), 0.0);
        pool.record(99, sample(0.0, 0.0), 0.0);
        pool.expire(99, 0.0);
        pool.release(99);
        assert_eq!(pool.newest_first(a).count(), 0);
        assert_eq!(pool.newest_first(99).count(), 0);
    }

    #[test]
    fn the_pool_is_bounded() {
        let mut pool = TrailPool::default();
        pool.reset(64);
        let mut slots = 0;
        while pool.acquire() != NO_TRAIL {
            slots += 1;
            assert!(slots <= MAX_POOL_SAMPLES / 64);
        }
        assert_eq!(slots, MAX_POOL_SAMPLES / 64);
    }
}
