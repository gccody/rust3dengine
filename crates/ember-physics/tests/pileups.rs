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
