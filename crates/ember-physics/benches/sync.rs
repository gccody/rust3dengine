//! What one fixed step costs the engine around rapier: syncing the ECS
//! into the physics world, the step itself and writing poses back, with
//! many bodies (the shape of the physics_tests broadphase benchmark: 20,000
//! floating boxes, each with a child mesh entity).
//!
//! `cargo bench -p ember-physics --bench sync`

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use ember_core::glam::Vec3;
use ember_core::{BodyType, Collider, ColliderShape, RigidBody, Transform, World};
use ember_physics::Physics;

const DT: f32 = 1.0 / 60.0;

/// `n` weightless boxes on a grid, each with a child entity.
fn floating_boxes(n: usize) -> World {
    let mut w = World::new();
    let side = (n as f32).cbrt().ceil() as usize;
    for i in 0..n {
        let (x, y, z) = (i % side, (i / side) % side, i / (side * side));
        let id = w.spawn();
        w.insert(
            id,
            Transform::from_translation(Vec3::new(x as f32, y as f32, z as f32) * 2.0),
        )
        .unwrap();
        w.insert(
            id,
            RigidBody {
                body_type: BodyType::Dynamic,
                gravity_scale: 0.0,
                mass: 1.0,
                ..Default::default()
            },
        )
        .unwrap();
        w.insert(
            id,
            Collider {
                shape: ColliderShape::Box {
                    half_extents: Vec3::splat(0.4),
                },
                ..Default::default()
            },
        )
        .unwrap();
        let child = w.spawn();
        w.insert(child, Transform::default()).unwrap();
        w.set_parent(child, Some(id)).unwrap();
    }
    w.update_global_transforms();
    w
}

fn bench(c: &mut Criterion) {
    let mut w = floating_boxes(20_000);
    let mut p = Physics::new(Vec3::new(0.0, -9.81, 0.0));
    p.sync_from_world(&w);
    p.step(DT);
    p.write_back(&mut w);
    let mut g = c.benchmark_group("20000 bodies");
    g.sample_size(20);
    // What the runtime does before every sync (40,000 entities).
    g.bench_function("global transforms", |b| {
        b.iter(|| w.update_global_transforms())
    });
    g.bench_function("sync", |b| b.iter(|| p.sync_from_world(&w)));
    g.bench_function("step", |b| b.iter(|| p.step(DT)));
    g.bench_function("write back", |b| b.iter(|| p.write_back(&mut w)));
    g.sample_size(10);
    // The first sync after spawning creates every body and collider.
    g.bench_function("add", |b| {
        b.iter_batched_ref(
            || Physics::new(Vec3::ZERO),
            |p| p.sync_from_world(&w),
            BatchSize::PerIteration,
        )
    });
    // Despawning every body.
    let empty = World::new();
    g.bench_function("remove", |b| {
        b.iter_batched_ref(
            || {
                let mut p = Physics::new(Vec3::ZERO);
                p.sync_from_world(&w);
                p
            },
            |p| p.sync_from_world(&empty),
            BatchSize::PerIteration,
        )
    });
    g.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);
