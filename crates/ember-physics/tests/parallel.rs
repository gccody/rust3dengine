//! rapier runs its narrow phase and solver in parallel (the `parallel`
//! feature). Simulations must stay deterministic: the same scene stepped on
//! one thread and on several gives bit-identical results.

mod common;

use common::*;
use ember_core::glam::{Quat, Vec3};
use ember_core::{BodyType, Collider, ColliderShape, RigidBody, Transform, Velocity, World};
use ember_physics::Physics;

/// A heap of overlapping boxes, balls and cylinders that explodes outwards
/// onto a floor: many contact pairs, several islands and chaotic motion, so
/// any difference in summation order would show.
fn heap() -> World {
    let mut w = World::new();
    floor(&mut w);
    let mut seed = 7u32;
    let mut rnd = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as f32 / 16_777_216.0
    };
    for i in 0..120 {
        let at = Vec3::new(
            (i % 3) as f32 * 4.0 + rnd() * 0.3,
            2.0 + rnd() * 0.3,
            rnd() * 0.3,
        );
        match i % 3 {
            0 => {
                body_box(
                    &mut w,
                    BodyType::Dynamic,
                    at,
                    Quat::IDENTITY,
                    Vec3::splat(0.4),
                );
            }
            1 => {
                ball(&mut w, at);
            }
            _ => {
                let id = w.spawn();
                w.insert(id, Transform::from_translation(at)).unwrap();
                w.insert(id, RigidBody::default()).unwrap();
                w.insert(
                    id,
                    Collider {
                        shape: ColliderShape::Cylinder {
                            half_height: 0.5,
                            radius: 0.3,
                        },
                        ..Collider::default()
                    },
                )
                .unwrap();
            }
        }
    }
    w
}

/// Every body's pose and velocity, bit for bit.
fn snapshot(w: &World) -> Vec<u32> {
    let mut ids: Vec<_> = w
        .ecs()
        .query::<&ember_core::world::Uid>()
        .iter()
        .map(|u| u.0)
        .collect();
    ids.sort_unstable();
    let mut bits = Vec::new();
    for id in ids {
        if let Some(t) = w.get::<Transform>(id) {
            bits.extend(t.translation.to_array().map(f32::to_bits));
            bits.extend(t.rotation.to_array().map(f32::to_bits));
        }
        if let Some(v) = w.get::<Velocity>(id) {
            bits.extend(v.linear.to_array().map(f32::to_bits));
            bits.extend(v.angular.to_array().map(f32::to_bits));
        }
    }
    bits
}

fn simulate(threads: usize) -> Vec<u32> {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .unwrap();
    pool.install(|| {
        let mut w = heap();
        let mut p = Physics::default();
        step(&mut p, &mut w, 120);
        snapshot(&w)
    })
}

#[test]
fn parallel_steps_match_a_single_thread_bit_for_bit() {
    let one = simulate(1);
    assert!(!one.is_empty());
    for threads in [2, 4] {
        assert!(simulate(threads) == one, "{threads} threads diverged");
    }
}
