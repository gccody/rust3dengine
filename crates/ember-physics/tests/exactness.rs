//! Regression tests: small script-driven pose and velocity changes.
//!
//! Edits used to be detected by comparing the ECS against the simulated pose
//! with a 1e-4 tolerance; anything smaller was dropped and then overwritten
//! by the write-back, so slow scripted motion never happened.

mod common;

use common::*;
use ember_core::glam::{Quat, Vec3};
use ember_core::{BodyType, Parent, RigidBody, Transform, Velocity, World};
use ember_physics::Physics;

fn kinematic(w: &mut World, at: Vec3) -> ember_core::EntityId {
    body_box(
        w,
        BodyType::KinematicPosition,
        at,
        Quat::IDENTITY,
        Vec3::splat(0.5),
    )
}

#[test]
fn slow_kinematic_translation_is_exact() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let k = kinematic(&mut w, Vec3::ZERO);
    step(&mut p, &mut w, 1);
    for _ in 0..600 {
        w.get_mut::<Transform>(k).unwrap().translation.x += 5e-5;
        step(&mut p, &mut w, 1);
    }
    let x = pos(&w, k).x;
    assert!((x - 0.03).abs() < 1e-5, "x = {x}, expected 0.03");
    let body_x = p.body_pose(k).unwrap().0.x;
    assert!((body_x - 0.03).abs() < 1e-5, "simulated x = {body_x}");
}

#[test]
fn slow_kinematic_rotation_is_exact() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let k = kinematic(&mut w, Vec3::ZERO);
    step(&mut p, &mut w, 1);
    // 0.5 degrees per second for 10 s at 60 Hz.
    let per_step = 0.5f32.to_radians() / 60.0;
    for i in 1..=600 {
        w.get_mut::<Transform>(k).unwrap().rotation = Quat::from_rotation_y(per_step * i as f32);
        step(&mut p, &mut w, 1);
    }
    let q = w.get::<Transform>(k).unwrap().rotation;
    let degrees = 2.0 * q.y.atan2(q.w).to_degrees();
    assert!((degrees - 5.0).abs() < 1e-3, "rotated {degrees} degrees");
    let simulated = p.body_pose(k).unwrap().1;
    assert!(simulated.angle_between(q) < 1e-5);
}

#[test]
fn slow_dynamic_teleports_and_velocities_are_exact() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let b = ball(&mut w, Vec3::ZERO);
    step(&mut p, &mut w, 1);
    for _ in 0..600 {
        w.get_mut::<Transform>(b).unwrap().translation.z += 5e-5;
        step(&mut p, &mut w, 1);
    }
    let z = pos(&w, b).z;
    assert!((z - 0.03).abs() < 1e-5, "z = {z}");

    // A velocity smaller than the old tolerance (and below rapier's sleep
    // threshold, so the body must not be allowed to sleep).
    w.get_mut::<RigidBody>(b).unwrap().can_sleep = false;
    w.insert(
        b,
        Velocity {
            linear: Vec3::new(6e-5, 0.0, 0.0),
            angular: Vec3::ZERO,
        },
    )
    .unwrap();
    step(&mut p, &mut w, 600);
    let x = pos(&w, b).x;
    assert!((x - 6e-4).abs() < 1e-6, "drifted {x} m in 10 s");
}

#[test]
fn slow_motion_of_a_parent_moves_child_bodies() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let parent = w.spawn();
    w.insert(parent, Transform::default()).unwrap();
    let k = kinematic(&mut w, Vec3::new(1.0, 0.0, 0.0));
    w.insert(k, Parent(parent)).unwrap();
    step(&mut p, &mut w, 1);
    for _ in 0..200 {
        w.get_mut::<Transform>(parent).unwrap().translation.y += 5e-5;
        step(&mut p, &mut w, 1);
    }
    let y = p.body_pose(k).unwrap().0.y;
    assert!((y - 0.01).abs() < 1e-5, "child body y = {y}");
    assert!(pos(&w, k).y.abs() < 1e-6, "local pose unchanged");
}

#[test]
fn untouched_stacks_are_never_teleported_and_fall_asleep() {
    let mut w = World::new();
    let mut p = Physics::default();
    floor(&mut w);
    let mut boxes = Vec::new();
    for i in 0..5 {
        boxes.push(body_box(
            &mut w,
            BodyType::Dynamic,
            Vec3::new(0.0, 0.5 + i as f32 * 1.001, 0.0),
            Quat::IDENTITY,
            Vec3::splat(0.5),
        ));
    }
    step(&mut p, &mut w, 600);
    // A teleport wakes its body, so a stack that sleeps was never touched.
    for b in &boxes {
        assert_eq!(p.is_sleeping(*b), Some(true), "box {b} still awake");
    }
    let top = pos(&w, boxes[4]);
    assert!(top.x.abs() < 1e-3 && (top.y - 4.5).abs() < 0.05, "{top}");
}

#[test]
fn deterministic_with_scripted_edits() {
    let run = || {
        let mut w = World::new();
        let mut p = Physics::default();
        floor(&mut w);
        let k = kinematic(&mut w, Vec3::new(0.0, 0.5, 3.0));
        let balls: Vec<_> = (0..8)
            .map(|i| ball(&mut w, Vec3::new(i as f32 * 0.4, 2.0 + i as f32, 0.2)))
            .collect();
        for i in 0..240 {
            w.get_mut::<Transform>(k).unwrap().translation.z -= 0.01 + i as f32 * 1e-6;
            step(&mut p, &mut w, 1);
        }
        balls.iter().map(|b| pos(&w, *b)).collect::<Vec<_>>()
    };
    assert_eq!(run(), run());
}
