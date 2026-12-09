//! Bodies spawned into each other (a pile dropped into one spot) must come
//! apart within a few steps, without being thrown across the level or pushed
//! through the floor they were spawned on. Rapier's velocity solve alone
//! separates them at its 3 m/s corrective-velocity cap; Ember enables the
//! position pass patched into rapier (`third_party/README.md`) for this.

mod common;

use common::{body_box, step};
use ember_core::glam::{Quat, Vec3};
use ember_core::{BodyType, EntityId, Transform, Velocity, World};
use ember_physics::Physics;

/// `count` unit boxes dropped into a 0.4 m cube resting on a 100 m floor
/// (the plane of `projects/physics_tests`).
fn pile(count: usize) -> (World, Vec<EntityId>) {
    let mut w = World::new();
    body_box(
        &mut w,
        BodyType::Fixed,
        Vec3::new(0.0, -0.5, 0.0),
        Quat::IDENTITY,
        Vec3::new(50.0, 0.5, 50.0),
    );
    let mut seed = 5u32;
    let mut rnd = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as f32 / 16_777_216.0
    };
    let boxes = (0..count)
        .map(|_| {
            let at = Vec3::new(rnd() * 0.4, 0.5 + rnd() * 0.4, rnd() * 0.4);
            body_box(
                &mut w,
                BodyType::Dynamic,
                at,
                Quat::IDENTITY,
                Vec3::splat(0.5),
            )
        })
        .collect();
    (w, boxes)
}

#[test]
fn a_pile_spawned_in_one_spot_separates_in_a_few_steps() {
    let (mut w, boxes) = pile(200);
    let mut p = Physics::default();
    step(&mut p, &mut w, 1);
    let first = p.contact_pair_count();
    assert!(first > 15_000, "{first} pairs touch in the first step");
    step(&mut p, &mut w, 3);
    let after = p.contact_pair_count();
    assert!(
        after * 5 < first,
        "{after} of {first} pairs still touch after 4 steps"
    );
    // Nothing is pushed through the floor or thrown off it. The velocity
    // solve alone throws the fastest box out at ~16 m/s; the position pass
    // adds no velocity (~12.5 m/s).
    for tick in 0..240 {
        step(&mut p, &mut w, 1);
        for &b in &boxes {
            let at = w.get::<Transform>(b).unwrap().translation;
            let speed = w.get::<Velocity>(b).map_or(0.0, |v| v.linear.length());
            assert!(
                at.y > 0.0,
                "tick {tick}: a box fell through the floor: {at}"
            );
            assert!(
                at.x.abs() < 50.0 && at.z.abs() < 50.0,
                "tick {tick}: a box was thrown off the floor: {at}"
            );
            assert!(speed < 14.0, "tick {tick}: a box flies at {speed} m/s");
        }
    }
}

/// The first steps of `projects/physics_tests`' heaviest pile-up: 500
/// cylinders dropped into a 0.2 m cube above a floor, every pair
/// overlapping (~125,000 pairs, each through GJK and EPA). Prints the
/// first three steps; `PILEUP_RUNS` repeats the pile (default 3) and
/// `PILEUP_SHAPE` picks `cylinder` (default), `box`, `capsule` or `sphere`.
///
/// `cargo test --release -p ember-physics --test pileups -- --ignored --nocapture first_steps`
#[test]
#[ignore = "performance measurement; run in release"]
fn first_steps_of_a_pile_up() {
    use ember_core::{Collider, ColliderShape, RigidBody};
    let runs: usize = std::env::var("PILEUP_RUNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    let shape = match std::env::var("PILEUP_SHAPE").as_deref() {
        Ok("box") => ColliderShape::Box {
            half_extents: Vec3::splat(0.5),
        },
        Ok("capsule") => ColliderShape::Capsule {
            half_height: 0.5,
            radius: 0.5,
        },
        Ok("sphere") => ColliderShape::Sphere { radius: 0.5 },
        _ => ColliderShape::Cylinder {
            half_height: 1.0,
            radius: 0.5,
        },
    };
    for run in 0..runs {
        let mut w = World::new();
        body_box(
            &mut w,
            BodyType::Fixed,
            Vec3::new(0.0, -0.5, 0.0),
            Quat::IDENTITY,
            Vec3::new(50.0, 0.5, 50.0),
        );
        let mut seed = 12345u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / 16_777_216.0
        };
        for _ in 0..500 {
            let b = w.spawn();
            let at = Vec3::new(rnd() * 0.2, 7.0 + rnd() * 0.2, rnd() * 0.2);
            w.insert(b, Transform::from_translation(at)).unwrap();
            w.insert(
                b,
                RigidBody {
                    mass: 1.0,
                    ..RigidBody::default()
                },
            )
            .unwrap();
            w.insert(
                b,
                Collider {
                    shape,
                    friction: 1.0,
                    ..Collider::default()
                },
            )
            .unwrap();
        }
        let mut p = Physics::default();
        let mut times = Vec::new();
        for _ in 0..3 {
            let t = std::time::Instant::now();
            step(&mut p, &mut w, 1);
            times.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        eprintln!(
            "run {run}: steps {:.1} / {:.1} / {:.1} ms, {} pairs touching",
            times[0],
            times[1],
            times[2],
            p.contact_pair_count()
        );
    }
}
