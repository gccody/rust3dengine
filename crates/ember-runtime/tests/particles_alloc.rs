//! Allocation-free steady state of the per-frame particle update (collisions with planes
//! and colliders, sub-emitters, customised module stacks and GPU-simulated emitters
//! included) and extraction
//! (billboards, trails and ribbons, mesh particles, GPU emitters), and of the per-view reflection probe and
//! post-process volume gathering of scenes without either.
//!
//! This test binary installs a counting global allocator, so it lives in its own file: the
//! counter sees every allocation of the process, and only this binary pays for it. The
//! `unsafe` below is the `GlobalAlloc` contract itself (forwarding to the system allocator);
//! nothing else in the engine needs it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use ember_runtime::core::glam::{Mat4, Quat, Vec3};
use ember_runtime::core::particle_modules::ParticleModule;
use ember_runtime::core::{
    CollisionPlane, EmitterShape, EntityId, FloatRange, ParticleBurst, ParticleCollision,
    ParticleCurve, ParticleEmitter, ParticleMesh, ParticleNoise, ParticleTrails, SimulationSpace,
    SubEmitter, SubEmitterTrigger, TrailMode, Transform, World,
};
use ember_runtime::particle_collisions::{ColliderHit, ParticleColliders};
use ember_runtime::particle_meshes::{self, MeshExtraction};
use ember_runtime::particle_trails::{self, TrailExtraction};
use ember_runtime::particles::{self, ParticleExtraction, ParticleSystem};
use ember_runtime::render_effects;

struct Counting;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

#[allow(unsafe_code)]
// SAFETY: every method forwards to the system allocator with the caller's arguments, so the
// `GlobalAlloc` contract is upheld by `System`; the counter is a relaxed atomic.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: same layout contract as the caller's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` was allocated by `System` with `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: `ptr` was allocated by `System` with `layout`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// A wall at x = 0.3 facing -X, standing in for the physics world.
struct Wall;

impl ParticleColliders for Wall {
    fn cast(&self, origin: Vec3, dir: Vec3, max: f32, _layers: u32) -> Option<ColliderHit> {
        if dir.x <= 0.0 || origin.x >= 0.3 {
            return None;
        }
        let distance = (0.3 - origin.x) / dir.x;
        (distance <= max).then(|| ColliderHit {
            point: origin + dir * distance,
            normal: Vec3::NEG_X,
            distance,
        })
    }
}

/// Allocations made by `frames` particle updates plus extractions of a world with `n` looping
/// emitters (continuous rate, repeating bursts, every shape, both spaces, per-particle trails,
/// ribbons, mesh particles, collisions, sub-emitters firing the next emitter, and customised
/// module stacks with every stackable module) moving each frame, after a warm-up long enough
/// for every buffer to reach its final size.
fn allocations(n: usize, frames: usize) -> usize {
    let mut world = World::new();
    let shapes = [
        EmitterShape::Point,
        EmitterShape::Sphere {
            radius: 0.5,
            surface: true,
        },
        EmitterShape::Cone {
            angle: 30.0,
            radius: 0.2,
        },
        EmitterShape::Box {
            half_extents: Vec3::splat(0.5),
        },
    ];
    let curve = |on: bool| {
        if on {
            ParticleCurve::from_keys(&[(0.0, 0.2), (0.3, 1.5), (1.0, 0.5)])
        } else {
            ParticleCurve::default()
        }
    };
    let mut ids = Vec::new();
    for i in 0..n {
        let id = world.spawn_named(format!("Emitter{i}"));
        world.insert(id, Transform::default()).unwrap();
        world
            .insert(
                id,
                ParticleEmitter {
                    rate: 120.0,
                    lifetime: FloatRange { min: 0.5, max: 1.0 },
                    bursts: vec![ParticleBurst {
                        time: 0.0,
                        count: 20,
                        cycles: 0,
                        interval: 0.5,
                    }],
                    shape: shapes[i % shapes.len()],
                    space: if i % 2 == 0 {
                        SimulationSpace::World
                    } else {
                        SimulationSpace::Local
                    },
                    duration: 1.0,
                    seed: i as u64 + 1,
                    trails: ParticleTrails {
                        enabled: i % 3 != 0,
                        mode: if i % 6 == 2 {
                            TrailMode::Ribbon
                        } else {
                            TrailMode::PerParticle
                        },
                        min_distance: 0.02,
                        ..ParticleTrails::default()
                    },
                    mesh: (i % 4 == 3).then(ParticleMesh::default),
                    gravity: Vec3::new(0.0, -9.81, 0.0),
                    // Lifetime curves, the rate curve and turbulence on half the emitters.
                    rate_over_time: curve(i % 2 == 0),
                    speed_over_lifetime: curve(i % 2 == 0),
                    spin_over_lifetime: curve(i % 2 == 1),
                    alpha_over_lifetime: curve(i % 2 == 0),
                    noise: ParticleNoise {
                        strength: if i % 2 == 0 { 2.0 } else { 0.0 },
                        octaves: 4,
                        ..ParticleNoise::default()
                    },
                    collision: ParticleCollision {
                        enabled: i % 2 == 1,
                        planes: vec![CollisionPlane {
                            point: Vec3::new(0.0, -0.2, 0.0),
                            normal: Vec3::Y,
                        }],
                        bounce: 0.6,
                        ..ParticleCollision::default()
                    },
                    ..ParticleEmitter::default()
                },
            )
            .unwrap();
        ids.push(id);
    }
    // Every third emitter fires the next one on deaths and hits.
    for (i, pair) in ids.windows(2).enumerate().filter(|(i, _)| i % 3 == 0) {
        let trigger = if i % 2 == 0 {
            SubEmitterTrigger::Death
        } else {
            SubEmitterTrigger::Collision
        };
        world
            .get_mut::<ParticleEmitter>(pair[0])
            .unwrap()
            .sub_emitters = vec![SubEmitter {
            trigger,
            emitter: pair[1],
            count: 3,
            inherit_velocity: 0.5,
            inherit_color: true,
        }];
    }
    // Customised module stacks on every third emitter (those no sub-emitter links, so the
    // chains keep the population the warm-up reaches): every stackable module, a reordered
    // update stage and a module switched off.
    for &id in ids.iter().skip(2).step_by(3) {
        let mut e = world.get_mut::<ParticleEmitter>(id).unwrap();
        for m in ParticleModule::catalog()
            .into_iter()
            .filter(ParticleModule::is_stackable)
        {
            e.add_module(m).unwrap();
        }
        let stack = e.module_stack();
        let update = |id: &str| stack.iter().position(|s| s.module.info().id == id).unwrap();
        e.move_module(update("speed_limit"), update("gravity"))
            .unwrap();
        e.set_module_enabled(update("color_over_life"), false)
            .unwrap();
        assert!(!e.has_plain_stack());
    }
    // A GPU-simulated emitter per four (slot bookkeeping and the GPU extraction).
    for i in 0..n.div_ceil(4) {
        let id = world.spawn_named(format!("Gpu{i}"));
        world.insert(id, Transform::default()).unwrap();
        world
            .insert(
                id,
                ParticleEmitter {
                    gpu: true,
                    rate: 240.0,
                    lifetime: FloatRange { min: 0.5, max: 1.0 },
                    speed_over_lifetime: curve(true),
                    alpha_over_lifetime: curve(i % 2 == 0),
                    noise: ParticleNoise {
                        strength: 1.0,
                        ..ParticleNoise::default()
                    },
                    seed: 1000 + i as u64,
                    ..ParticleEmitter::default()
                },
            )
            .unwrap();
        ids.push(id);
    }
    world.update_global_transforms();
    let mut system = ParticleSystem::new();
    system.set_gpu(true);
    let mut extraction = ParticleExtraction::default();
    let mut trails = TrailExtraction::default();
    let mut meshes = MeshExtraction::default();
    let transform = |id: EntityId| Mat4::from_translation(Vec3::X * (id.0 % 7) as f32);
    let mut frame = |world: &mut World, t: usize| {
        for &id in &ids {
            if let Some(mut tr) = world.get_mut::<Transform>(id) {
                tr.translation.x = (t as f32 * 0.05).sin();
                tr.rotation = Quat::from_rotation_y(t as f32 * 0.02);
            }
        }
        world.update_global_transforms();
        // Only the particle work is counted (the transform update is not part of it).
        let before = ALLOCATIONS.load(Ordering::Relaxed);
        system.update_with(world, 1.0 / 60.0, 1.0 / 60.0, Some(&Wall));
        particles::extract(world, 0.0, &mut extraction, &transform, &mut |_| None);
        particle_trails::extract(world, &mut trails, &transform, &mut |_| None);
        particle_meshes::extract(world, &mut meshes, &transform);
        let allocated = ALLOCATIONS.load(Ordering::Relaxed) - before;
        let drawn = extraction.instances.len() + meshes.instances.len();
        assert_eq!(extraction.gpu.len(), n.div_ceil(4));
        (allocated, drawn, trails.points.len())
    };
    // Three seconds: every emitter has looped and its pool reached its peak.
    for t in 0..180 {
        frame(&mut world, t);
    }
    let mut total = 0;
    for t in 180..180 + frames {
        let (allocated, drawn, trail_points) = frame(&mut world, t);
        assert!(drawn > n * 50, "{drawn} particles from {n} emitters");
        assert!(
            trail_points > n * 50,
            "{trail_points} trail points from {n} emitters"
        );
        total += allocated;
    }
    total
}

/// Every measurement lives in this one test. The counter is process-wide, and with a second
/// test in the binary the harness's main thread records that test's result (allocating) while
/// this one measures: a stray count that failed CI now and then.
#[test]
fn steady_state_particle_update_does_not_allocate() {
    let few = allocations(4, 120);
    let many = allocations(64, 120);
    eprintln!("allocations over 120 frames: 4 emitters {few}, 64 emitters {many}");
    assert_eq!(few, 0, "4 emitters allocate {few} times in 120 frames");
    assert_eq!(many, 0, "64 emitters allocate {many} times in 120 frames");
    let scan = activation_scan_allocations();
    assert_eq!(
        scan, 0,
        "{scan} allocations in 100 frames of probe and volume gathering"
    );
}

/// Allocations of 100 frames of reflection probe and post-process volume gathering in a scene
/// with inactive entities but neither probes nor volumes. Before the review fixes every view
/// scanned the hierarchy for inactive entities twice per frame (probes and volumes) even in
/// scenes without either; that scan allocates as soon as any entity is inactive.
fn activation_scan_allocations() -> usize {
    let mut world = World::new();
    let parent = world.spawn();
    for _ in 0..8 {
        let child = world.spawn();
        world.set_parent(child, Some(parent)).unwrap();
    }
    world.set_active(parent, false).unwrap();
    world.update_global_transforms();
    assert!(!world.inactive_entities().is_empty());
    let base = ember_runtime::core::lookdev::ColorGradingSettings::default();
    // The first queries warm up the ECS's query caches.
    let _ = render_effects::gather_probes(&world);
    let _ = render_effects::volume_grading(&world, &base, Vec3::ZERO);
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    for _ in 0..100 {
        assert!(render_effects::gather_probes(&world).is_empty());
        assert!(render_effects::volume_grading(&world, &base, Vec3::ZERO).is_none());
    }
    ALLOCATIONS.load(Ordering::Relaxed) - before
}
