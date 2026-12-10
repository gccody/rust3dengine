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

/// Balls dropped into `piles` cubes of side `size`, `per_pile` each, far enough apart to
/// stay separate islands.
fn piles(piles: usize, per_pile: usize, size: f32) -> World {
    let mut w = World::new();
    floor(&mut w);
    let mut seed = 11u32;
    let mut rnd = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as f32 / 16_777_216.0
    };
    for pile in 0..piles {
        let corner = Vec3::new((pile % 4) as f32 * 12.0, 1.0, (pile / 4) as f32 * 12.0);
        for _ in 0..per_pile {
            ball(
                &mut w,
                corner + Vec3::new(rnd() * size, rnd() * size, rnd() * size),
            );
        }
    }
    w
}

fn simulate_piles(threads: usize, scene: fn() -> World) -> Vec<u32> {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .unwrap();
    pool.install(|| {
        let mut w = scene();
        let mut p = Physics::default();
        step(&mut p, &mut w, 30);
        snapshot(&w)
    })
}

/// One dense pile: 1000 balls dropped into a 3 m cube, so every ball starts touching about
/// 150 others at once. This is what Ember's rapier patches (`third_party/README.md`) are
/// for: tens of thousands of new pairs in one step (batched registration), bodies with more
/// than 128 contacts (the overflow colour, coloured into runs big enough to become extra
/// parallel solver stages) and a flood of begin-touch transitions from every worker.
#[test]
fn dense_piles_match_a_single_thread_bit_for_bit() {
    let scene = || piles(1, 1000, 3.0);
    let one = simulate_piles(1, scene);
    assert!(one.iter().all(|b| f32::from_bits(*b).is_finite()));
    for threads in [2, 4, 8] {
        assert!(
            simulate_piles(threads, scene) == one,
            "{threads} threads diverged"
        );
    }
}

/// Eight separate piles: many colours over independent islands, which the solver solves
/// island by island on several workers (rapier's island units, see `third_party/README.md`)
/// but colour by colour on one. Both must give the same bits.
#[test]
fn separate_piles_match_a_single_thread_bit_for_bit() {
    let scene = || piles(8, 150, 2.0);
    let one = simulate_piles(1, scene);
    assert!(one.iter().all(|b| f32::from_bits(*b).is_finite()));
    for threads in [2, 4, 8] {
        assert!(
            simulate_piles(threads, scene) == one,
            "{threads} threads diverged"
        );
    }
}

/// Balls falling side by side, never touching: every step moves every leaf of the
/// broad-phase tree, so every step optimises it, and the step itself stays serial (no
/// contacts to solve, too few pairs to hand out).
fn falling_balls() -> World {
    let mut w = World::new();
    for i in 0..12 {
        ball(&mut w, Vec3::new(i as f32 * 3.0, 10.0, 0.0));
    }
    w
}

/// A step hands its broad-phase tree optimisation to the pool and joins it before the tree
/// is used again. With every other worker busy the task never leaves the stepping worker's
/// own queue, so the join must run it rather than wait: waiting hung `projects/truck_town`
/// on an Apple M1, whose idle workers had gone to sleep with the task still queued.
#[test]
fn steps_finish_while_every_other_worker_is_busy() {
    use std::sync::mpsc;
    use std::time::Duration;

    let fall = |pool: &rayon::ThreadPool| {
        pool.install(|| {
            let mut w = falling_balls();
            let mut p = Physics::default();
            step(&mut p, &mut w, 60);
            snapshot(&w)
        })
    };
    let pool = |threads| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
    };
    let alone = fall(&pool(1));

    let two = pool(2);
    // Occupy one worker until the steps are done.
    let (busy_tx, busy_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    two.spawn(move || {
        busy_tx.send(()).unwrap();
        let _ = release_rx.recv();
    });
    busy_rx.recv().unwrap();
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::scope(|s| {
        s.spawn(|| {
            let _ = done_tx.send(fall(&two));
        });
        // A deadline, not a synchronisation: a regression hangs the steps for good.
        let bits = done_rx.recv_timeout(Duration::from_secs(120));
        release_tx.send(()).unwrap();
        assert!(
            bits.expect("the steps finish with the other worker busy") == alone,
            "same results as on one thread"
        );
    });
}
