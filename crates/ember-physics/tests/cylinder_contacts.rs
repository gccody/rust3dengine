//! Contacts between cylinders with parallel axes. The patched parry
//! (`third_party/README.md`) computes them exactly instead of through GJK
//! and EPA (which spent ~40 µs a deeply overlapping pair); they must agree
//! with what GJK and EPA find, and upright cylinders must still stack and
//! a pile of them come apart.

mod common;

use common::{body_box, step};
use ember_core::glam::{Quat, Vec3};
use ember_core::{BodyType, Collider, ColliderShape, RigidBody, Transform, World};
use ember_physics::Physics;
use rapier3d::parry::math::{Pose, Rotation, Vector};
use rapier3d::parry::query::details::contact_manifold_pfm_pfm;
use rapier3d::parry::query::{ContactManifold, DefaultQueryDispatcher, PersistentQueryDispatcher};
use rapier3d::parry::shape::Cylinder;

/// The deepest contact of a manifold (its normal and distance), if any.
fn deepest(m: &ContactManifold<(), ()>) -> Option<(Vector, f32)> {
    m.points
        .iter()
        .map(|p| p.dist)
        .min_by(|a, b| a.total_cmp(b))
        .map(|d| (m.local_n1, d))
}

#[test]
fn parallel_cylinders_match_gjk_and_epa() {
    let prediction = 0.02;
    let mut seed = 99u32;
    let mut rnd = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as f32 / 16_777_216.0
    };
    let (mut compared, mut separated) = (0, 0);
    for i in 0..4000 {
        let c1 = Cylinder::new(0.2 + rnd(), 0.2 + rnd() * 0.8);
        let c2 = Cylinder::new(0.2 + rnd(), 0.2 + rnd() * 0.8);
        // Anywhere from deeply inside to just out of reach, upright or
        // upside down, turned about the shared axis.
        let reach = Vector::new(c1.radius + c2.radius, c1.half_height + c2.half_height, 0.0);
        let at = Vector::new(
            (rnd() * 2.0 - 1.0) * reach.x * 1.05,
            (rnd() * 2.0 - 1.0) * reach.y * 1.05,
            (rnd() * 2.0 - 1.0) * reach.x * 0.5,
        );
        let spin = Rotation::from_rotation_y(rnd() * std::f32::consts::TAU);
        let rotation = if i % 3 == 0 {
            spin * Rotation::from_rotation_x(std::f32::consts::PI)
        } else {
            spin
        };
        let pos12 = Pose::from_parts(at, rotation);
        let mut exact = ContactManifold::<(), ()>::new();
        DefaultQueryDispatcher
            .contact_manifold_convex_convex(&pos12, &c1, &c2, None, None, prediction, &mut exact)
            .unwrap();
        let mut reference = ContactManifold::<(), ()>::new();
        contact_manifold_pfm_pfm(
            &pos12,
            &c1,
            0.0,
            None,
            &c2,
            0.0,
            None,
            prediction,
            &mut reference,
        );
        // Skip the ambiguous places: two ways out about as deep, or right at
        // the edge of the prediction distance.
        let d = (at.x * at.x + at.z * at.z).sqrt();
        let (side, cap) = (reach.x - d, reach.y - at.y.abs());
        if (side - cap).abs() < 1e-3 || side.abs() < 1e-3 || cap.abs() < 1e-3 {
            continue;
        }
        // The exact answer: out through the side (along the line between
        // the axes) or through a cap, whichever is shallower.
        let expected = if side.min(cap) < -prediction {
            None
        } else if side < cap {
            Some((Vector::new(at.x / d, 0.0, at.z / d), -side))
        } else {
            Some((Vector::Y * at.y.signum(), -cap))
        };
        match (deepest(&exact), deepest(&reference), expected) {
            (Some((n, dist)), Some((n_ref, dist_ref)), Some((n_true, dist_true))) => {
                compared += 1;
                if side > 0.0 && cap > 0.0 {
                    // Overlapping: the way out is exact.
                    assert!(
                        (dist - dist_true).abs() < 1e-5,
                        "{pos12:?}: depth {dist} vs {dist_true}"
                    );
                    assert!(
                        (n - n_true).length() < 1e-5,
                        "{pos12:?}: normal {n} vs {n_true}"
                    );
                }
                // GJK and EPA find about the same depth. (Not always the same
                // normal: EPA stops after 100 iterations on the round side,
                // and near the axis a turned normal barely changes the depth.)
                assert!(
                    (dist - dist_ref).abs() < 1e-3,
                    "{pos12:?}: depth {dist} vs {dist_ref}"
                );
                assert!(n.dot(n_ref) > 0.0, "{pos12:?}: normal {n} vs {n_ref}");
                assert!(
                    exact.points.len() >= 2,
                    "{pos12:?}: {} points",
                    exact.points.len()
                );
            }
            (None, None, None) => separated += 1,
            (a, b, _) => {
                // Only within the prediction's tolerance of touching, or
                // diagonally apart (rims closest), which GJK handles alike.
                let gap = a.or(b).map_or(0.0, |(_, d)| d);
                assert!(
                    gap > prediction - 1e-3 || (side < 0.0 && cap < 0.0),
                    "{pos12:?}: exact {a:?}, gjk/epa {b:?}"
                );
            }
        }
    }
    assert!(
        compared > 2000 && separated > 50,
        "{compared} compared, {separated} apart"
    );
}

/// A cylinder body standing upright at `at`.
fn cylinder(w: &mut World, at: Vec3, rotation: Quat) -> ember_core::EntityId {
    let b = w.spawn();
    w.insert(b, Transform::from_translation(at).with_rotation(rotation))
        .unwrap();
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
            shape: ColliderShape::Cylinder {
                half_height: 0.5,
                radius: 0.4,
            },
            friction: 1.0,
            ..Collider::default()
        },
    )
    .unwrap();
    b
}

#[test]
fn upright_cylinders_stack_and_a_pile_comes_apart() {
    // A tower of five barrels on a floor stands.
    let mut w = World::new();
    body_box(
        &mut w,
        BodyType::Fixed,
        Vec3::new(0.0, -0.5, 0.0),
        Quat::IDENTITY,
        Vec3::new(20.0, 0.5, 20.0),
    );
    let tower: Vec<_> = (0..5)
        .map(|i| {
            cylinder(
                &mut w,
                Vec3::new(0.0, 0.5 + i as f32 * 1.0, 0.0),
                Quat::IDENTITY,
            )
        })
        .collect();
    let mut p = Physics::default();
    step(&mut p, &mut w, 240);
    for (i, &b) in tower.iter().enumerate() {
        let t = *w.get::<Transform>(b).unwrap();
        let expected = 0.5 + i as f32;
        assert!(
            (t.translation - Vec3::new(0.0, expected, 0.0)).length() < 0.01,
            "barrel {i} at {}",
            t.translation
        );
        assert!((t.rotation * Vec3::Y).y > 0.999, "barrel {i} tipped");
    }
    // Sixty barrels spawned into one spot (all axes parallel) separate
    // within a few steps and stay on the floor.
    let mut w = World::new();
    body_box(
        &mut w,
        BodyType::Fixed,
        Vec3::new(0.0, -0.5, 0.0),
        Quat::IDENTITY,
        Vec3::new(20.0, 0.5, 20.0),
    );
    let mut seed = 3u32;
    let mut rnd = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as f32 / 16_777_216.0
    };
    let pile: Vec<_> = (0..60)
        .map(|_| {
            let at = Vec3::new(rnd() * 0.3, 2.0 + rnd() * 0.3, rnd() * 0.3);
            cylinder(&mut w, at, Quat::IDENTITY)
        })
        .collect();
    let mut p = Physics::default();
    step(&mut p, &mut w, 1);
    let first = p.contact_pair_count();
    step(&mut p, &mut w, 3);
    let after = p.contact_pair_count();
    assert!(
        first > 1500 && after * 5 < first,
        "{first} -> {after} pairs"
    );
    step(&mut p, &mut w, 300);
    for &b in &pile {
        let at = w.get::<Transform>(b).unwrap().translation;
        assert!(at.y > 0.3 && at.x.abs() < 20.0 && at.z.abs() < 20.0, "{at}");
    }
}
