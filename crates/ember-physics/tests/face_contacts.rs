//! Overlaps that leave through a flat face of a cuboid or a cylinder (a
//! tilted barrel or cone resting on a box, a barrel's rim on another's cap)
//! or between two crossing cylinder sides. The patched parry
//! (`third_party/README.md`) certifies their depth and normal exactly
//! instead of running EPA (several µs a pair on round shapes); they must
//! match the analytic answer where there is one and agree with EPA
//! everywhere.

use rapier3d::parry::math::{Pose, Rotation, Vector};
use rapier3d::parry::query::details::contact_manifold_pfm_pfm;
use rapier3d::parry::query::{ContactManifold, DefaultQueryDispatcher, PersistentQueryDispatcher};
use rapier3d::parry::shape::{Cone, ConvexPolyhedron, Cuboid, Cylinder, Shape};

/// The deepest contact of a manifold (its normal and distance), if any.
fn deepest(m: &ContactManifold<(), ()>) -> Option<(Vector, f32)> {
    m.points
        .iter()
        .map(|p| p.dist)
        .min_by(|a, b| a.total_cmp(b))
        .map(|d| (m.local_n1, d))
}

/// The manifold the dispatcher (and so rapier) computes.
fn dispatched(pos12: &Pose, s1: &dyn Shape, s2: &dyn Shape) -> ContactManifold<(), ()> {
    let mut m = ContactManifold::new();
    DefaultQueryDispatcher
        .contact_manifold_convex_convex(pos12, s1, s2, None, None, 0.02, &mut m)
        .unwrap();
    m
}

/// The manifold of GJK and EPA alone (parry's generic path).
fn through_epa(pos12: &Pose, s1: &dyn Shape, s2: &dyn Shape) -> ContactManifold<(), ()> {
    let (pfm1, r1) = s1.as_polygonal_feature_map().unwrap();
    let (pfm2, r2) = s2.as_polygonal_feature_map().unwrap();
    let mut m = ContactManifold::new();
    contact_manifold_pfm_pfm(pos12, pfm1, r1, None, pfm2, r2, None, 0.02, &mut m);
    m
}

#[test]
fn a_tilted_barrel_on_a_box_has_the_exact_depth() {
    let floor = Cuboid::new(Vector::new(5.0, 0.5, 5.0));
    let barrel = Cylinder::new(1.0, 0.5);
    let mut checked = 0;
    for i in 0..200 {
        let tilt = i as f32 * 0.0075; // 0 to ~86°
        // GJK takes overlaps shallower than about a millimetre for touching.
        let depth = 0.01 + (i % 7) as f32 * 0.02;
        let rotation = Rotation::from_rotation_y(i as f32) * Rotation::from_rotation_x(tilt);
        // The lowest point of a tilted cylinder is on its lower rim.
        let reach = barrel.half_height * tilt.cos() + barrel.radius * tilt.sin();
        let at = Vector::new(
            (i % 5) as f32 - 2.0,
            0.5 + reach - depth,
            (i % 3) as f32 - 1.0,
        );
        let pos = Pose::from_parts(at, rotation);
        // Box first: the normal is the box's top face.
        let m = dispatched(&pos, &floor, &barrel);
        let (n, dist) = deepest(&m).unwrap();
        assert!(
            (dist + depth).abs() < 1e-5,
            "tilt {tilt}: {dist} vs -{depth}"
        );
        assert!((n - Vector::Y).length() < 1e-6, "tilt {tilt}: normal {n}");
        // Barrel first: the same contact, seen from the barrel.
        let m = dispatched(&pos.inverse(), &barrel, &floor);
        let (n, dist) = deepest(&m).unwrap();
        assert!(
            (dist + depth).abs() < 1e-5,
            "tilt {tilt}: {dist} vs -{depth}"
        );
        assert!(
            (n - rotation.inverse() * -Vector::Y).length() < 1e-5,
            "tilt {tilt}: normal {n}"
        );
        // EPA gets about the same depth.
        let (_, dist_ref) = deepest(&through_epa(&pos, &floor, &barrel)).unwrap();
        assert!(
            (dist - dist_ref).abs() < 1e-3,
            "tilt {tilt}: EPA {dist_ref}"
        );
        checked += 1;
    }
    assert_eq!(checked, 200);
}

#[test]
fn crossing_barrels_have_the_exact_depth() {
    let upright = Cylinder::new(1.0, 0.5);
    let lying = Cylinder::new(0.8, 0.4);
    for i in 0..200 {
        // The lying barrel's axis turns from 15° to 165° off the X axis.
        let turn = 0.26 + i as f32 * 0.0131;
        let rotation = Rotation::from_rotation_y(turn)
            * Rotation::from_rotation_z(std::f32::consts::FRAC_PI_2);
        let axis = rotation * Vector::Y;
        // The common perpendicular of the two axes, and how far apart they are.
        let normal = Vector::Y.cross(axis).normalize();
        let depth = 0.01 + (i % 9) as f32 * 0.03;
        let at = normal * (0.9 - depth) + Vector::Y * ((i % 5) as f32 * 0.1 - 0.2);
        let pos = Pose::from_parts(at, rotation);
        let m = dispatched(&pos, &upright, &lying);
        let (n, dist) = deepest(&m).unwrap();
        assert!(
            (dist + depth).abs() < 1e-5,
            "turn {turn}: {dist} vs -{depth}"
        );
        assert!(
            (n - normal).length() < 1e-5,
            "turn {turn}: normal {n} vs {normal}"
        );
        let (n_ref, dist_ref) = deepest(&through_epa(&pos, &upright, &lying)).unwrap();
        assert!(
            (dist - dist_ref).abs() < 1e-3,
            "turn {turn}: EPA {dist_ref}"
        );
        assert!(n.dot(n_ref) > 0.999, "turn {turn}: EPA normal {n_ref}");
    }
}

/// A rough rock: a convex hull of a dozen points.
fn rock() -> ConvexPolyhedron {
    let points: Vec<Vector> = (0..12)
        .map(|i| {
            let a = i as f32 * 2.4;
            let b = (i as f32 * 0.7).sin();
            Vector::new(a.cos() * 0.6, b * 0.5, a.sin() * 0.45)
        })
        .collect();
    ConvexPolyhedron::from_convex_hull(&points).unwrap()
}

#[test]
fn overlaps_through_flat_faces_agree_with_epa() {
    let mut seed = 7u32;
    let mut rnd = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as f32 / 16_777_216.0
    };
    let rock = rock();
    for pair in 0..6 {
        // Overlaps compared, how many of them were certified (their contact
        // differs from EPA's, which it replaces), the largest depth difference
        // and the smallest cosine between the normals.
        let (mut compared, mut certified, mut worst, mut worst_n) = (0, 0, 0.0f32, 1.0f32);
        for _ in 0..3000 {
            let cuboid = Cuboid::new(Vector::new(0.2 + rnd(), 0.2 + rnd(), 0.2 + rnd()));
            let cylinder = Cylinder::new(0.2 + rnd(), 0.2 + rnd() * 0.8);
            let other = Cylinder::new(0.2 + rnd(), 0.2 + rnd() * 0.8);
            let cone = Cone::new(0.2 + rnd(), 0.2 + rnd() * 0.8);
            let (s1, s2): (&dyn Shape, &dyn Shape) = match pair {
                0 => (&cuboid, &cylinder),
                1 => (&cylinder, &cuboid),
                2 => (&cylinder, &other),
                3 => (&cuboid, &cone),
                4 => (&cone, &cylinder),
                _ => (&rock, &cylinder),
            };
            let axis = Vector::new(rnd() - 0.5, rnd() - 0.5, rnd() - 0.5).normalize_or(Vector::X);
            let rotation = Rotation::from_axis_angle(axis, rnd() * std::f32::consts::TAU);
            let dir = Vector::new(rnd() - 0.5, rnd() - 0.5, rnd() - 0.5).normalize_or(Vector::Y);
            // Half deep anywhere, half just overlapping along `dir` (resting
            // contacts, where faces certify most).
            let reach = s1.compute_local_aabb().half_extents().dot(dir.abs())
                + s2.compute_local_aabb()
                    .half_extents()
                    .dot((rotation.inverse() * dir).abs());
            let t = if rnd() < 0.5 {
                rnd() * 1.6
            } else {
                reach * (1.0 - rnd() * 0.15)
            };
            let pos = Pose::from_parts(dir * t, rotation);
            let exact = dispatched(&pos, s1, s2);
            let reference = through_epa(&pos, s1, s2);
            let (Some((n, dist)), Some((n_ref, dist_ref))) = (deepest(&exact), deepest(&reference))
            else {
                continue;
            };
            if dist_ref >= 0.0 {
                // Apart: both went through GJK alone.
                assert_eq!(dist.to_bits(), dist_ref.to_bits(), "{pos:?}");
                continue;
            }
            compared += 1;
            if dist.to_bits() != dist_ref.to_bits() || n != n_ref {
                certified += 1;
            }
            worst = worst.max((dist - dist_ref).abs());
            worst_n = worst_n.min(n.dot(n_ref));
        }
        // EPA's own tolerance on a round side is about 1e-5 m (more where it
        // stops iterating), so they agree to well under a millimetre.
        assert!(
            compared > 800 && certified > 25,
            "pair {pair}: {compared} overlaps, {certified} certified"
        );
        assert!(worst < 1e-3, "pair {pair}: depths differ by {worst}");
        assert!(worst_n > 0.9999, "pair {pair}: normals at cosine {worst_n}");
    }
}
