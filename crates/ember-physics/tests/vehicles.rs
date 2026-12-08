//! Raycast vehicles: suspension, driving, steering, braking, wheel poses,
//! sleeping and authoring problems.

mod common;

use common::*;
use ember_core::glam::{Quat, Vec3};
use ember_core::{
    BodyType, Collider, ColliderShape, EntityId, Parent, RigidBody, Transform, Vehicle,
    VehicleWheel, World,
};
use ember_physics::Physics;

/// Truck Town's minivan: a 40 kg body (Godot's `VehicleBody3D` default) with
/// four wheels (front ones steer),
/// dropped slightly above the floor at `at`.
fn van(w: &mut World, at: Vec3) -> (EntityId, Vec<EntityId>) {
    let body = w.spawn_named("Van");
    w.insert(body, Transform::from_translation(at)).unwrap();
    w.insert(
        body,
        RigidBody {
            body_type: BodyType::Dynamic,
            mass: 40.0,
            center_of_mass: Some(Vec3::ZERO),
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.insert(body, Vehicle::default()).unwrap();
    let shape = w.spawn_named("Shape");
    w.insert(shape, Parent(body)).unwrap();
    w.insert(
        shape,
        Transform::from_translation(Vec3::new(0.0, 0.588, 0.077)),
    )
    .unwrap();
    w.insert(
        shape,
        Collider {
            shape: ColliderShape::Box {
                half_extents: Vec3::new(0.477, 0.5, 1.163),
            },
            friction: 0.5,
            ..Collider::default()
        },
    )
    .unwrap();
    let mut wheels = Vec::new();
    for (x, z, front) in [
        (0.574, 1.104, true),
        (0.574, -0.783, false),
        (-0.574, 1.104, true),
        (-0.574, -0.783, false),
    ] {
        let wheel = w.spawn_named("Wheel");
        w.insert(wheel, Parent(body)).unwrap();
        w.insert(wheel, Transform::from_translation(Vec3::new(x, 0.115, z)))
            .unwrap();
        w.insert(
            wheel,
            VehicleWheel {
                radius: 0.25,
                suspension_travel: 2.0,
                suspension_stiffness: 40.0,
                damping_compression: 0.88,
                friction_slip: 1.0,
                roll_influence: 0.4,
                traction: true,
                steering: front,
                ..VehicleWheel::default()
            },
        )
        .unwrap();
        wheels.push(wheel);
    }
    (body, wheels)
}

/// A 1 km square floor with its top at y = 0 (vans reach 30 m/s).
fn big_floor(w: &mut World) {
    let f = floor(w);
    w.insert(f, Transform::from_translation(Vec3::new(0.0, -0.5, 0.0)))
        .unwrap();
    w.get_mut::<Collider>(f).unwrap().shape = ColliderShape::Box {
        half_extents: Vec3::new(500.0, 0.5, 500.0),
    };
}

fn controls(w: &mut World, body: EntityId, engine_force: f32, brake: f32, steering: f32) {
    *w.get_mut::<Vehicle>(body).unwrap() = Vehicle {
        engine_force,
        brake,
        steering,
    };
}

fn heading(w: &World, body: EntityId) -> Vec3 {
    w.get::<Transform>(body).unwrap().rotation * Vec3::Z
}

#[test]
fn a_parked_van_rests_on_its_springs_where_godot_puts_it() {
    let mut w = World::new();
    let mut p = Physics::default();
    big_floor(&mut w);
    let (body, wheels) = van(&mut w, Vec3::new(0.0, 0.3, 0.0));
    step(&mut p, &mut w, 180);
    assert_eq!(p.vehicle_count(), 1);
    // Four springs of stiffness 40 per kg hold 9.81 m/s²: each compresses
    // 9.81 / 160 = 0.061 m from its 0.15 m rest length, so the wheel
    // centres sit 0.089 m below their mounts. Godot measures that length
    // along a ray starting one radius higher and scaled by 0.4 / 0.65, so
    // the mounts end up 0.301 m above the floor and the body origin at
    // 0.301 - 0.115 = 0.186 m (Godot 4.7 with Jolt: 0.182).
    let y = pos(&w, body).y;
    assert!((y - 0.184).abs() < 0.006, "body height {y}");
    // The rear wheels, nearer the centre of mass, carry more of it.
    let mut mean = 0.0;
    for &wheel in &wheels {
        let reading = p.vehicle_wheel(wheel).unwrap();
        assert!(reading.in_contact);
        mean += reading.suspension_length / 4.0;
        assert!(reading.contact_point.y.abs() < 0.01);
        assert!(reading.contact_normal.y > 0.99);
        // The wheel entity is posed at its centre, below its mount.
        let local = pos(&w, wheel);
        assert!(
            (local.y - (0.115 - reading.suspension_length)).abs() < 1e-4,
            "wheel at {local}"
        );
    }
    assert!((mean - 0.089).abs() < 0.005, "mean suspension {mean}");
    assert_eq!(p.vehicle_wheel(body), None, "the body is not a wheel");
    assert!(p.is_sleeping(body).unwrap(), "a parked van falls asleep");
}

#[test]
fn engine_drives_forward_steering_turns_left_and_brakes_stop() {
    let mut w = World::new();
    let mut p = Physics::default();
    big_floor(&mut w);
    let (body, wheels) = van(&mut w, Vec3::new(0.0, 0.3, -15.0));
    step(&mut p, &mut w, 60);
    controls(&mut w, body, 40.0, 0.0, 0.0);
    step(&mut p, &mut w, 90);
    let at = pos(&w, body);
    assert!(at.z > -12.0, "drove forward along +Z: {at}");
    assert!(at.x.abs() < 0.1, "straight: {at}");
    let speed = p.vehicle_speed(body).unwrap();
    assert!(speed > 2.0, "speed {speed}");
    let rear = p.vehicle_wheel(wheels[1]).unwrap();
    assert!(rear.rpm > 10.0, "wheels roll forward: {} rpm", rear.rpm);
    // The front wheels steer and every wheel spins about its axle.
    controls(&mut w, body, 40.0, 0.0, 0.4);
    step(&mut p, &mut w, 30);
    // Turning left about +Y swings the axle (+X) towards −Z.
    let axle = |e: EntityId| w.get::<Transform>(e).unwrap().rotation * Vec3::X;
    assert!(
        axle(wheels[0]).z < -0.2,
        "front wheel turned left: {}",
        axle(wheels[0])
    );
    assert!(
        axle(wheels[1]).z.abs() < 1e-4,
        "rear wheel straight: {}",
        axle(wheels[1])
    );
    assert!(
        heading(&w, body).x > 0.1,
        "body turns left: {}",
        heading(&w, body)
    );
    // Brakes stop it.
    controls(&mut w, body, 0.0, 2.0, 0.0);
    step(&mut p, &mut w, 180);
    let speed = p.vehicle_speed(body).unwrap();
    assert!(speed.abs() < 0.05, "stopped: {speed}");
    // A negative engine force reverses.
    let before = pos(&w, body);
    controls(&mut w, body, -40.0, 0.0, 0.0);
    step(&mut p, &mut w, 60);
    let back = heading(&w, body).dot(pos(&w, body) - before);
    assert!(back < -0.3, "reversed {back} m");
    assert!(p.vehicle_speed(body).unwrap() < 0.0);
}

#[test]
fn a_sleeping_van_wakes_up_for_any_control() {
    let mut w = World::new();
    let mut p = Physics::default();
    big_floor(&mut w);
    let (body, _) = van(&mut w, Vec3::new(0.0, 0.3, 0.0));
    step(&mut p, &mut w, 240);
    assert!(p.is_sleeping(body).unwrap());
    let parked = *w.get::<Transform>(body).unwrap();
    // Asleep and parked: stepping changes nothing.
    step(&mut p, &mut w, 10);
    assert_eq!(*w.get::<Transform>(body).unwrap(), parked);
    // Reversing (a negative force, which rapier alone would not wake for).
    controls(&mut w, body, -40.0, 0.0, 0.0);
    step(&mut p, &mut w, 30);
    assert!(!p.is_sleeping(body).unwrap());
    assert!(pos(&w, body).z < parked.translation.z - 0.05);
}

#[test]
fn the_same_drive_gives_the_same_result() {
    let run = || {
        let mut w = World::new();
        let mut p = Physics::default();
        big_floor(&mut w);
        let (body, wheels) = van(&mut w, Vec3::new(0.0, 0.3, 0.0));
        for i in 0..240 {
            let steer = if (i / 40) % 2 == 0 { 0.3 } else { -0.3 };
            controls(&mut w, body, 40.0, 0.0, steer);
            step(&mut p, &mut w, 1);
        }
        let mut out = vec![*w.get::<Transform>(body).unwrap()];
        out.extend(wheels.iter().map(|&e| *w.get::<Transform>(e).unwrap()));
        out
    };
    assert_eq!(run(), run());
}

#[test]
fn wheels_mount_where_they_were_authored_even_after_being_posed() {
    let mut w = World::new();
    let mut p = Physics::default();
    big_floor(&mut w);
    let (body, wheels) = van(&mut w, Vec3::new(0.0, 0.3, 0.0));
    step(&mut p, &mut w, 120);
    let y = pos(&w, body).y;
    // Retuning a wheel rebuilds the vehicle from the original mounts, not
    // from the posed wheels (which sit lower): the height stays.
    w.get_mut::<VehicleWheel>(wheels[0]).unwrap().friction_slip = 2.0;
    step(&mut p, &mut w, 120);
    assert!((pos(&w, body).y - y).abs() < 0.005);
    // Removing a wheel drops it from the vehicle.
    w.remove::<VehicleWheel>(wheels[3]).unwrap();
    step(&mut p, &mut w, 1);
    assert_eq!(p.vehicle_wheel(wheels[3]), None);
    assert!(p.vehicle_wheel(wheels[2]).is_some());
}

#[test]
fn vehicles_without_a_dynamic_body_are_reported_not_simulated() {
    let mut w = World::new();
    let mut p = Physics::default();
    big_floor(&mut w);
    let bare = w.spawn_named("Bare");
    w.insert(bare, Transform::default()).unwrap();
    w.insert(bare, Vehicle::default()).unwrap();
    let (kinematic, _) = van(&mut w, Vec3::new(3.0, 0.3, 0.0));
    w.get_mut::<RigidBody>(kinematic).unwrap().body_type = BodyType::KinematicPosition;
    step(&mut p, &mut w, 2);
    assert_eq!(p.vehicle_count(), 0);
    let messages = p.drain_diagnostics();
    assert!(
        messages
            .iter()
            .any(|m| m.contains("needs a dynamic rigid body")),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|m| m.contains("must be dynamic")),
        "{messages:?}"
    );
    // Reported once, not every step.
    step(&mut p, &mut w, 2);
    assert!(p.drain_diagnostics().is_empty());
    // Fixed: the kinematic van becomes a vehicle.
    w.get_mut::<RigidBody>(kinematic).unwrap().body_type = BodyType::Dynamic;
    step(&mut p, &mut w, 1);
    assert_eq!(p.vehicle_count(), 1);
}

#[test]
fn garbage_controls_never_reach_the_simulation() {
    let mut w = World::new();
    let mut p = Physics::default();
    big_floor(&mut w);
    let (body, _) = van(&mut w, Vec3::new(0.0, 0.3, 0.0));
    step(&mut p, &mut w, 30);
    controls(&mut w, body, f32::NAN, f32::INFINITY, f32::NAN);
    step(&mut p, &mut w, 30);
    let t = *w.get::<Transform>(body).unwrap();
    assert!(t.translation.is_finite() && t.rotation.is_finite());
    assert!(t.rotation.angle_between(Quat::IDENTITY) < 0.1);
}

/// Truck Town's minivan driven the same way in Godot 4.7 (Jolt, 120 Hz,
/// the project's default damping of 0.1): parked for 3 s, engine force 40
/// for 2 s, then 20 with the wheels turned 0.4 rad left for 2 s. Godot
/// reports, measured from where the body started: resting height 0.182,
/// 3.78 m/s and 1.92 m after one second, 7.22 m/s and 7.46 m after two,
/// then 6.33 m/s at (8.88, 11.46) facing 2.545 rad about +Y.
#[test]
fn the_minivan_drives_like_godots_vehicle_body() {
    const DT: f32 = 1.0 / 120.0;
    let mut w = World::new();
    let mut p = Physics::default();
    big_floor(&mut w);
    let (body, _) = van(&mut w, Vec3::new(0.0, 0.3, 0.0));
    {
        let mut rb = w.get_mut::<RigidBody>(body).unwrap();
        rb.linear_damping = 0.1;
        rb.angular_damping = 0.1;
        rb.can_sleep = false;
    }
    let run = |w: &mut World, p: &mut Physics, steps: usize| {
        for _ in 0..steps {
            w.update_global_transforms();
            p.sync_from_world(w);
            p.step(DT);
            p.write_back(w);
        }
    };
    run(&mut w, &mut p, 360);
    let y = pos(&w, body).y;
    assert!((y - 0.182).abs() < 0.006, "resting height {y}");
    controls(&mut w, body, 40.0, 0.0, 0.0);
    run(&mut w, &mut p, 120);
    let speed = p.vehicle_speed(body).unwrap();
    let z = pos(&w, body).z;
    assert!((speed - 3.78).abs() < 0.1, "speed after 1 s: {speed}");
    assert!((z - 1.92).abs() < 0.1, "distance after 1 s: {z}");
    run(&mut w, &mut p, 120);
    let speed = p.vehicle_speed(body).unwrap();
    let z = pos(&w, body).z;
    assert!((speed - 7.22).abs() < 0.15, "speed after 2 s: {speed}");
    assert!((z - 7.46).abs() < 0.2, "distance after 2 s: {z}");
    controls(&mut w, body, 20.0, 0.0, 0.4);
    run(&mut w, &mut p, 240);
    let at = pos(&w, body);
    let speed = p.vehicle_speed(body).unwrap();
    let f = heading(&w, body);
    let yaw = f.x.atan2(f.z);
    assert!((speed - 6.33).abs() < 0.15, "speed in the turn: {speed}");
    assert!(
        (at.x - 8.88).abs() < 0.3 && (at.z - 11.46).abs() < 0.3,
        "turned to {at}"
    );
    assert!((yaw - 2.545).abs() < 0.06, "facing {yaw}");
}

/// While a script sets the controls every step (edits the physics sync
/// treats as the vehicle's own), wheels deactivated, reactivated, retuned,
/// added or removed are still followed.
#[test]
fn wheel_edits_are_followed_while_the_controls_change_every_step() {
    let mut w = World::new();
    let mut p = Physics::default();
    big_floor(&mut w);
    let (body, wheels) = van(&mut w, Vec3::new(0.0, 0.3, 0.0));
    let drive = |p: &mut Physics, w: &mut World, steps: usize| {
        for i in 0..steps {
            controls(w, body, 5.0 + (i % 3) as f32, 0.0, 0.0);
            step(p, w, 1);
        }
    };
    drive(&mut p, &mut w, 60);
    assert!(p.vehicle_wheel(wheels[0]).is_some());
    w.set_active(wheels[0], false).unwrap();
    drive(&mut p, &mut w, 1);
    assert!(p.vehicle_wheel(wheels[0]).is_none(), "deactivated");
    w.set_active(wheels[0], true).unwrap();
    drive(&mut p, &mut w, 1);
    assert!(p.vehicle_wheel(wheels[0]).is_some(), "reactivated");
    // Longer springs lift the van.
    let low = pos(&w, body).y;
    for &wheel in &wheels {
        w.get_mut::<VehicleWheel>(wheel).unwrap().rest_length = 0.4;
    }
    drive(&mut p, &mut w, 120);
    let high = pos(&w, body).y;
    assert!(high > low + 0.15, "retuned springs: {low} -> {high}");
    // A fifth wheel joins, a removed one leaves.
    let extra = w.spawn_named("Wheel");
    w.insert(extra, Parent(body)).unwrap();
    w.insert(
        extra,
        Transform::from_translation(Vec3::new(0.0, 0.115, 0.0)),
    )
    .unwrap();
    w.insert(extra, VehicleWheel::default()).unwrap();
    drive(&mut p, &mut w, 1);
    assert!(p.vehicle_wheel(extra).is_some(), "added");
    w.despawn(wheels[3]).unwrap();
    drive(&mut p, &mut w, 1);
    assert!(p.vehicle_wheel(wheels[3]).is_none(), "removed");
    assert!(p.vehicle_wheel(wheels[2]).is_some());
}
