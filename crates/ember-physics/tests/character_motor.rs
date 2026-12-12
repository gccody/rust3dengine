//! The character motor (`Physics::walk_character`): stairs of 0.2 m steps,
//! 35° ramps up and down, jump height, coyote time, jump buffering,
//! acceleration, ceilings, fall speed, platform riding and momentum, and
//! input validation.

mod common;

use common::*;
use ember_core::glam::{Quat, Vec3};
use ember_core::{
    BodyType, CharacterController, Collider, ColliderShape, EntityId, RigidBody, Transform,
    Velocity, World,
};
use ember_physics::{ContactEvent, Physics, PhysicsError};

/// Capsule half height + radius: the centre's height above the ground.
const STAND: f32 = 0.82;

/// A capsule character (radius 0.3, 1.6 m tall) standing on `at`.
fn character(w: &mut World, at: Vec3, settings: CharacterController) -> EntityId {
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
    w.insert(c, settings).unwrap();
    c
}

/// Walks with `wish` for `steps` fixed steps; returns the highest centre
/// height reached.
fn walk(p: &mut Physics, w: &mut World, c: EntityId, wish: Vec3, steps: usize) -> f32 {
    let mut peak = f32::MIN;
    for _ in 0..steps {
        p.walk_character(w, c, wish, DT).unwrap();
        step(p, w, 1);
        peak = peak.max(pos(w, c).y);
    }
    peak
}

fn world_with_floor() -> (World, Physics) {
    let mut w = World::new();
    let p = Physics::default();
    floor(&mut w);
    (w, p)
}

fn fixed_box(w: &mut World, centre: Vec3, half: Vec3) -> EntityId {
    body_box(w, BodyType::Fixed, centre, Quat::IDENTITY, half)
}

/// A staircase rising towards +X from x = `start`: `count` steps of `rise`
/// by `run`, then a landing.
fn stairs(w: &mut World, start: f32, count: usize, rise: f32, run: f32) -> f32 {
    for i in 0..count {
        let h = rise * (i + 1) as f32;
        fixed_box(
            w,
            Vec3::new(start + run * (i as f32 + 0.5), h / 2.0, 0.0),
            Vec3::new(run / 2.0, h / 2.0, 2.0),
        );
    }
    let top = rise * count as f32;
    let landing_start = start + run * count as f32;
    fixed_box(
        w,
        Vec3::new(landing_start + 4.0, top / 2.0, 0.0),
        Vec3::new(4.0, top / 2.0, 2.0),
    );
    top
}

/// A ramp rising towards +X at `degrees`, its foot at x = `start`; returns
/// the height of its top.
fn ramp(w: &mut World, start: f32, degrees: f32, length: f32) -> f32 {
    let angle = degrees.to_radians();
    let half = Vec3::new(length / 2.0, 0.1, 2.0);
    let centre = Vec3::new(start + half.x * angle.cos(), half.x * angle.sin(), 0.0)
        + Vec3::new(angle.sin(), -angle.cos(), 0.0) * half.y;
    body_box(
        w,
        BodyType::Fixed,
        centre,
        Quat::from_rotation_z(angle),
        half,
    );
    length * angle.sin()
}

#[test]
fn runs_up_a_staircase_of_20_cm_steps() {
    for speed in [2.0, 5.0, 8.0] {
        let (mut w, mut p) = world_with_floor();
        let top = stairs(&mut w, 1.0, 6, 0.2, 0.3);
        let c = character(&mut w, Vec3::ZERO, CharacterController::default());
        step(&mut p, &mut w, 1);
        for _ in 0..600 {
            if pos(&w, c).x > 4.5 {
                break;
            }
            walk(&mut p, &mut w, c, Vec3::new(speed, 0.0, 0.0), 1);
        }
        walk(&mut p, &mut w, c, Vec3::ZERO, 30);
        let at = pos(&w, c);
        assert!(at.x > 4.5, "reached the landing at {speed} m/s: {at}");
        assert!(
            (at.y - (top + STAND)).abs() < 0.08,
            "standing on the 1.2 m landing at {speed} m/s: {at}"
        );
        assert!(p.is_grounded(c));
    }
}

#[test]
fn walks_down_stairs_without_leaving_the_ground() {
    let (mut w, mut p) = world_with_floor();
    let top = stairs(&mut w, -1.8, 6, 0.2, 0.3);
    // Start on the landing, facing down the stairs (towards -X).
    let c = character(
        &mut w,
        Vec3::new(1.0, top, 0.0),
        CharacterController::default(),
    );
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::ZERO, 10);
    let mut airborne = 0;
    for _ in 0..150 {
        p.walk_character(&mut w, c, Vec3::new(-3.0, 0.0, 0.0), DT)
            .unwrap();
        step(&mut p, &mut w, 1);
        if !p.is_grounded(c) {
            airborne += 1;
        }
    }
    let at = pos(&w, c);
    assert!(at.x < -3.0, "walked down: {at}");
    assert!((at.y - STAND).abs() < 0.05, "on the floor: {at}");
    assert!(
        airborne <= 3,
        "ground snapping keeps the character on the steps ({airborne} airborne steps)"
    );
}

#[test]
fn walks_up_and_down_a_35_degree_ramp() {
    let (mut w, mut p) = world_with_floor();
    let top = ramp(&mut w, 1.0, 35.0, 4.0);
    // A plateau at the top of the ramp.
    let ramp_end = 1.0 + 4.0 * 35f32.to_radians().cos();
    fixed_box(
        &mut w,
        Vec3::new(ramp_end + 2.0, top / 2.0, 0.0),
        Vec3::new(2.0, top / 2.0, 2.0),
    );
    let c = character(&mut w, Vec3::ZERO, CharacterController::default());
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::new(4.0, 0.0, 0.0), 150);
    let at = pos(&w, c);
    assert!(at.x > ramp_end, "walked up the 35 degree ramp: {at}");
    assert!((at.y - (top + STAND)).abs() < 0.1, "on the plateau: {at}");

    // And back down, staying on the slope.
    let mut airborne = 0;
    for _ in 0..150 {
        p.walk_character(&mut w, c, Vec3::new(-4.0, 0.0, 0.0), DT)
            .unwrap();
        step(&mut p, &mut w, 1);
        if !p.is_grounded(c) {
            airborne += 1;
        }
    }
    let at = pos(&w, c);
    assert!(at.x < 0.5, "walked down: {at}");
    assert!((at.y - STAND).abs() < 0.05, "back on the floor: {at}");
    assert!(airborne <= 3, "{airborne} airborne steps going down");

    // A 60 degree slope is a wall.
    let (mut w, mut p) = world_with_floor();
    ramp(&mut w, 1.0, 60.0, 4.0);
    let c = character(&mut w, Vec3::ZERO, CharacterController::default());
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::new(4.0, 0.0, 0.0), 150);
    assert!(pos(&w, c).y < STAND + 0.6, "{}", pos(&w, c));
}

#[test]
fn jumps_to_the_jump_height_and_lands() {
    for height in [0.5, 1.2, 2.0] {
        let (mut w, mut p) = world_with_floor();
        let c = character(
            &mut w,
            Vec3::ZERO,
            CharacterController {
                jump_height: height,
                ..CharacterController::default()
            },
        );
        step(&mut p, &mut w, 1);
        walk(&mut p, &mut w, c, Vec3::ZERO, 5);
        p.jump_character(c);
        let r = p.walk_character(&mut w, c, Vec3::ZERO, DT).unwrap();
        assert!(!r.grounded);
        assert!(p.character_jumped(c));
        assert!(p.character_velocity(c, Vec3::Y).y > 2.0);
        step(&mut p, &mut w, 1);
        let peak = walk(&mut p, &mut w, c, Vec3::ZERO, 120) - STAND;
        assert!(
            (peak - height).abs() < 0.06 * height.max(1.0),
            "a {height} m jump peaked at {peak}"
        );
        assert!(p.is_grounded(c), "landed again");
        assert!((pos(&w, c).y - STAND).abs() < 0.03);
        assert!(!p.character_jumped(c));
    }
}

#[test]
fn no_double_jump_in_the_air() {
    let (mut w, mut p) = world_with_floor();
    let c = character(&mut w, Vec3::ZERO, CharacterController::default());
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::ZERO, 5);
    p.jump_character(c);
    walk(&mut p, &mut w, c, Vec3::ZERO, 20);
    // In the air, past the coyote time: the request only waits.
    p.jump_character(c);
    let peak = walk(&mut p, &mut w, c, Vec3::ZERO, 20) - STAND;
    assert!(peak < 1.3, "no second jump: {peak}");
}

/// Walks off a 2 m ledge towards +X and presses jump `delay` seconds after
/// leaving it; returns the highest point reached afterwards.
fn jump_after_leaving_ledge(delay: f32) -> f32 {
    let mut w = World::new();
    let mut p = Physics::default();
    // A ledge ending at x = 1, 2 m above the floor at y = -2.
    fixed_box(&mut w, Vec3::new(-3.0, -1.0, 0.0), Vec3::new(4.0, 1.0, 2.0));
    fixed_box(
        &mut w,
        Vec3::new(0.0, -2.5, 0.0),
        Vec3::new(20.0, 0.5, 20.0),
    );
    let c = character(
        &mut w,
        Vec3::new(0.0, 0.0, 0.0),
        CharacterController {
            acceleration: 0.0,
            air_acceleration: 0.0,
            ..CharacterController::default()
        },
    );
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::ZERO, 5);
    let wish = Vec3::new(3.0, 0.0, 0.0);
    let delay_steps = (delay / DT).round() as usize;
    let mut left_at = None;
    let mut peak = f32::MIN;
    for i in 0..200 {
        p.walk_character(&mut w, c, wish, DT).unwrap();
        step(&mut p, &mut w, 1);
        if left_at.is_none() && !p.is_grounded(c) {
            left_at = Some(i);
        }
        if let Some(l) = left_at {
            if i - l == delay_steps {
                p.jump_character(c);
            }
            peak = peak.max(pos(&w, c).y);
        }
    }
    peak
}

#[test]
fn coyote_time_allows_a_late_jump() {
    let in_time = jump_after_leaving_ledge(0.05);
    assert!(
        in_time > STAND + 0.8,
        "a jump just after the edge: {in_time}"
    );
    let too_late = jump_after_leaving_ledge(0.3);
    assert!(too_late < STAND + 0.05, "too late to jump: {too_late}");
}

#[test]
fn jump_buffer_starts_an_early_jump_on_landing() {
    let run = |early: f32| {
        let (mut w, mut p) = world_with_floor();
        let c = character(
            &mut w,
            Vec3::new(0.0, 3.0, 0.0),
            CharacterController::default(),
        );
        step(&mut p, &mut w, 1);
        // Fall once to time the landing.
        let mut land_step = 0;
        for i in 0..200 {
            p.walk_character(&mut w, c, Vec3::ZERO, DT).unwrap();
            step(&mut p, &mut w, 1);
            if p.is_grounded(c) {
                land_step = i;
                break;
            }
        }
        assert!(land_step > 10);
        // Replay the fall from the same height with a jump pressed early.
        let (mut w2, mut p2) = world_with_floor();
        let c2 = character(
            &mut w2,
            Vec3::new(0.0, 3.0, 0.0),
            CharacterController::default(),
        );
        step(&mut p2, &mut w2, 1);
        let press = land_step - (early / DT).round() as usize;
        let mut peak_after_landing = f32::MIN;
        let mut landed = false;
        for i in 0..400 {
            if i == press {
                p2.jump_character(c2);
            }
            p2.walk_character(&mut w2, c2, Vec3::ZERO, DT).unwrap();
            step(&mut p2, &mut w2, 1);
            if p2.is_grounded(c2) || landed {
                landed = true;
            }
            if landed {
                peak_after_landing = peak_after_landing.max(pos(&w2, c2).y);
            }
        }
        peak_after_landing
    };
    assert!(run(0.08) > STAND + 0.8, "an early press still jumps");
    assert!(
        run(0.5) < STAND + 0.05,
        "a press long before landing expires"
    );
}

#[test]
fn accelerates_on_the_ground_and_steers_less_in_the_air() {
    let (mut w, mut p) = world_with_floor();
    let c = character(
        &mut w,
        Vec3::ZERO,
        CharacterController {
            acceleration: 30.0,
            air_acceleration: 6.0,
            ..CharacterController::default()
        },
    );
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::ZERO, 5);
    p.walk_character(&mut w, c, Vec3::new(6.0, 0.0, 0.0), DT)
        .unwrap();
    let v = p.character_velocity(c, Vec3::Y);
    assert!(
        (v.x - 30.0 * DT).abs() < 1e-4,
        "one step of acceleration: {v}"
    );
    walk(&mut p, &mut w, c, Vec3::new(6.0, 0.0, 0.0), 30);
    let v = p.character_velocity(c, Vec3::Y);
    assert!((v.x - 6.0).abs() < 1e-4, "reached the wished speed: {v}");
    // Jump and reverse: the air acceleration is lower.
    p.jump_character(c);
    walk(&mut p, &mut w, c, Vec3::new(-6.0, 0.0, 0.0), 10);
    let v = p.character_velocity(c, Vec3::Y);
    // The take-off step is still on the ground.
    assert!(
        (v.x - (6.0 - 30.0 * DT - 6.0 * 9.0 * DT)).abs() < 1e-3,
        "air control: {v}"
    );

    // Zero acceleration changes speed instantly.
    let (mut w, mut p) = world_with_floor();
    let c = character(
        &mut w,
        Vec3::ZERO,
        CharacterController {
            acceleration: 0.0,
            ..CharacterController::default()
        },
    );
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::ZERO, 5);
    let r = p
        .walk_character(&mut w, c, Vec3::new(6.0, 0.0, 0.0), DT)
        .unwrap();
    assert!((r.translation.x - 6.0 * DT).abs() < 1e-3, "{r:?}");
}

#[test]
fn ceilings_stop_the_jump_and_walls_drop_stored_speed() {
    let (mut w, mut p) = world_with_floor();
    // A ceiling 2.2 m up.
    fixed_box(&mut w, Vec3::new(0.0, 2.45, 0.0), Vec3::new(3.0, 0.25, 3.0));
    let c = character(&mut w, Vec3::ZERO, CharacterController::default());
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::ZERO, 5);
    p.jump_character(c);
    let mut hit_ceiling = false;
    for _ in 0..60 {
        let r = p.walk_character(&mut w, c, Vec3::ZERO, DT).unwrap();
        step(&mut p, &mut w, 1);
        if r.on_ceiling {
            hit_ceiling = true;
            assert!(
                p.character_velocity(c, Vec3::Y).y <= 0.0,
                "the head bump ends the rise"
            );
        }
    }
    assert!(hit_ceiling);
    assert!(p.is_grounded(c));

    // Running into a wall does not store speed.
    let (mut w, mut p) = world_with_floor();
    fixed_box(&mut w, Vec3::new(1.5, 1.0, 0.0), Vec3::new(0.25, 1.0, 3.0));
    let c = character(&mut w, Vec3::ZERO, CharacterController::default());
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::new(5.0, 0.0, 0.0), 60);
    let v = p.character_velocity(c, Vec3::Y);
    assert!(v.x.abs() < 0.5, "no speed stored against the wall: {v}");
}

#[test]
fn falls_no_faster_than_the_max_fall_speed() {
    let mut w = World::new();
    let mut p = Physics::default();
    let c = character(
        &mut w,
        Vec3::new(0.0, 500.0, 0.0),
        CharacterController {
            max_fall_speed: 12.0,
            ..CharacterController::default()
        },
    );
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::ZERO, 180);
    let v = p.character_velocity(c, Vec3::Y);
    assert!((v.y + 12.0).abs() < 1e-3, "terminal speed: {v}");
    // Gravity scale: half gravity falls half as far in the same time.
    let fall = |scale: f32| {
        let mut w = World::new();
        let mut p = Physics::default();
        let c = character(
            &mut w,
            Vec3::new(0.0, 100.0, 0.0),
            CharacterController {
                gravity_scale: scale,
                ..CharacterController::default()
            },
        );
        step(&mut p, &mut w, 1);
        let y0 = pos(&w, c).y;
        walk(&mut p, &mut w, c, Vec3::ZERO, 60);
        y0 - pos(&w, c).y
    };
    let (full, half) = (fall(1.0), fall(0.5));
    assert!((half / full - 0.5).abs() < 0.02, "{full} vs {half}");
}

#[test]
fn rides_platforms_and_keeps_their_momentum_when_jumping_off() {
    let mut w = World::new();
    let mut p = Physics::default();
    floor(&mut w);
    let platform = body_box(
        &mut w,
        BodyType::KinematicVelocity,
        Vec3::new(0.0, 0.25, 0.0),
        Quat::IDENTITY,
        Vec3::new(1.5, 0.25, 1.5),
    );
    w.insert(
        platform,
        Velocity {
            linear: Vec3::new(2.0, 0.0, 0.0),
            angular: Vec3::ZERO,
        },
    )
    .unwrap();
    let c = character(
        &mut w,
        Vec3::new(0.0, 0.5, 0.0),
        CharacterController::default(),
    );
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::ZERO, 30);
    assert_eq!(p.character_platform(c), Some(platform));
    // Carried along: the character trails by a constant step or two of
    // the platform's motion (contact is detected after a move), never more.
    let offset = pos(&w, c).x - pos(&w, platform).x;
    assert!(offset.abs() < 2.5 * 2.0 * DT, "carried: offset {offset}");
    walk(&mut p, &mut w, c, Vec3::ZERO, 30);
    let later = pos(&w, c).x - pos(&w, platform).x;
    assert!(
        (later - offset).abs() < 0.01,
        "no drift: {offset} -> {later}"
    );
    // Jump: the character keeps moving with the platform in the air.
    p.jump_character(c);
    let x0 = pos(&w, c).x;
    walk(&mut p, &mut w, c, Vec3::ZERO, 20);
    let drift = pos(&w, c).x - x0;
    assert!(
        (drift - 2.0 * 20.0 * DT).abs() < 0.1,
        "kept the platform's 2 m/s in the air: drifted {drift}"
    );
    assert!(p.character_velocity(c, Vec3::Y).x > 1.9);
}

#[test]
fn just_landed_is_reported_once() {
    let (mut w, mut p) = world_with_floor();
    let c = character(
        &mut w,
        Vec3::new(0.0, 1.0, 0.0),
        CharacterController::default(),
    );
    step(&mut p, &mut w, 1);
    let mut landings = 0;
    for _ in 0..90 {
        let r = p.walk_character(&mut w, c, Vec3::ZERO, DT).unwrap();
        step(&mut p, &mut w, 1);
        if r.landed {
            landings += 1;
        }
    }
    assert_eq!(landings, 1);
}

#[test]
fn rejects_bad_input_and_settings() {
    let (mut w, mut p) = world_with_floor();
    let c = character(&mut w, Vec3::ZERO, CharacterController::default());
    step(&mut p, &mut w, 1);
    assert!(matches!(
        p.walk_character(&mut w, c, Vec3::new(f32::NAN, 0.0, 0.0), DT),
        Err(PhysicsError::NonFinite(_))
    ));
    assert!(p.walk_character(&mut w, c, Vec3::X, 0.0).is_err());
    assert!(p.walk_character(&mut w, c, Vec3::X, 2.0).is_err());
    // The wish is a velocity reached by acceleration; an instant one that
    // moves too far in a step is refused like `move_character`.
    w.get_mut::<CharacterController>(c).unwrap().acceleration = 0.0;
    w.get_mut::<CharacterController>(c)
        .unwrap()
        .air_acceleration = 0.0;
    assert!(p.walk_character(&mut w, c, Vec3::X * 1e6, DT).is_err());
    assert_eq!(
        p.character_velocity(c, Vec3::Y),
        Vec3::ZERO,
        "a refused walk changes no motor state"
    );
    w.get_mut::<CharacterController>(c).unwrap().jump_height = -1.0;
    assert!(matches!(
        p.walk_character(&mut w, c, Vec3::X, DT),
        Err(PhysicsError::InvalidArgument(_))
    ));
    w.get_mut::<CharacterController>(c).unwrap().jump_height = 1.0;
    w.get_mut::<CharacterController>(c).unwrap().coyote_time = f32::INFINITY;
    assert!(p.walk_character(&mut w, c, Vec3::X, DT).is_err());
    let plain = w.spawn();
    w.insert(plain, Transform::default()).unwrap();
    assert!(matches!(
        p.walk_character(&mut w, plain, Vec3::X, DT),
        Err(PhysicsError::MissingComponent(_, "character_controller"))
    ));
    w.despawn(plain).unwrap();
    assert!(matches!(
        p.walk_character(&mut w, plain, Vec3::X, DT),
        Err(PhysicsError::NoSuchEntity(_))
    ));
    // Nothing moved.
    assert!((pos(&w, c) - Vec3::Y * STAND).length() < 0.01);
    // Motor state is dropped with the entity.
    w.get_mut::<CharacterController>(c).unwrap().coyote_time = 0.1;
    p.walk_character(&mut w, c, Vec3::X, DT).unwrap();
    assert!(p.character_velocity(c, Vec3::Y).x > 0.0);
    w.despawn(c).unwrap();
    step(&mut p, &mut w, 1);
    assert_eq!(p.character_velocity(c, Vec3::Y), Vec3::ZERO);
}

#[test]
fn scripts_can_set_the_velocity() {
    let (mut w, mut p) = world_with_floor();
    let c = character(&mut w, Vec3::ZERO, CharacterController::default());
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::ZERO, 5);
    // A launch pad: 8 m/s up is not snapped back to the ground, and the
    // sideways 3 m/s is kept in the air (air control does not brake it).
    p.set_character_velocity(c, Vec3::Y, Vec3::new(3.0, 8.0, 0.0));
    let x0 = pos(&w, c).x;
    let peak = walk(&mut p, &mut w, c, Vec3::ZERO, 30) - STAND;
    assert!(
        ((pos(&w, c).x - x0) - 3.0 * 30.0 * DT).abs() < 0.05,
        "kept the launch's horizontal speed: {}",
        pos(&w, c).x - x0
    );
    let peak = peak.max(walk(&mut p, &mut w, c, Vec3::ZERO, 90) - STAND);
    let expected = 8.0 * 8.0 / (2.0 * 9.81);
    assert!(
        (peak - expected).abs() < 0.15,
        "launched to {peak}, expected {expected}"
    );
    assert!(p.is_grounded(c));
    assert!(
        p.character_velocity(c, Vec3::Y).length() < 0.5,
        "landing ends the launch"
    );
    // A respawn while falling fast: zero stops the fall.
    let mut w2 = World::new();
    let mut p2 = Physics::default();
    let c2 = character(
        &mut w2,
        Vec3::new(0.0, 200.0, 0.0),
        CharacterController::default(),
    );
    step(&mut p2, &mut w2, 1);
    walk(&mut p2, &mut w2, c2, Vec3::ZERO, 60);
    assert!(p2.character_velocity(c2, Vec3::Y).y < -5.0);
    p2.set_character_velocity(c2, Vec3::Y, Vec3::ZERO);
    assert_eq!(p2.character_velocity(c2, Vec3::Y), Vec3::ZERO);
    // Garbage is ignored.
    p2.set_character_velocity(c2, Vec3::Y, Vec3::splat(f32::NAN));
    assert_eq!(p2.character_velocity(c2, Vec3::Y), Vec3::ZERO);
}

/// Ground steeper than `max_slope_degrees` is not ground: jumping again and
/// again against a steep slope must not climb it (a grounded report there
/// used to refresh the jump on every touch).
#[test]
fn jumping_does_not_climb_slopes_steeper_than_the_limit() {
    for degrees in [50.0, 60.0, 70.0, 80.0] {
        let (mut w, mut p) = world_with_floor();
        let top = ramp(&mut w, 1.0, degrees, 12.0);
        let c = character(&mut w, Vec3::ZERO, CharacterController::default());
        step(&mut p, &mut w, 1);
        let mut peak = f32::MIN;
        let mut grounded_on_slope = 0;
        for i in 0..600 {
            if i % 3 == 0 {
                p.jump_character(c);
            }
            p.walk_character(&mut w, c, Vec3::new(4.0, 0.0, 0.0), DT)
                .unwrap();
            step(&mut p, &mut w, 1);
            let at = pos(&w, c);
            peak = peak.max(at.y);
            if p.is_grounded(c) && at.y > STAND + 0.3 {
                grounded_on_slope += 1;
            }
        }
        // One jump from the floor reaches about 1.2 m (plus a little the
        // slope gives the capsule's rim); repeated jumps must not add up.
        assert!(
            peak < STAND + 1.2 + 0.6,
            "{degrees}°: climbed to {peak} (top {top})"
        );
        assert_eq!(grounded_on_slope, 0, "{degrees}°: grounded on the slope");
    }
}

/// Walks with `wish` for `steps` steps and returns the collision events.
fn walk_events(
    p: &mut Physics,
    w: &mut World,
    c: EntityId,
    wish: Vec3,
    steps: usize,
) -> Vec<ContactEvent> {
    let mut events = Vec::new();
    for _ in 0..steps {
        p.walk_character(w, c, wish, DT).unwrap();
        events.extend(step(p, w, 1));
    }
    events
}

/// How many `started` (or ended) events between `a` and `b`.
fn touches(events: &[ContactEvent], a: EntityId, b: EntityId, started: bool) -> usize {
    events
        .iter()
        .filter(|e| {
            e.started == started
                && ((e.collider_a == a && e.collider_b == b)
                    || (e.collider_a == b && e.collider_b == a))
        })
        .count()
}

/// The controller keeps a gap to solid objects, so rapier sees no contact:
/// the motor reports what a character touches as collision events, once per
/// touch (standing on the floor or pressing against a wall does not
/// flicker), and the end once it moves away.
#[test]
fn touching_solid_objects_reports_collision_events() {
    let (mut w, mut p) = world_with_floor();
    let floor_id = w.find_by_name("Floor").unwrap();
    let wall = fixed_box(&mut w, Vec3::new(2.0, 1.0, 0.0), Vec3::new(0.25, 1.0, 2.0));
    let c = character(&mut w, Vec3::ZERO, CharacterController::default());
    step(&mut p, &mut w, 1);
    // Walk into the wall and keep pushing.
    let events = walk_events(&mut p, &mut w, c, Vec3::new(3.0, 0.0, 0.0), 120);
    assert_eq!(touches(&events, c, floor_id, true), 1, "{events:#?}");
    assert_eq!(touches(&events, c, floor_id, false), 0, "{events:#?}");
    assert_eq!(touches(&events, c, wall, true), 1, "{events:#?}");
    assert_eq!(touches(&events, c, wall, false), 0, "{events:#?}");
    // Walk away: the wall touch ends, once; the floor stays.
    let events = walk_events(&mut p, &mut w, c, Vec3::new(-3.0, 0.0, 0.0), 60);
    assert_eq!(touches(&events, c, wall, false), 1, "{events:#?}");
    assert_eq!(touches(&events, c, wall, true), 0, "{events:#?}");
    assert_eq!(touches(&events, c, floor_id, false), 0, "{events:#?}");
    // A jump leaves the floor and lands again.
    p.jump_character(c);
    let events = walk_events(&mut p, &mut w, c, Vec3::ZERO, 90);
    assert_eq!(touches(&events, c, floor_id, false), 1, "{events:#?}");
    assert_eq!(touches(&events, c, floor_id, true), 1, "{events:#?}");
    assert!(events.iter().all(|e| !e.sensor));
}

/// A character moved by something else (a respawn) has no ground until it
/// finds some: no jump in mid-air from the old floor's coyote time.
#[test]
fn teleporting_forgets_the_old_ground() {
    let (mut w, mut p) = world_with_floor();
    let c = character(&mut w, Vec3::ZERO, CharacterController::default());
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::ZERO, 10);
    assert!(p.is_grounded(c));
    // Teleport 5 m up and try to jump right away.
    w.get_mut::<Transform>(c).unwrap().translation.y += 5.0;
    p.jump_character(c);
    let r = p.walk_character(&mut w, c, Vec3::ZERO, DT).unwrap();
    step(&mut p, &mut w, 1);
    assert!(!r.grounded);
    assert!(!p.character_jumped(c), "jumped in mid-air after a teleport");
    assert!(p.character_velocity(c, Vec3::Y).y <= 0.0);
    // It falls and lands normally (the landing is reported).
    let mut landed = 0;
    for _ in 0..120 {
        let r = p.walk_character(&mut w, c, Vec3::ZERO, DT).unwrap();
        step(&mut p, &mut w, 1);
        landed += usize::from(r.landed);
    }
    assert_eq!(landed, 1);
    assert!((pos(&w, c).y - STAND).abs() < 0.05);

    // Launched by a script (a jump pad): no coyote-time jump on top.
    p.set_character_velocity(c, Vec3::Y, Vec3::new(0.0, 3.0, 0.0));
    assert!(!p.is_grounded(c));
    walk(&mut p, &mut w, c, Vec3::ZERO, 3);
    p.jump_character(c);
    walk(&mut p, &mut w, c, Vec3::ZERO, 1);
    assert!(!p.character_jumped(c), "jumped again in the air");
}

/// Spawned standing on the ground, the first move does not "land".
#[test]
fn no_landing_on_the_first_move() {
    let (mut w, mut p) = world_with_floor();
    let c = character(&mut w, Vec3::ZERO, CharacterController::default());
    step(&mut p, &mut w, 1);
    let r = p.walk_character(&mut w, c, Vec3::ZERO, DT).unwrap();
    assert!(r.grounded);
    assert!(!r.landed);
    assert!(!p.character_landed(c));
}

/// Pushing a dynamic crate keeps (most of) the walking pace; the crate is
/// not a wall that resets the speed every step.
#[test]
fn pushes_dynamic_bodies_at_walking_pace() {
    let (mut w, mut p) = world_with_floor();
    let crate_id = body_box(
        &mut w,
        BodyType::Dynamic,
        Vec3::new(1.0, 0.4, 0.0),
        Quat::IDENTITY,
        Vec3::splat(0.4),
    );
    let c = character(&mut w, Vec3::ZERO, CharacterController::default());
    step(&mut p, &mut w, 20);
    let before = pos(&w, crate_id).x;
    walk(&mut p, &mut w, c, Vec3::new(4.0, 0.0, 0.0), 120);
    let pushed = pos(&w, crate_id).x - before;
    // Two seconds at 4 m/s, minus the approach: well over the ~1 m/s the
    // clamped push used to reach.
    assert!(pushed > 4.0, "pushed the crate only {pushed} m in 2 s");
    assert!(pos(&w, c).x < pos(&w, crate_id).x, "still behind the crate");
}

/// Inactive characters do not move.
#[test]
fn inactive_characters_do_not_move() {
    let (mut w, mut p) = world_with_floor();
    let c = character(&mut w, Vec3::ZERO, CharacterController::default());
    step(&mut p, &mut w, 1);
    w.set_active(c, false).unwrap();
    let before = pos(&w, c);
    for _ in 0..30 {
        let r = p
            .walk_character(&mut w, c, Vec3::new(4.0, 0.0, 0.0), DT)
            .unwrap();
        assert_eq!(r.translation, Vec3::ZERO);
        let r = p
            .move_character(&mut w, c, Vec3::new(4.0, -5.0, 0.0), DT)
            .unwrap();
        assert_eq!(r.translation, Vec3::ZERO);
        step(&mut p, &mut w, 1);
    }
    assert_eq!(pos(&w, c), before);
}

/// The layout of a user test where the player looked wedged: a 2 m deck
/// against a 4 m tower, a flight of 13 steps on the deck rising to the
/// tower's top, and a flight from the ground arriving on the deck beside the
/// upper flight's foot. Returns the world and the player standing on the
/// lower flight's foot (radius 0.5 capsule, 2 m tall).
fn deck_with_side_flight() -> (World, Physics, EntityId) {
    let (mut w, p) = world_with_floor();
    fixed_box(&mut w, Vec3::new(1.0, 2.0, -3.5), Vec3::new(2.0, 2.0, 2.0));
    fixed_box(&mut w, Vec3::new(1.0, 1.0, 0.5), Vec3::new(2.0, 1.0, 2.0));
    let count = 13;
    let rise = 2.0 / count as f32;
    let run = 4.0 / count as f32;
    for i in 0..count {
        let h = rise * (i + 1) as f32;
        let z = run * (i as f32 + 0.5);
        // The upper flight on the deck (x 1..3), rising towards -z from the
        // deck's front edge (z 2.5) to the tower (z -1.5).
        fixed_box(
            &mut w,
            Vec3::new(2.0, 2.0 + h / 2.0, 2.5 - z),
            Vec3::new(1.0, h / 2.0, run / 2.0),
        );
        // The lower flight (x -1..1) from the ground up to the deck's edge.
        fixed_box(
            &mut w,
            Vec3::new(0.0, h / 2.0, 6.5 - z),
            Vec3::new(1.0, h / 2.0, run / 2.0),
        );
    }
    let c = w.spawn_named("Player");
    w.insert(c, Transform::from_translation(Vec3::new(0.0, 1.02, 8.0)))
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
            ..Collider::default()
        },
    )
    .unwrap();
    w.insert(c, CharacterController::default()).unwrap();
    (w, p, c)
}

#[test]
fn the_corner_beside_a_flights_side_is_a_stand_not_a_wedge() {
    // Up the lower flight, then forward-right: the character slides along
    // the upper flight's side (1.85 m tall there, a wall) into the corner
    // with the tower. It stands on the deck there, touching a wall, and the
    // debug state says so.
    let (mut w, mut p, c) = deck_with_side_flight();
    step(&mut p, &mut w, 1);
    walk(&mut p, &mut w, c, Vec3::new(0.0, 0.0, -4.0), 120);
    walk(&mut p, &mut w, c, Vec3::new(4.0, 0.0, -4.0), 120);
    let at = pos(&w, c);
    assert!((at.y - 3.02).abs() < 0.05, "stands on the deck: {at}");
    assert!((at.z + 0.98).abs() < 0.05, "against the tower: {at}");
    let debug = p.character_debug(c).unwrap();
    assert!(debug.grounded && !debug.sliding, "{debug:?}");
    assert!(debug.on_wall, "{debug:?}");
    let (ground, normal) = debug.ground.unwrap();
    assert!(
        (ground.y - 2.0).abs() < 0.05 && normal.y > 0.99,
        "{debug:?}"
    );
    assert!(debug.wall_normal.unwrap().y.abs() < 0.1, "{debug:?}");
    // It walks back out to the upper flight's foot...
    let mut back = 0;
    while pos(&w, c).z < 2.25 && back < 120 {
        walk(&mut p, &mut w, c, Vec3::new(0.0, 0.0, 2.0), 1);
        back += 1;
    }
    let foot = pos(&w, c);
    assert!(
        foot.z > 2.2 && foot.y > 2.9,
        "walked out to the foot: {foot}"
    );
    // ...and enters the upper flight by side-stepping there, where its
    // first step is 15 cm high, then climbs it to the tower's top.
    walk(&mut p, &mut w, c, Vec3::ZERO, 20);
    walk(&mut p, &mut w, c, Vec3::new(3.0, 0.0, 0.0), 30);
    let on = pos(&w, c);
    assert!(on.x > 1.5 && on.y > 3.1, "on the first step: {on}");
    let peak = walk(&mut p, &mut w, c, Vec3::new(0.0, 0.0, -3.0), 120);
    assert!(peak > 5.0, "climbed to the tower top, peaked at {peak}");
    assert!(pos(&w, c).y > 5.0, "on the tower: {}", pos(&w, c));
}
