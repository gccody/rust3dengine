//! Joints: pendulum accuracy, limits under large impulses, motors, springs,
//! breaking and robustness against destroyed bodies.

mod common;

use std::f32::consts::{PI, TAU};

use common::*;
use ember_core::glam::{Quat, Vec3};
use ember_core::{
    BodyType, Collider, ColliderShape, EntityId, Joint, JointKind, JointMotor, RigidBody,
    Transform, World,
};
use ember_physics::Physics;

fn bob(w: &mut World, at: Vec3, radius: f32) -> EntityId {
    let b = w.spawn();
    w.insert(b, Transform::from_translation(at)).unwrap();
    w.insert(
        b,
        RigidBody {
            linear_damping: 0.0,
            angular_damping: 0.0,
            can_sleep: false,
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.insert(
        b,
        Collider {
            shape: ColliderShape::Sphere { radius },
            ..Collider::default()
        },
    )
    .unwrap();
    b
}

fn hinge(axis: Vec3, limits: Option<[f32; 2]>, motor: JointMotor) -> JointKind {
    JointKind::Hinge {
        axis,
        limits,
        motor,
    }
}

#[test]
fn pendulum_period_matches_theory() {
    let mut w = World::new();
    let mut p = Physics::default();
    let pivot = Vec3::new(0.0, 5.0, 0.0);
    let (length, radius) = (1.0f32, 0.05f32);
    let theta0 = 5f32.to_radians();
    let start = pivot + Vec3::new(theta0.sin(), -theta0.cos(), 0.0) * length;
    let b = bob(&mut w, start, radius);
    w.insert(
        b,
        Joint {
            kind: hinge(Vec3::Z, None, JointMotor::default()),
            anchor: pivot - start,
            ..Joint::default()
        },
    )
    .unwrap();
    // Physical pendulum: a solid sphere swinging on a massless rod.
    let inertia = length * length + 0.4 * radius * radius;
    let period = TAU * (inertia / (9.81 * length)).sqrt() * (1.0 + theta0 * theta0 / 16.0);

    let mut crossings = Vec::new();
    let mut last_x = start.x;
    for i in 1..=900 {
        step(&mut p, &mut w, 1);
        let x = pos(&w, b).x;
        if last_x > 0.0 && x <= 0.0 {
            // Linear interpolation of the crossing time.
            let t = (i as f32 - 1.0 + last_x / (last_x - x)) * DT;
            crossings.push(t);
        }
        last_x = x;
    }
    assert!(crossings.len() >= 5, "{crossings:?}");
    let measured = (crossings[crossings.len() - 1] - crossings[0]) / (crossings.len() - 1) as f32;
    let error = (measured - period).abs() / period;
    assert!(
        error < 0.02,
        "period {measured} s vs theory {period} s ({:.2}% off)",
        error * 100.0
    );
    // The rod keeps its length.
    let d = pos(&w, b).distance(pivot);
    assert!((d - length).abs() < 0.01, "rod length {d}");
    assert!(p.joint_count() == 1 && p.has_active_joint(b));
}

/// A door: a dynamic box hinged about Y at its left edge.
fn door(w: &mut World, limits: Option<[f32; 2]>, motor: JointMotor) -> EntityId {
    let d = body_box(
        w,
        BodyType::Dynamic,
        Vec3::new(0.5, 1.0, 0.0),
        Quat::IDENTITY,
        Vec3::new(0.5, 1.0, 0.05),
    );
    w.insert(
        d,
        Joint {
            kind: hinge(Vec3::Y, limits, motor),
            anchor: Vec3::new(-0.5, 0.0, 0.0),
            ..Joint::default()
        },
    )
    .unwrap();
    d
}

#[test]
fn hinge_limits_hold_under_large_impulses() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let d = door(&mut w, Some([-0.5, 0.5]), JointMotor::default());
    // A 20 kg door.
    w.get_mut::<Collider>(d).unwrap().density = 100.0;
    step(&mut p, &mut w, 1);
    assert!(p.joint_position(d).unwrap().abs() < 1e-4);
    let mut extreme = 0.0f32;
    for (i, sign) in [1.0f32, -1.0, 1.0, -1.0].into_iter().enumerate() {
        // Slam the free edge: it starts swinging at ~12 rad/s.
        p.apply_impulse_at_point(
            d,
            Vec3::new(0.0, 0.0, 80.0 * sign),
            Vec3::new(1.0, 1.0, 0.0),
        );
        for _ in 0..30 {
            step(&mut p, &mut w, 1);
            let angle = p.joint_position(d).unwrap();
            extreme = extreme.max(angle.abs());
            assert!(
                angle.abs() < 0.5 + 0.05,
                "slam {i}: angle {angle} beyond the limits"
            );
        }
    }
    assert!(extreme > 0.45, "the door reached its limit ({extreme})");
    // The hinge edge stays put.
    let edge = p
        .body_pose(d)
        .map(|(t, r)| t + r * Vec3::new(-0.5, 0.0, 0.0))
        .unwrap();
    assert!(
        edge.distance(Vec3::new(0.0, 1.0, 0.0)) < 0.02,
        "edge at {edge}"
    );

    // An absurd impulse (thousands of rad/s) may overshoot for a step, but
    // the limit recovers quickly and nothing explodes.
    p.apply_impulse_at_point(d, Vec3::new(0.0, 0.0, 1.0e5), Vec3::new(1.0, 1.0, 0.0));
    step(&mut p, &mut w, 20);
    let angle = p.joint_position(d).unwrap();
    assert!(
        angle.is_finite() && angle.abs() < 0.5 + 0.02,
        "recovered to {angle}"
    );
    assert!(pos(&w, d).is_finite());
}

#[test]
fn hinge_motor_reaches_target_velocity() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let d = door(
        &mut w,
        None,
        JointMotor {
            enabled: true,
            target_velocity: 2.0,
            damping: 50.0,
            ..JointMotor::default()
        },
    );
    step(&mut p, &mut w, 60);
    let spin = p.angular_velocity(d).unwrap();
    assert!((spin.y.abs() - 2.0).abs() < 0.1, "angular velocity {spin}");
    assert!(spin.x.abs() < 1e-3 && spin.z.abs() < 1e-3);
}

#[test]
fn slider_limits_and_axis() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let s = body_box(
        &mut w,
        BodyType::Dynamic,
        Vec3::ZERO,
        Quat::IDENTITY,
        Vec3::splat(0.25),
    );
    w.insert(
        s,
        Joint {
            kind: JointKind::Slider {
                axis: Vec3::X,
                limits: Some([0.0, 1.0]),
                motor: JointMotor::default(),
            },
            ..Joint::default()
        },
    )
    .unwrap();
    step(&mut p, &mut w, 1);
    // 0.125 kg: about 12 m/s along X, plus off-axis pushes the joint absorbs.
    p.apply_impulse(s, Vec3::new(1.5, 1.0, -0.8));
    for _ in 0..60 {
        step(&mut p, &mut w, 1);
        let x = p.joint_position(s).unwrap();
        assert!((-0.02..=1.05).contains(&x), "slider at {x}");
    }
    let at = pos(&w, s);
    assert!((at.x - 1.0).abs() < 0.05, "stopped at the far limit: {at}");
    assert!(
        at.y.abs() < 0.02 && at.z.abs() < 0.02,
        "only slides along X: {at}"
    );
}

#[test]
fn fixed_ball_distance_and_spring_joints() {
    let mut w = World::new();
    let mut p = Physics::default();
    // Fixed to the world: does not fall.
    let fixed = bob(&mut w, Vec3::new(0.0, 5.0, 0.0), 0.2);
    w.insert(
        fixed,
        Joint {
            kind: JointKind::Fixed,
            ..Joint::default()
        },
    )
    .unwrap();
    // A second body fixed to the first keeps its offset.
    let rider = bob(&mut w, Vec3::new(1.0, 5.0, 0.0), 0.2);
    w.insert(
        rider,
        Joint {
            kind: JointKind::Fixed,
            target: fixed,
            ..Joint::default()
        },
    )
    .unwrap();
    // Rope of at most 2 m from a world point, released 1.5 m sideways.
    let rope_anchor = Vec3::new(10.0, 5.0, 0.0);
    let rope = bob(&mut w, rope_anchor + Vec3::new(1.5, 0.0, 0.0), 0.1);
    w.insert(
        rope,
        Joint {
            kind: JointKind::Distance { min: 0.0, max: 2.0 },
            target_anchor: rope_anchor,
            ..Joint::default()
        },
    )
    .unwrap();
    // Ball joint: the bob swings but its anchor stays on the pivot.
    let ball_pivot = Vec3::new(-10.0, 5.0, 0.0);
    let swinging = bob(&mut w, ball_pivot + Vec3::new(1.0, 0.0, 0.5), 0.1);
    w.insert(
        swinging,
        Joint {
            kind: JointKind::Ball,
            anchor: ball_pivot - (ball_pivot + Vec3::new(1.0, 0.0, 0.5)),
            ..Joint::default()
        },
    )
    .unwrap();
    // Spring: settles where k (x - rest) = m g.
    let spring_anchor = Vec3::new(20.0, 5.0, 0.0);
    let hanging = bob(&mut w, spring_anchor - Vec3::new(0.0, 1.0, 0.0), 0.1);
    w.get_mut::<RigidBody>(hanging).unwrap().linear_damping = 2.0;
    w.insert(
        hanging,
        Joint {
            kind: JointKind::Spring {
                rest_length: 1.0,
                stiffness: 50.0,
                damping: 1.0,
            },
            target_anchor: spring_anchor,
            ..Joint::default()
        },
    )
    .unwrap();

    let mut max_rope = 0.0f32;
    for _ in 0..600 {
        step(&mut p, &mut w, 1);
        max_rope = max_rope.max(pos(&w, rope).distance(rope_anchor));
        let swing = pos(&w, swinging).distance(ball_pivot);
        assert!((swing - 1.118).abs() < 0.02, "ball joint radius {swing}");
    }
    assert!(pos(&w, fixed).distance(Vec3::new(0.0, 5.0, 0.0)) < 0.01);
    assert!((pos(&w, rider) - pos(&w, fixed) - Vec3::X).length() < 0.02);
    assert!(max_rope < 2.05, "rope stretched to {max_rope}");
    assert!(max_rope > 1.9, "the rope went taut ({max_rope})");
    let mass = p.mass(hanging).unwrap();
    let expected = 1.0 + mass * 9.81 / 50.0;
    let stretch = pos(&w, hanging).distance(spring_anchor);
    assert!(
        (stretch - expected).abs() < 0.02,
        "spring at {stretch}, expected {expected}"
    );
    assert!((p.joint_position(hanging).unwrap() - stretch).abs() < 1e-3);
    assert_eq!(p.joint_position(fixed), Some(0.0));
}

#[test]
fn joints_break_above_their_force() {
    let mut w = World::new();
    let mut p = Physics::default();
    let weak = bob(&mut w, Vec3::new(0.0, 5.0, 0.0), 0.5);
    w.insert(
        weak,
        Joint {
            kind: JointKind::Fixed,
            break_force: 1.0,
            ..Joint::default()
        },
    )
    .unwrap();
    let strong = bob(&mut w, Vec3::new(3.0, 5.0, 0.0), 0.5);
    w.insert(
        strong,
        Joint {
            kind: JointKind::Fixed,
            break_force: 1.0e6,
            ..Joint::default()
        },
    )
    .unwrap();
    // Weight of the bobs: ~0.52 kg * 9.81 = 5.1 N > 1 N.
    step(&mut p, &mut w, 30);
    let breaks = p.drain_joint_breaks();
    assert_eq!(breaks.len(), 1, "{breaks:?}");
    assert_eq!(breaks[0].joint, weak);
    assert_eq!(breaks[0].body, weak);
    assert!(!breaks[0].other.is_valid());
    assert!(
        !w.has::<Joint>(weak),
        "the broken joint is removed from the entity"
    );
    assert!(w.has::<Joint>(strong));
    assert!(pos(&w, weak).y < 4.0, "the freed body falls");
    assert!((pos(&w, strong).y - 5.0).abs() < 0.01);
    assert_eq!(p.joint_count(), 1);
}

#[test]
fn joints_survive_either_side_disappearing() {
    let mut w = World::new();
    let mut p = Physics::default();
    let a = bob(&mut w, Vec3::new(0.0, 5.0, 0.0), 0.2);
    let b = bob(&mut w, Vec3::new(1.0, 5.0, 0.0), 0.2);
    w.insert(
        a,
        Joint {
            kind: JointKind::Ball,
            target: b,
            ..Joint::default()
        },
    )
    .unwrap();
    step(&mut p, &mut w, 5);
    assert!(p.has_active_joint(a));
    // Target destroyed: the joint goes dormant without a diagnostic.
    w.despawn(b).unwrap();
    step(&mut p, &mut w, 5);
    assert!(!p.has_active_joint(a));
    assert_eq!(p.joint_count(), 0);
    assert!(p.drain_diagnostics().is_empty());
    assert_eq!(p.joint_position(a), None);

    // A new joint whose own body goes away.
    let c = bob(&mut w, Vec3::new(5.0, 5.0, 0.0), 0.2);
    w.insert(
        c,
        Joint {
            kind: JointKind::Ball,
            target: a,
            ..Joint::default()
        },
    )
    .unwrap();
    step(&mut p, &mut w, 2);
    assert!(p.has_active_joint(c));
    w.remove::<RigidBody>(c);
    step(&mut p, &mut w, 2);
    assert!(!p.has_active_joint(c));
    let diags = p.drain_diagnostics();
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert!(diags[0].contains("no rigid body"));
    step(&mut p, &mut w, 10);
    assert!(p.drain_diagnostics().is_empty(), "reported once");

    // Rebuilding a body (authored change) re-creates its joints.
    w.insert(c, RigidBody::default()).unwrap();
    step(&mut p, &mut w, 1);
    assert!(p.has_active_joint(c));
    w.get_mut::<RigidBody>(a).unwrap().gravity_scale = 0.5;
    step(&mut p, &mut w, 1);
    assert!(p.has_active_joint(c), "joint survives the target's rebuild");
}

#[test]
fn invalid_joints_are_reported_not_simulated() {
    let mut w = World::new();
    let mut p = Physics::default();
    let a = bob(&mut w, Vec3::ZERO, 0.2);
    let bad = [
        JointKind::Hinge {
            axis: Vec3::ZERO,
            limits: None,
            motor: JointMotor::default(),
        },
        JointKind::Hinge {
            axis: Vec3::Y,
            limits: Some([1.0, -1.0]),
            motor: JointMotor::default(),
        },
        JointKind::Slider {
            axis: Vec3::new(f32::NAN, 0.0, 0.0),
            limits: None,
            motor: JointMotor::default(),
        },
        JointKind::Distance { min: 2.0, max: 1.0 },
        JointKind::Spring {
            rest_length: -1.0,
            stiffness: 1.0,
            damping: 0.0,
        },
    ];
    for kind in bad {
        w.insert(
            a,
            Joint {
                kind,
                ..Joint::default()
            },
        )
        .unwrap();
        step(&mut p, &mut w, 1);
        assert_eq!(p.joint_count(), 0, "{kind:?}");
        assert_eq!(p.drain_diagnostics().len(), 1, "{kind:?}");
    }
    // Joining a body to itself.
    w.insert(
        a,
        Joint {
            target: a,
            ..Joint::default()
        },
    )
    .unwrap();
    step(&mut p, &mut w, 1);
    assert_eq!(p.joint_count(), 0);
    assert!(p.drain_diagnostics()[0].contains("itself"));
    // A NaN break force.
    w.insert(
        a,
        Joint {
            break_force: f32::NAN,
            ..Joint::default()
        },
    )
    .unwrap();
    step(&mut p, &mut w, 1);
    assert_eq!(p.joint_count(), 0);
    // Fixing it makes the joint appear.
    w.insert(a, Joint::default()).unwrap();
    step(&mut p, &mut w, 1);
    assert_eq!(p.joint_count(), 1);
    assert!(pos(&w, a).length() < PI, "no explosion");
}

#[test]
fn pooling_a_jointed_body_is_silent_and_resumes() {
    // Pools deactivate whole objects routinely; a jointed body (or the body
    // it hangs from) going inactive is not a configuration error.
    let mut w = World::new();
    let mut p = Physics::default();
    let anchor = bob(&mut w, Vec3::new(0.0, 5.0, 0.0), 0.1);
    w.get_mut::<RigidBody>(anchor).unwrap().body_type = BodyType::Fixed;
    let b = bob(&mut w, Vec3::new(1.0, 5.0, 0.0), 0.1);
    w.insert(
        b,
        Joint {
            kind: JointKind::Ball,
            target: anchor,
            anchor: Vec3::new(-1.0, 0.0, 0.0),
            ..Joint::default()
        },
    )
    .unwrap();
    step(&mut p, &mut w, 5);
    assert!(p.has_active_joint(b));
    assert!(p.drain_diagnostics().is_empty());

    // The jointed body itself goes back to the pool.
    w.set_active(b, false).unwrap();
    step(&mut p, &mut w, 5);
    assert!(!p.has_active_joint(b));
    let diagnostics = p.drain_diagnostics();
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    w.set_active(b, true).unwrap();
    step(&mut p, &mut w, 5);
    assert!(p.has_active_joint(b), "the joint resumes on reactivation");

    // The target goes inactive instead.
    w.set_active(anchor, false).unwrap();
    step(&mut p, &mut w, 5);
    assert!(!p.has_active_joint(b));
    let diagnostics = p.drain_diagnostics();
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    w.set_active(anchor, true).unwrap();
    step(&mut p, &mut w, 5);
    assert!(p.has_active_joint(b));
    // The rod length is kept across both pauses.
    assert!((pos(&w, b).distance(pos(&w, anchor)) - 1.0).abs() < 0.05);
}
