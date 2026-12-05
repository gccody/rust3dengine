//! Axis locks, explicit mass and centre of mass, render interpolation, and
//! determinism with every feature in play.

mod common;

use common::*;
use ember_core::glam::{EulerRot, Quat, Vec3};
use ember_core::physics::render_transform;
use ember_core::{
    BodyType, CharacterController, Collider, ColliderShape, InterpolatedPose, Joint, JointKind,
    JointMotor, MeshCollider, MeshColliderShape, MeshSource, RigidBody, Transform, Velocity, World,
};
use ember_physics::Physics;

#[test]
fn translation_and_rotation_locks_per_axis() {
    let mut w = World::new();
    let mut p = Physics::default();
    let b = ball(&mut w, Vec3::new(0.0, 5.0, 0.0));
    w.get_mut::<RigidBody>(b).unwrap().lock_translation = [false, true, false];
    w.insert(
        b,
        Velocity {
            linear: Vec3::new(1.0, 3.0, 0.0),
            angular: Vec3::ZERO,
        },
    )
    .unwrap();
    step(&mut p, &mut w, 60);
    let at = pos(&w, b);
    assert_eq!(at.y, 5.0, "Y is locked against gravity and velocity");
    assert!((at.x - 1.0).abs() < 0.02, "X still moves: {at}");

    let spinner = body_box(
        &mut w,
        BodyType::Dynamic,
        Vec3::new(5.0, 5.0, 0.0),
        Quat::IDENTITY,
        Vec3::splat(0.5),
    );
    {
        let mut rb = w.get_mut::<RigidBody>(spinner).unwrap();
        rb.lock_rotation = [true, false, true];
        rb.gravity_scale = 0.0;
    }
    step(&mut p, &mut w, 1);
    p.apply_torque_impulse(spinner, Vec3::new(1.0, 1.0, 1.0));
    step(&mut p, &mut w, 30);
    let spin = p.angular_velocity(spinner).unwrap();
    assert!(
        spin.x == 0.0 && spin.z == 0.0 && spin.y > 1.0,
        "only Y spins: {spin}"
    );
    // `lock_rotations` still locks everything.
    w.get_mut::<RigidBody>(spinner).unwrap().lock_rotations = true;
    step(&mut p, &mut w, 1);
    p.apply_torque_impulse(spinner, Vec3::Y);
    step(&mut p, &mut w, 2);
    assert_eq!(p.angular_velocity(spinner).unwrap(), Vec3::ZERO);
}

#[test]
fn explicit_mass_and_center_of_mass() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let b = body_box(
        &mut w,
        BodyType::Dynamic,
        Vec3::new(1.0, 2.0, 3.0),
        Quat::IDENTITY,
        Vec3::splat(0.5),
    );
    step(&mut p, &mut w, 1);
    assert!((p.mass(b).unwrap() - 1.0).abs() < 1e-4, "density mass");
    {
        let mut rb = w.get_mut::<RigidBody>(b).unwrap();
        rb.mass = 10.0;
        rb.additional_mass = 5.0;
    }
    step(&mut p, &mut w, 1);
    assert!((p.mass(b).unwrap() - 10.0).abs() < 1e-3, "{:?}", p.mass(b));
    // Changing the collider keeps the explicit mass.
    w.get_mut::<Collider>(b).unwrap().density = 50.0;
    step(&mut p, &mut w, 1);
    assert!((p.mass(b).unwrap() - 10.0).abs() < 1e-3);
    assert!(
        p.center_of_mass(b)
            .unwrap()
            .abs_diff_eq(Vec3::new(1.0, 2.0, 3.0), 1e-4)
    );

    w.get_mut::<RigidBody>(b).unwrap().center_of_mass = Some(Vec3::new(0.4, 0.0, 0.0));
    step(&mut p, &mut w, 1);
    let com = p.center_of_mass(b).unwrap();
    assert!(com.abs_diff_eq(Vec3::new(1.4, 2.0, 3.0), 1e-3), "com {com}");
    assert!((p.mass(b).unwrap() - 10.0).abs() < 1e-3);
    // A push through the shifted centre does not spin the body.
    p.apply_impulse_at_point(b, Vec3::new(0.0, 0.0, 1.0), com);
    step(&mut p, &mut w, 1);
    assert!(p.angular_velocity(b).unwrap().length() < 1e-4);

    // Only a centre of mass: the colliders' mass is kept.
    let c = body_box(
        &mut w,
        BodyType::Dynamic,
        Vec3::new(-3.0, 0.0, 0.0),
        Quat::IDENTITY,
        Vec3::splat(0.5),
    );
    w.get_mut::<RigidBody>(c).unwrap().center_of_mass = Some(Vec3::new(0.0, -0.25, 0.0));
    step(&mut p, &mut w, 1);
    assert!((p.mass(c).unwrap() - 1.0).abs() < 1e-4);
    assert!(
        p.center_of_mass(c)
            .unwrap()
            .abs_diff_eq(Vec3::new(-3.0, -0.25, 0.0), 1e-3)
    );

    // Back to collider mass when the override is cleared.
    {
        let mut rb = w.get_mut::<RigidBody>(b).unwrap();
        rb.mass = 0.0;
        rb.additional_mass = 0.0;
        rb.center_of_mass = None;
    }
    step(&mut p, &mut w, 1);
    assert!((p.mass(b).unwrap() - 50.0).abs() < 1e-2, "{:?}", p.mass(b));

    // Bad values never poison the body.
    w.get_mut::<RigidBody>(c).unwrap().mass = f32::NAN;
    w.get_mut::<RigidBody>(c).unwrap().center_of_mass = Some(Vec3::splat(f32::INFINITY));
    step(&mut p, &mut w, 1);
    assert!(p.mass(c).unwrap().is_finite() && p.mass(c).unwrap() > 0.0);
    assert!(pos(&w, c).is_finite());
}

/// Renders a moving body at `render_hz` with physics at 60 Hz, like the
/// runtime does, returning the drawn X positions.
fn render_positions(render_hz: f64, frames: usize, teleport_at: Option<usize>) -> Vec<f32> {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let b = ball(&mut w, Vec3::ZERO);
    w.insert(
        b,
        Velocity {
            linear: Vec3::new(-1.0, 0.0, 0.0),
            angular: Vec3::ZERO,
        },
    )
    .unwrap();
    w.get_mut::<RigidBody>(b).unwrap().can_sleep = false;
    let fixed = f64::from(DT);
    let frame = 1.0 / render_hz;
    let mut accumulator = 0.0;
    let mut out = Vec::new();
    for i in 0..frames {
        if teleport_at == Some(i) {
            w.get_mut::<Transform>(b).unwrap().translation.x = 100.0;
            w.update_global_transforms();
        }
        accumulator += frame;
        while accumulator >= fixed {
            accumulator -= fixed;
            step(&mut p, &mut w, 1);
        }
        w.update_global_transforms();
        p.update_interpolation(&mut w, (accumulator / fixed) as f32);
        out.push(render_transform(&w, b).translation().x);
    }
    out
}

#[test]
fn interpolation_is_monotonic_and_smooth() {
    let drawn = render_positions(144.0, 300, None);
    let deltas: Vec<f32> = drawn.windows(2).map(|w| w[1] - w[0]).collect();
    let per_frame = -1.0 / 144.0;
    for (i, d) in deltas.iter().enumerate().skip(2) {
        assert!(*d < 0.0, "frame {i}: moved {d} (not monotonic)");
        assert!(
            (d - per_frame).abs() < 1e-4,
            "frame {i}: moved {d}, expected {per_frame} (judder)"
        );
    }
}

#[test]
fn without_interpolation_frames_judder() {
    // The reference: drawing the simulated pose alternates between no
    // motion and a full step, which is what interpolation removes.
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let b = ball(&mut w, Vec3::ZERO);
    w.get_mut::<RigidBody>(b).unwrap().interpolate = false;
    w.insert(
        b,
        Velocity {
            linear: Vec3::new(-1.0, 0.0, 0.0),
            angular: Vec3::ZERO,
        },
    )
    .unwrap();
    let mut accumulator = 0.0f64;
    let mut drawn = Vec::new();
    for _ in 0..60 {
        accumulator += 1.0 / 144.0;
        while accumulator >= f64::from(DT) {
            accumulator -= f64::from(DT);
            step(&mut p, &mut w, 1);
        }
        p.update_interpolation(&mut w, (accumulator / f64::from(DT)) as f32);
        assert!(!w.has::<InterpolatedPose>(b), "opted out");
        drawn.push(render_transform(&w, b).translation().x);
    }
    let still = drawn.windows(2).filter(|w| w[0] == w[1]).count();
    assert!(still > 10, "{still} frames without motion");
}

#[test]
fn bodies_at_rest_are_drawn_exactly_where_they_are() {
    // A body that stopped moving must be drawn at the very same pose every
    // frame, whatever the interpolation fraction: renderers cache work by the
    // drawn transform (reused shadow tiles).
    let mut w = World::new();
    let mut p = Physics::default();
    floor(&mut w);
    // Turned about two axes so its rotation is not trivial when it settles.
    let b = body_box(
        &mut w,
        BodyType::Dynamic,
        Vec3::new(0.0, 1.0, 0.0),
        Quat::from_euler(EulerRot::YXZ, 0.7, 0.3, 0.0),
        Vec3::splat(0.25),
    );
    let mut rested = false;
    for _ in 0..2000 {
        step(&mut p, &mut w, 1);
        if p.is_sleeping(b) == Some(true) {
            rested = true;
            break;
        }
    }
    assert!(rested, "the ball comes to rest");
    step(&mut p, &mut w, 1);
    let mut drawn = Vec::new();
    for alpha in [0.0, 0.13, 0.5, 0.77, 0.999] {
        p.update_interpolation(&mut w, alpha);
        drawn.push(render_transform(&w, b));
    }
    assert!(
        drawn.iter().all(|t| *t == drawn[0]),
        "bit-identical poses: {drawn:?}"
    );
    assert_eq!(drawn[0], w.global_transform(b), "drawn where it is");
}

#[test]
fn teleports_are_never_interpolated() {
    let drawn = render_positions(144.0, 100, Some(50));
    // Every frame after the teleport is drawn near x = 100, never on the
    // way there.
    for (i, x) in drawn.iter().enumerate().skip(50) {
        assert!(*x > 99.0, "frame {i} drawn at {x}");
    }
    let after: Vec<f32> = drawn[52..].windows(2).map(|w| w[1] - w[0]).collect();
    for d in after {
        assert!(
            (d + 1.0 / 144.0).abs() < 1e-4,
            "smooth again after the teleport: {d}"
        );
    }
}

#[test]
fn interpolation_never_touches_simulated_state() {
    let mut w = World::new();
    let mut p = Physics::default();
    floor(&mut w);
    let b = ball(&mut w, Vec3::new(0.0, 5.0, 0.0));
    step(&mut p, &mut w, 10);
    let local = *w.get::<Transform>(b).unwrap();
    let global = w.global_transform(b);
    p.update_interpolation(&mut w, 0.3);
    assert_eq!(*w.get::<Transform>(b).unwrap(), local);
    assert_eq!(w.global_transform(b), global);
    let pose = *w.get::<InterpolatedPose>(b).unwrap();
    assert_eq!(pose.simulated, global.0);
    assert!(
        pose.rendered.translation.y > global.0.translation.y,
        "drawn slightly behind"
    );
    // Fixed bodies, kinematic bodies moved by scripts and removed bodies
    // have no render pose.
    let k = body_box(
        &mut w,
        BodyType::KinematicPosition,
        Vec3::new(3.0, 1.0, 0.0),
        Quat::IDENTITY,
        Vec3::splat(0.5),
    );
    step(&mut p, &mut w, 1);
    w.get_mut::<Transform>(k).unwrap().translation.x += 0.1;
    w.update_global_transforms();
    p.update_interpolation(&mut w, 0.5);
    assert!(!w.has::<InterpolatedPose>(k));
    w.remove::<RigidBody>(b);
    step(&mut p, &mut w, 1);
    p.update_interpolation(&mut w, 0.5);
    assert!(!w.has::<InterpolatedPose>(b), "stale poses are removed");
    // NaN alpha is treated as 1 (the simulated pose).
    let c = ball(&mut w, Vec3::new(-3.0, 3.0, 0.0));
    step(&mut p, &mut w, 3);
    p.update_interpolation(&mut w, f32::NAN);
    let pose = *w.get::<InterpolatedPose>(c).unwrap();
    assert!(pose.rendered.abs_diff_eq(pose.simulated, 1e-5));
}

#[test]
fn deterministic_with_every_feature() {
    let run = || {
        let mut w = World::new();
        let mut p = Physics::default();
        p.set_mesh_provider(Box::new(
            TestMeshes::default()
                .with("ground.glb", quad_mesh(20.0, 0.0))
                .with("rock.glb", cube_mesh()),
        ));
        let ground = w.spawn();
        w.insert(ground, Transform::default()).unwrap();
        w.insert(
            ground,
            MeshCollider {
                shape: MeshColliderShape::TriMesh {
                    mesh: MeshSource::Gltf {
                        path: "ground.glb".into(),
                        node: 0,
                    },
                },
            },
        )
        .unwrap();
        let mut tracked = Vec::new();
        // A swinging chain.
        let mut previous = ember_core::EntityId::INVALID;
        for i in 0..4 {
            let link = ball(&mut w, Vec3::new(1.0 + i as f32, 6.0, 0.0));
            w.insert(
                link,
                Joint {
                    kind: if i == 0 {
                        JointKind::Hinge {
                            axis: Vec3::Z,
                            limits: None,
                            motor: JointMotor::default(),
                        }
                    } else {
                        JointKind::Ball
                    },
                    target: previous,
                    anchor: Vec3::new(-0.5, 0.0, 0.0),
                    ..Joint::default()
                },
            )
            .unwrap();
            previous = link;
            tracked.push(link);
        }
        // Hulls on two layers.
        for i in 0..6 {
            let r = w.spawn();
            w.insert(
                r,
                Transform::from_translation(Vec3::new(-3.0, 1.0 + i as f32 * 1.1, 0.2 * i as f32)),
            )
            .unwrap();
            w.insert(r, RigidBody::default()).unwrap();
            w.insert(
                r,
                Collider {
                    layers: 1 << (i % 2),
                    ..Collider::default()
                },
            )
            .unwrap();
            w.insert(
                r,
                MeshCollider {
                    shape: MeshColliderShape::ConvexHull {
                        mesh: MeshSource::Gltf {
                            path: "rock.glb".into(),
                            node: 0,
                        },
                    },
                },
            )
            .unwrap();
            tracked.push(r);
        }
        // A character walking in circles.
        let c = w.spawn();
        w.insert(c, Transform::from_translation(Vec3::new(4.0, 0.82, 4.0)))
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
        tracked.push(c);
        let mut impacts = 0;
        for i in 0..240 {
            let a = i as f32 * 0.05;
            p.move_character(&mut w, c, Vec3::new(a.cos() * 3.0, -5.0, a.sin() * 3.0), DT)
                .unwrap();
            step(&mut p, &mut w, 1);
            impacts += p.drain_impacts().len();
        }
        let poses: Vec<Vec3> = tracked.iter().map(|e| pos(&w, *e)).collect();
        (poses, impacts)
    };
    let (a, ia) = run();
    let (b, ib) = run();
    assert_eq!(a, b);
    assert_eq!(ia, ib);
    assert!(ia > 0);
}

#[test]
fn nan_in_authored_data_is_not_an_edit_every_step() {
    // NaN only comes from broken files; it must not make the body look
    // edited on every sync (a rebuilt body never falls asleep).
    let mut w = World::new();
    let mut p = Physics::default();
    floor(&mut w);
    let b = ball(&mut w, Vec3::new(0.0, 0.6, 0.0));
    w.get_mut::<RigidBody>(b).unwrap().linear_damping = f32::NAN;
    w.get_mut::<Collider>(b).unwrap().restitution = f32::NAN;
    step(&mut p, &mut w, 600);
    assert_eq!(p.is_sleeping(b), Some(true));
    assert!((pos(&w, b).y - 0.5).abs() < 0.02);
}
