//! Walking into triggers never pushes a character: a pressure plate (a
//! thin mesh whose only collider is a tall sensor box on a scaled entity,
//! with or without a kinematic body) and a kinematic body carrying both a
//! sensor and its own trigger. Testers reported being pushed back by a
//! plate's corner; these runs pin that the character walks straight
//! through at its own speed, from the side and across a corner.

mod common;

use common::*;
use ember_core::glam::Vec3;
use ember_core::{
    BodyType, CharacterController, Collider, ColliderShape, EntityId, RigidBody, Transform, World,
};
use ember_physics::Physics;

/// Capsule half height + radius: the centre's height above the ground.
const STAND: f32 = 0.82;

fn character(w: &mut World, at: Vec3) -> EntityId {
    let c = w.spawn_named("Player");
    w.insert(c, Transform::from_translation(at + Vec3::Y * STAND))
        .unwrap();
    w.insert(
        c,
        RigidBody {
            body_type: BodyType::KinematicPosition,
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.insert(
        c,
        Collider {
            shape: ColliderShape::Capsule {
                half_height: 0.5,
                radius: 0.3,
            },
            ..Collider::default()
        },
    )
    .unwrap();
    w.insert(c, CharacterController::default()).unwrap();
    c
}

/// The sandbox's pressure plate: scaled 1.5 × 0.1 × 1.5, a sensor box 5
/// units tall lifted 2 units (0.5 m reaching up from the plate's top).
fn plate(w: &mut World, at: Vec3, body: Option<BodyType>) -> EntityId {
    let p = w.spawn_named("Plate");
    w.insert(
        p,
        Transform {
            translation: at + Vec3::Y * 0.05,
            scale: Vec3::new(1.5, 0.1, 1.5),
            ..Default::default()
        },
    )
    .unwrap();
    if let Some(body_type) = body {
        w.insert(
            p,
            RigidBody {
                body_type,
                ..RigidBody::default()
            },
        )
        .unwrap();
    }
    w.insert(
        p,
        Collider {
            shape: ColliderShape::Box {
                half_extents: Vec3::new(0.5, 2.5, 0.5),
            },
            offset: Vec3::new(0.0, 2.0, 0.0),
            is_sensor: true,
            ..Collider::default()
        },
    )
    .unwrap();
    p
}

/// Walks the character with `wish` for `steps` steps; returns the
/// smallest progress along `wish` made in one step (a push back shows as
/// a negative or stalled step) and the end position.
fn walk_through(p: &mut Physics, w: &mut World, c: EntityId, wish: Vec3, steps: usize) -> f32 {
    let dir = wish.normalize();
    let mut worst = f32::INFINITY;
    for i in 0..steps {
        let before = pos(w, c);
        p.walk_character(w, c, wish, DT).unwrap();
        step(p, w, 1);
        // Skip the start-up (acceleration).
        if i > 30 {
            worst = worst.min((pos(w, c) - before).dot(dir));
        }
    }
    worst
}

#[test]
fn characters_walk_through_trigger_plates_without_being_pushed() {
    for body in [
        None,
        Some(BodyType::KinematicPosition),
        Some(BodyType::KinematicVelocity),
        Some(BodyType::Fixed),
    ] {
        // Head on, and diagonally across the plate's corner.
        for (from, wish) in [
            (Vec3::new(-4.0, 0.0, 0.0), Vec3::new(4.0, 0.0, 0.0)),
            (Vec3::new(-4.0, 0.0, -3.3), Vec3::new(3.0, 0.0, 3.0)),
        ] {
            let mut w = World::new();
            let mut p = Physics::default();
            floor(&mut w);
            let plate = plate(&mut w, Vec3::ZERO, body);
            let c = character(&mut w, from);
            step(&mut p, &mut w, 1);
            let worst = walk_through(&mut p, &mut w, c, wish, 150);
            let end = pos(&w, c);
            let expected = wish.length() * DT * 0.9;
            assert!(
                worst >= expected,
                "{body:?} from {from}: a step made only {worst} m along the walk (end {end})"
            );
            assert!(
                (end.y - STAND).abs() < 0.05,
                "{body:?}: the plate lifted the character to {end}"
            );
            assert!(
                (end - from).dot(wish.normalize()) > 8.0,
                "{body:?}: crossed the plate ({end})"
            );
            assert!(w.contains(plate));
        }
    }
}

#[test]
fn a_moving_kinematic_trigger_passes_through_a_standing_character() {
    let mut w = World::new();
    let mut p = Physics::default();
    floor(&mut w);
    let plate = plate(
        &mut w,
        Vec3::new(-3.0, 0.0, 0.0),
        Some(BodyType::KinematicPosition),
    );
    let c = character(&mut w, Vec3::ZERO);
    step(&mut p, &mut w, 1);
    walk_through(&mut p, &mut w, c, Vec3::X * 1e-3, 5);
    let start = pos(&w, c);
    // The plate slides 6 m along +X through the character.
    for i in 0..120 {
        let mut t = *w.get::<Transform>(plate).unwrap();
        t.translation.x = -3.0 + 6.0 * (i as f32 + 1.0) / 120.0;
        w.insert(plate, t).unwrap();
        p.walk_character(&mut w, c, Vec3::ZERO, DT).unwrap();
        step(&mut p, &mut w, 1);
    }
    let end = pos(&w, c);
    assert!(
        (end - start).length() < 0.02,
        "the trigger moved the character from {start} to {end}"
    );
}
