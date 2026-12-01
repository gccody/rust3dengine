//! Collision layers and masks (contacts, sensors, every query type), shape
//! casts, overlaps, collider rotation offsets and contact impact data.

mod common;

use std::f32::consts::FRAC_PI_4;

use common::*;
use ember_core::glam::{Quat, Vec3};
use ember_core::{BodyType, Collider, ColliderShape, EntityId, RigidBody, Transform, World};
use ember_physics::{Physics, QueryOptions, QueryShape};

fn set_layers(w: &mut World, id: EntityId, layers: u32, mask: u32) {
    let mut c = *w.get::<Collider>(id).unwrap();
    c.layers = layers;
    c.mask = mask;
    w.insert(id, c).unwrap();
}

/// Two colliders interact iff each one's layers intersect the other's mask.
fn should_touch(a: (u32, u32), b: (u32, u32)) -> bool {
    a.0 & b.1 != 0 && b.0 & a.1 != 0
}

const CASES: [((u32, u32), (u32, u32)); 7] = [
    ((1, u32::MAX), (1, u32::MAX)),
    ((2, 2), (4, 4)),
    ((2, 4), (4, 2)),
    ((2, 4), (4, 4)),
    ((2, u32::MAX), (4, 1)),
    ((2, 0), (2, u32::MAX)),
    ((6, 4), (4, 2)),
];

#[test]
fn layer_mask_truth_table_for_contacts() {
    for (ball_lm, floor_lm) in CASES {
        let mut w = World::new();
        let mut p = Physics::default();
        let f = floor(&mut w);
        let b = ball(&mut w, Vec3::new(0.0, 1.0, 0.0));
        set_layers(&mut w, f, floor_lm.0, floor_lm.1);
        set_layers(&mut w, b, ball_lm.0, ball_lm.1);
        let events = step(&mut p, &mut w, 90);
        let expected = should_touch(ball_lm, floor_lm);
        let y = pos(&w, b).y;
        assert_eq!(
            (y - 0.5).abs() < 0.05,
            expected,
            "ball {ball_lm:?} vs floor {floor_lm:?}: y = {y}"
        );
        assert_eq!(
            events.iter().any(|e| e.started),
            expected,
            "collision event for {ball_lm:?} vs {floor_lm:?}"
        );
    }
}

#[test]
fn layer_mask_truth_table_for_sensors() {
    for (ball_lm, zone_lm) in CASES {
        let mut w = World::new();
        let mut p = Physics::new(Vec3::ZERO);
        let zone = body_box(
            &mut w,
            BodyType::Fixed,
            Vec3::ZERO,
            Quat::IDENTITY,
            Vec3::splat(2.0),
        );
        w.get_mut::<Collider>(zone).unwrap().is_sensor = true;
        set_layers(&mut w, zone, zone_lm.0, zone_lm.1);
        let b = ball(&mut w, Vec3::new(5.0, 0.0, 0.0));
        set_layers(&mut w, b, ball_lm.0, ball_lm.1);
        w.insert(
            b,
            ember_core::Velocity {
                linear: Vec3::new(-12.0, 0.0, 0.0),
                angular: Vec3::ZERO,
            },
        )
        .unwrap();
        let events = step(&mut p, &mut w, 60);
        let entered = events.iter().any(|e| e.started && e.sensor);
        assert_eq!(
            entered,
            should_touch(ball_lm, zone_lm),
            "ball {ball_lm:?} vs sensor {zone_lm:?}"
        );
        assert!(pos(&w, b).x < -2.0, "sensors never block");
    }
}

/// Three fixed boxes on layers 1, 2 and 4 stacked along -Y under a probe.
fn layered_targets(w: &mut World) -> [EntityId; 3] {
    let mut ids = [EntityId::INVALID; 3];
    for (i, layer) in [1u32, 2, 4].into_iter().enumerate() {
        let id = body_box(
            w,
            BodyType::Fixed,
            Vec3::new(0.0, -(i as f32) * 3.0, 0.0),
            Quat::IDENTITY,
            Vec3::splat(0.5),
        );
        set_layers(w, id, layer, u32::MAX);
        ids[i] = id;
    }
    ids
}

#[test]
fn every_query_type_respects_the_mask() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let targets = layered_targets(&mut w);
    w.update_global_transforms();
    p.sync_from_world(&w);

    let origin = Vec3::new(0.0, 5.0, 0.0);
    let down = Vec3::NEG_Y;
    let shapes = [
        QueryShape::Sphere { radius: 0.2 },
        QueryShape::Box {
            half_extents: Vec3::splat(0.2),
        },
        QueryShape::Capsule {
            half_height: 0.2,
            radius: 0.1,
        },
    ];
    for mask in 0u32..8 {
        let options = QueryOptions::masked(mask);
        let selected: Vec<EntityId> = (0..3)
            .filter(|i| mask & (1 << i) != 0)
            .map(|i| targets[i])
            .collect();
        let first = selected.first().copied();

        let ray = p
            .raycast_with(origin, down, 100.0, &options)
            .map(|h| h.entity);
        assert_eq!(ray, first, "raycast mask {mask:#b}");
        let all: Vec<EntityId> = p
            .raycast_all_with(origin, down, 100.0, &options)
            .iter()
            .map(|h| h.entity)
            .collect();
        assert_eq!(all, selected, "raycast_all mask {mask:#b}");
        for shape in shapes {
            let cast = p
                .shape_cast(shape, origin, Quat::IDENTITY, down, 100.0, &options)
                .map(|h| h.entity);
            assert_eq!(cast, first, "{shape:?} cast mask {mask:#b}");
            // A tall overlap volume covering all three boxes.
            let tall = match shape {
                QueryShape::Sphere { .. } => QueryShape::Sphere { radius: 4.0 },
                QueryShape::Box { .. } => QueryShape::Box {
                    half_extents: Vec3::new(0.2, 4.0, 0.2),
                },
                QueryShape::Capsule { .. } => QueryShape::Capsule {
                    half_height: 3.5,
                    radius: 0.2,
                },
            };
            let hits = p.overlap(tall, Vec3::new(0.0, -3.0, 0.0), Quat::IDENTITY, &options);
            assert_eq!(hits, selected, "{tall:?} overlap mask {mask:#b}");
        }
    }
}

#[test]
fn queries_skip_sensors_unless_asked_and_honour_exclude() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let [a, b, _] = layered_targets(&mut w);
    w.get_mut::<Collider>(a).unwrap().is_sensor = true;
    w.update_global_transforms();
    p.sync_from_world(&w);
    let origin = Vec3::new(0.0, 5.0, 0.0);
    let hit = p.raycast_with(origin, Vec3::NEG_Y, 100.0, &QueryOptions::default());
    assert_eq!(hit.map(|h| h.entity), Some(b), "sensors are skipped");
    let with_sensors = QueryOptions {
        include_sensors: true,
        ..QueryOptions::default()
    };
    let hit = p.raycast_with(origin, Vec3::NEG_Y, 100.0, &with_sensors);
    assert_eq!(hit.map(|h| h.entity), Some(a));
    let excluding = QueryOptions {
        exclude: Some(b),
        ..QueryOptions::default()
    };
    let hit = p.raycast_with(origin, Vec3::NEG_Y, 100.0, &excluding);
    assert_ne!(hit.map(|h| h.entity), Some(b));
}

#[test]
fn shape_cast_time_of_impact_against_rotated_box() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    // A unit-half-extent box rotated 45 degrees about Z: its top edge is at
    // y = sqrt(2).
    let target = body_box(
        &mut w,
        BodyType::Fixed,
        Vec3::ZERO,
        Quat::from_rotation_z(FRAC_PI_4),
        Vec3::ONE,
    );
    w.update_global_transforms();
    p.sync_from_world(&w);
    let top = 2f32.sqrt();
    let origin = Vec3::new(0.0, 5.0, 0.0);
    let options = QueryOptions::default();
    let cases = [
        (QueryShape::Sphere { radius: 0.5 }, 0.5),
        (
            QueryShape::Box {
                half_extents: Vec3::splat(0.5),
            },
            0.5,
        ),
        (
            QueryShape::Capsule {
                half_height: 0.5,
                radius: 0.25,
            },
            0.75,
        ),
    ];
    for (shape, bottom) in cases {
        let hit = p
            .shape_cast(shape, origin, Quat::IDENTITY, Vec3::NEG_Y, 10.0, &options)
            .unwrap_or_else(|| panic!("{shape:?} must hit"));
        let expected = 5.0 - bottom - top;
        assert!(
            (hit.distance - expected).abs() < 1e-3,
            "{shape:?}: toi {} expected {expected}",
            hit.distance
        );
        assert_eq!(hit.entity, target);
        assert!((hit.point.y - top).abs() < 1e-2, "{:?}", hit.point);
        assert!(hit.normal.y > 0.99, "edge normal {:?}", hit.normal);
    }
    // Too short to reach, and degenerate input.
    assert!(
        p.shape_cast(
            QueryShape::Sphere { radius: 0.5 },
            origin,
            Quat::IDENTITY,
            Vec3::NEG_Y,
            2.0,
            &options
        )
        .is_none()
    );
    for bad in [
        QueryShape::Sphere { radius: 0.0 },
        QueryShape::Sphere { radius: f32::NAN },
        QueryShape::Box {
            half_extents: Vec3::new(1.0, -1.0, 1.0),
        },
        QueryShape::Capsule {
            half_height: -1.0,
            radius: 0.5,
        },
    ] {
        assert!(
            p.shape_cast(bad, origin, Quat::IDENTITY, Vec3::NEG_Y, 10.0, &options)
                .is_none()
        );
        assert!(
            p.overlap(bad, Vec3::ZERO, Quat::IDENTITY, &options)
                .is_empty()
        );
    }
    let sphere = QueryShape::Sphere { radius: 0.5 };
    assert!(
        p.shape_cast(
            sphere,
            origin,
            Quat::from_xyzw(0.0, 0.0, 0.0, 0.0),
            Vec3::NEG_Y,
            10.0,
            &options
        )
        .is_none()
    );
    assert!(
        p.shape_cast(sphere, origin, Quat::IDENTITY, Vec3::ZERO, 10.0, &options)
            .is_none()
    );
    // Starting inside the box hits at distance zero.
    let inside = p
        .shape_cast(sphere, Vec3::ZERO, Quat::IDENTITY, Vec3::X, 10.0, &options)
        .unwrap();
    assert_eq!(inside.distance, 0.0);
}

#[test]
fn rotated_box_overlap_and_cast_with_query_rotation() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let target = body_box(
        &mut w,
        BodyType::Fixed,
        Vec3::new(0.0, 0.0, 0.0),
        Quat::IDENTITY,
        Vec3::splat(0.5),
    );
    w.update_global_transforms();
    p.sync_from_world(&w);
    let options = QueryOptions::default();
    // A long thin box at x = 1.5 misses unless it is rotated to point at
    // the target.
    let stick = QueryShape::Box {
        half_extents: Vec3::new(0.05, 1.2, 0.05),
    };
    let at = Vec3::new(1.5, 0.0, 0.0);
    assert!(p.overlap(stick, at, Quat::IDENTITY, &options).is_empty());
    let rotated = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
    assert_eq!(p.overlap(stick, at, rotated, &options), vec![target]);
    let capsule = QueryShape::Capsule {
        half_height: 1.0,
        radius: 0.1,
    };
    assert_eq!(p.overlap(capsule, at, rotated, &options), vec![target]);
}

#[test]
fn collider_rotation_offset_turns_the_shape() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let bar = w.spawn();
    w.insert(bar, Transform::default()).unwrap();
    w.insert(
        bar,
        RigidBody {
            body_type: BodyType::Fixed,
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.insert(
        bar,
        Collider {
            shape: ColliderShape::Capsule {
                half_height: 1.0,
                radius: 0.25,
            },
            offset: Vec3::new(0.0, 1.0, 0.0),
            rotation: Quat::from_rotation_z(std::f32::consts::FRAC_PI_2),
            ..Collider::default()
        },
    )
    .unwrap();
    w.update_global_transforms();
    p.sync_from_world(&w);
    // Lying along X at height 1: a ray at x = 1 hits its top at y = 1.25.
    let hit = p
        .raycast(Vec3::new(1.0, 5.0, 0.0), Vec3::NEG_Y, 10.0, None)
        .expect("rotated capsule is hit");
    assert!((hit.point.y - 1.25).abs() < 1e-3, "{:?}", hit.point);
    assert!(
        p.raycast(Vec3::new(0.0, 5.0, 1.0), Vec3::NEG_Y, 10.0, None)
            .is_none()
    );
    // Rotating the entity also rotates the offset.
    w.get_mut::<Transform>(bar).unwrap().rotation =
        Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
    step(&mut p, &mut w, 1);
    let hit = p
        .raycast(Vec3::new(0.0, 5.0, 1.0), Vec3::NEG_Y, 10.0, None)
        .expect("capsule now along Z");
    assert!((hit.point.y - 1.25).abs() < 1e-3);
}

#[test]
fn contact_impacts_report_point_normal_and_impulse() {
    let mut w = World::new();
    let mut p = Physics::default();
    let f = floor(&mut w);
    let b = ball(&mut w, Vec3::new(0.0, 3.0, 0.0));
    let mut impacts = Vec::new();
    for _ in 0..120 {
        step(&mut p, &mut w, 1);
        impacts.extend(p.drain_impacts());
    }
    let first = impacts
        .iter()
        .find(|i| (i.body_a == b && i.body_b == f) || (i.body_a == f && i.body_b == b))
        .expect("the ball's landing is reported");
    assert!(first.impulse > 0.0, "a falling ball lands with an impulse");
    // About m * v: mass 0.52 kg (unit density), v = sqrt(2 g 2.5) ~ 7 m/s.
    assert!(first.impulse < 10.0, "impulse {}", first.impulse);
    assert!(first.point.y.abs() < 0.1, "point {:?}", first.point);
    // The normal points from collider a towards collider b.
    let up_towards_b = if first.body_b == b { 1.0 } else { -1.0 };
    assert!(
        first.normal.y * up_towards_b > 0.99,
        "normal {:?}",
        first.normal
    );
    for i in &impacts {
        assert!(i.impulse >= 0.0 && i.impulse.is_finite());
        assert!((i.normal.length() - 1.0).abs() < 1e-3);
    }
    // Resting contact does not keep reporting impacts.
    step(&mut p, &mut w, 60);
    p.drain_impacts();
    step(&mut p, &mut w, 60);
    assert!(p.drain_impacts().is_empty(), "no impacts while resting");
}

#[test]
fn contact_force_threshold_filters_soft_touches() {
    let run = |threshold: f32| {
        let mut w = World::new();
        let mut p = Physics::default();
        let f = floor(&mut w);
        w.get_mut::<Collider>(f).unwrap().contact_force_threshold = threshold;
        let b = ball(&mut w, Vec3::new(0.0, 0.6, 0.0));
        w.get_mut::<Collider>(b).unwrap().contact_force_threshold = threshold;
        let mut n = 0;
        for _ in 0..60 {
            step(&mut p, &mut w, 1);
            n += p.drain_impacts().len();
        }
        n
    };
    assert!(
        run(0.0) >= 1,
        "a gentle landing is an impact with no threshold"
    );
    assert_eq!(run(1.0e6), 0, "but not above a large threshold");
}
