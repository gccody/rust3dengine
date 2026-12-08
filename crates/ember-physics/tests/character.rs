//! Kinematic character controller: walking, wall sliding, steps, slopes,
//! moving platforms, falling along walls and input validation.

mod common;

use common::*;
use ember_core::glam::{Quat, Vec3};
use ember_core::{
    BodyType, CharacterController, Collider, ColliderShape, EntityId, RigidBody, Transform,
    Velocity, World,
};
use ember_physics::{Physics, PhysicsError};

/// A capsule character (radius 0.3, total height 1.6) standing on y = 0.
fn character(w: &mut World, at: Vec3, settings: CharacterController) -> EntityId {
    let c = w.spawn_named("Player");
    w.insert(
        c,
        Transform::from_translation(at + Vec3::new(0.0, 0.82, 0.0)),
    )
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
    w.insert(c, settings).unwrap();
    c
}

/// Moves the character with `velocity` (plus gravity) for `steps` steps.
fn walk(p: &mut Physics, w: &mut World, c: EntityId, velocity: Vec3, steps: usize) {
    for _ in 0..steps {
        p.move_character(w, c, velocity + Vec3::new(0.0, -5.0, 0.0), DT)
            .unwrap();
        step(p, w, 1);
    }
}

fn world_with_floor() -> (World, Physics) {
    let mut w = World::new();
    let p = Physics::default();
    floor(&mut w);
    (w, p)
}

#[test]
fn walks_on_flat_ground_and_reports_grounded() {
    let (mut w, mut p) = world_with_floor();
    let c = character(&mut w, Vec3::ZERO, CharacterController::default());
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::new(2.0, 0.0, 0.0), 60);
    let at = pos(&w, c);
    assert!((at.x - 2.0).abs() < 0.05, "walked to {at}");
    assert!((at.y - 0.82).abs() < 0.05, "stays on the floor: {at}");
    assert!(p.is_grounded(c));
    // The body follows the transform.
    let body = p.body_pose(c).unwrap().0;
    assert!(body.distance(at) < 1e-4, "body {body} vs transform {at}");
    // Jumping (no downward motion) leaves the ground.
    p.move_character(&mut w, c, Vec3::new(0.0, 5.0, 0.0), DT)
        .unwrap();
    assert!(!p.is_grounded(c));
}

#[test]
fn slides_along_walls() {
    let (mut w, mut p) = world_with_floor();
    body_box(
        &mut w,
        BodyType::Fixed,
        Vec3::new(2.0, 1.0, 0.0),
        Quat::IDENTITY,
        Vec3::new(0.25, 1.0, 10.0),
    );
    let c = character(&mut w, Vec3::ZERO, CharacterController::default());
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::new(3.0, 0.0, 3.0), 60);
    let at = pos(&w, c);
    assert!(at.x < 2.0 - 0.25 - 0.29, "stopped at the wall: {at}");
    assert!(at.x > 1.3, "reached the wall: {at}");
    assert!(at.z > 2.5, "slid along the wall: {at}");

    // Without sliding the character stops dead.
    let (mut w, mut p) = world_with_floor();
    body_box(
        &mut w,
        BodyType::Fixed,
        Vec3::new(2.0, 1.0, 0.0),
        Quat::IDENTITY,
        Vec3::new(0.25, 1.0, 10.0),
    );
    let c = character(
        &mut w,
        Vec3::ZERO,
        CharacterController {
            slide: false,
            ..CharacterController::default()
        },
    );
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::new(3.0, 0.0, 3.0), 60);
    assert!(pos(&w, c).z < 2.0, "no sliding: {}", pos(&w, c));
}

#[test]
fn climbs_steps_up_to_the_step_height() {
    let run = |step_height: f32, ledge: f32| {
        let (mut w, mut p) = world_with_floor();
        body_box(
            &mut w,
            BodyType::Fixed,
            Vec3::new(3.0, ledge / 2.0, 0.0),
            Quat::IDENTITY,
            Vec3::new(1.5, ledge / 2.0, 3.0),
        );
        let c = character(
            &mut w,
            Vec3::ZERO,
            CharacterController {
                step_height,
                ..CharacterController::default()
            },
        );
        step(&mut p, &mut w, 1);
        walk(&mut p, &mut w, c, Vec3::new(2.0, 0.0, 0.0), 90);
        pos(&w, c)
    };
    let climbed = run(0.3, 0.2);
    assert!(climbed.x > 2.5, "walked onto the step: {climbed}");
    assert!(
        (climbed.y - 1.02).abs() < 0.06,
        "standing on the step: {climbed}"
    );
    let blocked = run(0.0, 0.2);
    assert!(
        blocked.x < 1.5,
        "no stepping without a step height: {blocked}"
    );
    let too_high = run(0.3, 0.5);
    assert!(too_high.x < 1.5, "the 0.5 m ledge is too high: {too_high}");
}

#[test]
fn climbs_gentle_slopes_but_not_steep_ones() {
    let run = |degrees: f32| {
        let (mut w, mut p) = world_with_floor();
        // A long ramp rising towards +X, starting at x = 1.
        let angle = degrees.to_radians();
        let half = Vec3::new(4.0, 0.1, 3.0);
        let centre = Vec3::new(1.0 + half.x * angle.cos(), half.x * angle.sin(), 0.0)
            + Vec3::new(angle.sin(), -angle.cos(), 0.0) * half.y;
        body_box(
            &mut w,
            BodyType::Fixed,
            centre,
            Quat::from_rotation_z(angle),
            half,
        );
        let c = character(
            &mut w,
            Vec3::ZERO,
            CharacterController {
                step_height: 0.0,
                ..CharacterController::default()
            },
        );
        step(&mut p, &mut w, 1);
        walk(&mut p, &mut w, c, Vec3::new(2.0, 0.0, 0.0), 120);
        pos(&w, c)
    };
    let gentle = run(25.0);
    assert!(gentle.y > 1.5, "walked up the 25 degree ramp: {gentle}");
    let steep = run(60.0);
    assert!(steep.y < 1.2, "could not climb the 60 degree ramp: {steep}");
}

#[test]
fn slides_down_steep_slopes_but_rests_on_gentle_ones() {
    let run = |degrees: f32| {
        let mut w = World::new();
        let mut p = Physics::default();
        // A ramp through the origin, high side towards +X.
        body_box(
            &mut w,
            BodyType::Fixed,
            Vec3::ZERO,
            Quat::from_rotation_z(degrees.to_radians()),
            Vec3::new(6.0, 0.1, 3.0),
        );
        let c = character(
            &mut w,
            Vec3::new(0.0, 1.5, 0.0),
            CharacterController::default(),
        );
        step(&mut p, &mut w, 1);
        let mut sliding = false;
        let mut ys = Vec::new();
        for _ in 0..90 {
            let m = p
                .move_character(&mut w, c, Vec3::new(0.0, -5.0, 0.0), DT)
                .unwrap();
            sliding |= m.sliding;
            step(&mut p, &mut w, 1);
            ys.push(pos(&w, c).y);
        }
        (ys[30], ys[89], sliding)
    };
    let (landed, later, sliding) = run(20.0);
    assert!(
        (landed - later).abs() < 0.02,
        "rests on 20 degrees: {landed} -> {later}"
    );
    assert!(!sliding);
    let (landed, later, sliding) = run(60.0);
    assert!(
        later < landed - 0.5,
        "slides down 60 degrees: {landed} -> {later}"
    );
    assert!(sliding);
}

#[test]
fn rides_moving_platforms() {
    let mut w = World::new();
    let mut p = Physics::default();
    let platform = body_box(
        &mut w,
        BodyType::KinematicVelocity,
        Vec3::new(0.0, -0.5, 0.0),
        Quat::IDENTITY,
        Vec3::new(3.0, 0.5, 3.0),
    );
    w.insert(
        platform,
        Velocity {
            linear: Vec3::new(1.0, 0.0, 0.0),
            angular: Vec3::ZERO,
        },
    )
    .unwrap();
    let c = character(&mut w, Vec3::ZERO, CharacterController::default());
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::ZERO, 60);
    assert_eq!(p.character_platform(c), Some(platform));
    let at = pos(&w, c);
    let platform_x = pos(&w, platform).x;
    assert!(
        (at.x - platform_x).abs() < 0.05,
        "carried along: character {at}, platform x {platform_x}"
    );
    assert!(platform_x > 0.9);

    // Riding can be switched off.
    w.get_mut::<CharacterController>(c).unwrap().ride_platforms = false;
    let before = pos(&w, c).x;
    walk(&mut p, &mut w, c, Vec3::ZERO, 30);
    assert!((pos(&w, c).x - before).abs() < 0.01);
}

#[test]
fn pushes_dynamic_bodies() {
    let (mut w, mut p) = world_with_floor();
    let crate_ = body_box(
        &mut w,
        BodyType::Dynamic,
        Vec3::new(1.5, 0.5, 0.0),
        Quat::IDENTITY,
        Vec3::splat(0.5),
    );
    let c = character(&mut w, Vec3::ZERO, CharacterController::default());
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::new(2.0, 0.0, 0.0), 60);
    assert!(
        pos(&w, crate_).x > 1.7,
        "the crate was pushed: {}",
        pos(&w, crate_)
    );
}

#[test]
fn rejects_invalid_moves() {
    let (mut w, mut p) = world_with_floor();
    let c = character(&mut w, Vec3::ZERO, CharacterController::default());
    step(&mut p, &mut w, 1);
    let before = pos(&w, c);
    for v in [
        Vec3::new(f32::NAN, 0.0, 0.0),
        Vec3::new(0.0, f32::INFINITY, 0.0),
    ] {
        assert_eq!(
            p.move_character(&mut w, c, v, DT),
            Err(PhysicsError::NonFinite("character velocity"))
        );
    }
    for dt in [0.0, -1.0, f32::NAN, 5.0] {
        assert!(matches!(
            p.move_character(&mut w, c, Vec3::X, dt),
            Err(PhysicsError::InvalidArgument(_))
        ));
    }
    assert_eq!(pos(&w, c), before, "rejected moves change nothing");

    let plain = ball(&mut w, Vec3::new(5.0, 1.0, 0.0));
    assert_eq!(
        p.move_character(&mut w, plain, Vec3::X, DT),
        Err(PhysicsError::MissingComponent(
            plain,
            "character_controller"
        ))
    );
    let bare = w.spawn();
    w.insert(bare, CharacterController::default()).unwrap();
    assert_eq!(
        p.move_character(&mut w, bare, Vec3::X, DT),
        Err(PhysicsError::MissingComponent(bare, "collider"))
    );
    w.insert(
        c,
        CharacterController {
            up: Vec3::ZERO,
            ..CharacterController::default()
        },
    )
    .unwrap();
    assert!(p.move_character(&mut w, c, Vec3::X, DT).is_err());
    w.insert(
        c,
        CharacterController {
            offset: f32::NAN,
            ..CharacterController::default()
        },
    )
    .unwrap();
    assert!(p.move_character(&mut w, c, Vec3::X, DT).is_err());
    w.despawn(bare).unwrap();
    assert_eq!(
        p.move_character(&mut w, bare, Vec3::X, DT),
        Err(PhysicsError::NoSuchEntity(bare))
    );
}

#[test]
fn several_moves_per_frame_compose_and_respect_layers() {
    let (mut w, mut p) = world_with_floor();
    let wall = body_box(
        &mut w,
        BodyType::Fixed,
        Vec3::new(1.0, 1.0, 0.0),
        Quat::IDENTITY,
        Vec3::new(0.1, 1.0, 5.0),
    );
    let c = character(&mut w, Vec3::ZERO, CharacterController::default());
    step(&mut p, &mut w, 1);
    // Two half moves in one frame equal one full move.
    p.move_character(&mut w, c, Vec3::new(6.0, 0.0, 0.0), DT)
        .unwrap();
    p.move_character(&mut w, c, Vec3::new(6.0, 0.0, 0.0), DT)
        .unwrap();
    assert!((pos(&w, c).x - 0.2).abs() < 1e-3, "{}", pos(&w, c));
    walk(&mut p, &mut w, c, Vec3::new(3.0, 0.0, 0.0), 60);
    assert!(pos(&w, c).x < 0.7, "the wall blocks");
    // Put the wall on a layer the character ignores: it walks through.
    w.get_mut::<Collider>(wall).unwrap().layers = 2;
    w.get_mut::<Collider>(c).unwrap().mask = 1;
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::new(3.0, 0.0, 0.0), 60);
    assert!(
        pos(&w, c).x > 2.0,
        "walked through the ignored wall: {}",
        pos(&w, c)
    );
}

#[test]
fn falls_down_a_corner_between_two_walls() {
    // The corner of two crossing boxes the TPS demo's player jumped into: the
    // capsule touches both, and falling along them must not be blocked.
    let (mut w, mut p) = world_with_floor();
    let x0 = 61.88;
    let z0 = 74.40;
    body_box(
        &mut w,
        BodyType::Fixed,
        Vec3::new(61.6783 - x0, 0.7, 73.5053 - z0),
        Quat::from_xyzw(0.0, 0.342022, 0.0, 0.939692),
        Vec3::new(4.2, 0.7, 0.3),
    );
    body_box(
        &mut w,
        BodyType::Fixed,
        Vec3::new(62.7 - x0, 0.7, 73.746 - z0),
        Quat::from_xyzw(0.0, 0.21644, 0.0, 0.976296),
        Vec3::new(0.5, 0.7, 0.5),
    );
    let c = w.spawn_named("Player");
    w.insert(c, Transform::from_translation(Vec3::new(0.0, 0.57, 0.0)))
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
                radius: 0.5,
            },
            offset: Vec3::new(0.0, 1.0, 0.0),
            ..Collider::default()
        },
    )
    .unwrap();
    w.insert(c, CharacterController::default()).unwrap();
    step(&mut p, &mut w, 1);
    // Pressed into the corner, within the controller's skin of both walls.
    for _ in 0..60 {
        p.move_character(&mut w, c, Vec3::new(0.0, -5.0, 0.0), DT)
            .unwrap();
        step(&mut p, &mut w, 1);
    }
    let at = pos(&w, c);
    assert!(at.y < 0.05, "stuck at {at}");
    assert!(
        at.x.abs() < 0.01 && at.z.abs() < 0.01,
        "fell straight down: {at}"
    );
    assert!(p.is_grounded(c));
}
