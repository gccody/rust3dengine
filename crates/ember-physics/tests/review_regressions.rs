//! Regressions from the independent physics review: joint frames that
//! survive edits, a bounded mesh shape cache, break forces with substeps,
//! rejected distance minimums, edits without spurious events, zero scales,
//! heightfield change detection and character details.

mod common;

use common::*;
use ember_core::glam::{Quat, Vec3};
use ember_core::{
    BodyType, CharacterController, Collider, ColliderShape, EntityId, Joint, JointKind, JointMotor,
    MeshCollider, MeshColliderShape, MeshSource, Parent, RigidBody, Transform, Velocity, World,
};
use ember_physics::{MAX_CACHED_MESH_ELEMENTS, MeshGeometry, Physics, PhysicsError};

fn door(w: &mut World, limits: Option<[f32; 2]>, motor: JointMotor) -> EntityId {
    let d = body_box(
        w,
        BodyType::Dynamic,
        Vec3::new(0.5, 1.0, 0.0),
        Quat::IDENTITY,
        Vec3::new(0.5, 1.0, 0.05),
    );
    w.get_mut::<RigidBody>(d).unwrap().can_sleep = false;
    w.insert(
        d,
        Joint {
            kind: JointKind::Hinge {
                axis: Vec3::Y,
                limits,
                motor,
            },
            anchor: Vec3::new(-0.5, 0.0, 0.0),
            ..Joint::default()
        },
    )
    .unwrap();
    d
}

/// Absolute angle of the door about Y, from its closed pose.
fn door_angle(w: &World, d: EntityId) -> f32 {
    let x = w.get::<Transform>(d).unwrap().rotation * Vec3::X;
    (-x.z).atan2(x.x)
}

fn spinning_motor(v: f32) -> JointMotor {
    JointMotor {
        enabled: true,
        target_velocity: v,
        damping: 50.0,
        ..JointMotor::default()
    }
}

#[test]
fn joint_edits_and_body_changes_keep_the_original_frames() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let d = door(&mut w, Some([-0.5, 0.5]), spinning_motor(2.0));
    let mut max_angle = 0.0f32;
    for i in 0..900 {
        if i % 30 == 0 {
            // A script re-issuing the motor, retuning limits and break
            // forces, and editing the body: none of it may move the zero.
            let mut j = *w.get::<Joint>(d).unwrap();
            if let JointKind::Hinge { motor, limits, .. } = &mut j.kind {
                *motor =
                    spinning_motor(if (i / 90) % 2 == 0 { 2.0 } else { -2.0 } + i as f32 * 1e-4);
                *limits = Some([-0.5, 0.5 + (i % 60) as f32 * 1e-5]);
            }
            j.break_force = 1.0e6 + i as f32;
            w.insert(d, j).unwrap();
            let mut rb = *w.get::<RigidBody>(d).unwrap();
            rb.gravity_scale = 1.0 + i as f32 * 1e-3;
            rb.linear_damping = (i % 7) as f32 * 0.01;
            w.insert(d, rb).unwrap();
        }
        step(&mut p, &mut w, 1);
        let angle = door_angle(&w, d);
        max_angle = max_angle.max(angle.abs());
        let reported = p.joint_position(d).unwrap();
        assert!(
            (reported - angle).abs() < 0.02,
            "step {i}: joint_position {reported} vs absolute angle {angle}"
        );
    }
    assert!(
        max_angle < 0.55,
        "door swung to {max_angle} rad (limits +-0.5)"
    );
    assert!(max_angle > 0.45, "the motor drives the door to its stops");

    // Re-creating the body (component removed and added back) re-attaches
    // the joint with its original frames.
    w.remove::<RigidBody>(d);
    step(&mut p, &mut w, 1);
    assert!(!p.has_active_joint(d));
    w.insert(
        d,
        RigidBody {
            can_sleep: false,
            ..RigidBody::default()
        },
    )
    .unwrap();
    for _ in 0..120 {
        step(&mut p, &mut w, 1);
        assert!(door_angle(&w, d).abs() < 0.55);
    }
    assert!((p.joint_position(d).unwrap() - door_angle(&w, d)).abs() < 0.02);
}

#[test]
fn moving_the_anchor_derives_new_frames() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let d = door(&mut w, None, JointMotor::default());
    step(&mut p, &mut w, 1);
    p.apply_torque_impulse(d, Vec3::new(0.0, 0.5, 0.0));
    step(&mut p, &mut w, 30);
    let swung = p.joint_position(d).unwrap();
    assert!(swung.abs() > 0.1);
    // A new anchor is a new joint: its zero is the current pose.
    w.get_mut::<Joint>(d).unwrap().anchor = Vec3::new(0.5, 0.0, 0.0);
    w.insert(d, Velocity::default()).unwrap();
    step(&mut p, &mut w, 1);
    assert!(p.joint_position(d).unwrap().abs() < 0.05);
}

fn grid_mesh(n: usize) -> MeshGeometry {
    let mut vertices = Vec::new();
    let mut triangles = Vec::new();
    for z in 0..=n {
        for x in 0..=n {
            vertices.push(Vec3::new(
                x as f32 - n as f32 / 2.0,
                ((x * 7 + z * 3) % 5) as f32 * 0.05,
                z as f32 - n as f32 / 2.0,
            ));
        }
    }
    let row = (n + 1) as u32;
    for z in 0..n as u32 {
        for x in 0..n as u32 {
            let i = z * row + x;
            triangles.push([i, i + row, i + 1]);
            triangles.push([i + 1, i + row, i + row + 1]);
        }
    }
    MeshGeometry {
        vertices,
        triangles,
    }
}

fn gltf(path: &str) -> MeshSource {
    MeshSource::Gltf {
        path: path.into(),
        node: 0,
    }
}

#[test]
fn animated_scales_keep_the_mesh_cache_bounded() {
    let mut w = World::new();
    let mut p = Physics::default();
    let meshes = TestMeshes::default().with("g.glb", grid_mesh(100));
    let builds = meshes.calls.clone();
    p.set_mesh_provider(Box::new(meshes));
    let e = w.spawn();
    w.insert(e, Transform::default()).unwrap();
    w.insert(
        e,
        RigidBody {
            body_type: BodyType::KinematicPosition,
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.insert(
        e,
        MeshCollider {
            shape: MeshColliderShape::TriMesh {
                mesh: gltf("g.glb"),
            },
        },
    )
    .unwrap();
    step(&mut p, &mut w, 1);
    let triangles = 2 * 100 * 100;
    for i in 0..600 {
        w.get_mut::<Transform>(e).unwrap().scale = Vec3::splat(1.0 + 0.001 * i as f32);
        step(&mut p, &mut w, 1);
        assert!(
            p.mesh_cache_elements() <= MAX_CACHED_MESH_ELEMENTS + triangles,
            "cache holds {} triangles",
            p.mesh_cache_elements()
        );
    }
    assert!(p.mesh_shape_count() <= MAX_CACHED_MESH_ELEMENTS / triangles + 1);
    // 1.0 -> 1.6 is ~47 steps of 1%: rebuilt per step of 1%, not per frame.
    let n = builds.load(std::sync::atomic::Ordering::SeqCst);
    assert!((40..=60).contains(&n), "{n} rebuilds for a 60% scale sweep");
    assert!(p.has_collider(e));

    // Slightly different scales share a shape; a scene change forgets it.
    let mut w = World::new();
    let mut p = Physics::default();
    p.set_mesh_provider(Box::new(
        TestMeshes::default().with("rock.glb", cube_mesh()),
    ));
    for i in 0..1000 {
        let r = w.spawn();
        let jitter = 1.0 + ((i * 37) % 9) as f32 * 0.0005;
        w.insert(
            r,
            Transform::from_translation(Vec3::new(i as f32 * 2.0, 0.0, 0.0))
                .with_scale(Vec3::splat(jitter)),
        )
        .unwrap();
        w.insert(
            r,
            MeshCollider {
                shape: MeshColliderShape::ConvexHull {
                    mesh: gltf("rock.glb"),
                },
            },
        )
        .unwrap();
    }
    step(&mut p, &mut w, 1);
    assert!(p.mesh_shape_count() <= 2, "{}", p.mesh_shape_count());
    p.clear();
    assert_eq!(p.mesh_shape_count(), 0);
}

/// A bob of weight `m g` hangs on a joint rated so the load is `k` times
/// its break force, set once the joint has settled.
fn breaks_at(k: f32, substeps: u32, rope: bool) -> bool {
    let mut w = World::new();
    let mut p = Physics::default();
    p.set_solver_substeps(substeps);
    let b = ball(&mut w, Vec3::new(0.0, 5.0, 0.0));
    w.get_mut::<RigidBody>(b).unwrap().can_sleep = false;
    w.insert(
        b,
        Joint {
            kind: if rope {
                JointKind::Distance { min: 0.0, max: 0.5 }
            } else {
                JointKind::Fixed
            },
            target_anchor: Vec3::new(0.0, 5.5, 0.0),
            ..Joint::default()
        },
    )
    .unwrap();
    step(&mut p, &mut w, 90);
    let weight = p.mass(b).unwrap() * 9.81;
    let (load, _) = p.joint_load(b).unwrap();
    assert!(
        (load - weight).abs() < 0.05 * weight,
        "settled load {load} N vs weight {weight} N (substeps {substeps})"
    );
    w.get_mut::<Joint>(b).unwrap().break_force = weight / k;
    step(&mut p, &mut w, 60);
    !p.drain_joint_breaks().is_empty()
}

#[test]
fn break_force_matches_the_load_at_any_substep_count() {
    for substeps in [1, 4] {
        for rope in [false, true] {
            // Load at 80% of the rating holds, at 120% it breaks.
            assert!(
                !breaks_at(0.8, substeps, rope),
                "0.8x holds ({substeps}, rope {rope})"
            );
            assert!(
                breaks_at(1.2, substeps, rope),
                "1.2x breaks ({substeps}, rope {rope})"
            );
        }
    }
}

#[test]
fn distance_minimum_is_rejected_not_ignored() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let b = ball(&mut w, Vec3::new(1.5, 5.0, 0.0));
    w.insert(
        b,
        Joint {
            kind: JointKind::Distance { min: 1.0, max: 2.0 },
            target_anchor: Vec3::new(0.0, 5.0, 0.0),
            ..Joint::default()
        },
    )
    .unwrap();
    step(&mut p, &mut w, 2);
    assert_eq!(p.joint_count(), 0);
    let diags = p.drain_diagnostics();
    assert!(diags[0].contains("min must be 0"), "{diags:?}");
}

fn count(events: &[ember_physics::ContactEvent]) -> (usize, usize) {
    let started = events.iter().filter(|e| e.started).count();
    (started, events.len() - started)
}

#[test]
fn editing_touching_colliders_and_bodies_fires_no_events() {
    let mut w = World::new();
    let mut p = Physics::default();
    let f = floor(&mut w);
    let b = ball(&mut w, Vec3::new(0.0, 0.5, 0.0));
    w.get_mut::<RigidBody>(b).unwrap().can_sleep = false;
    // A sensor the ball sits inside.
    let zone = body_box(
        &mut w,
        BodyType::Fixed,
        Vec3::new(0.0, 1.0, 0.0),
        Quat::IDENTITY,
        Vec3::splat(2.0),
    );
    w.get_mut::<Collider>(zone).unwrap().is_sensor = true;
    let settled = step(&mut p, &mut w, 30);
    assert_eq!(
        count(&settled).0,
        2,
        "touching the floor and inside the zone"
    );
    for i in 0..10 {
        {
            let mut c = w.get_mut::<Collider>(b).unwrap();
            c.friction = 0.5 + i as f32 * 0.01;
            c.restitution = i as f32 * 0.01;
            c.density = 1.0 + i as f32;
            c.contact_force_threshold = i as f32;
        }
        {
            let mut rb = w.get_mut::<RigidBody>(b).unwrap();
            rb.linear_damping = i as f32 * 0.01;
            rb.mass = 1.0 + i as f32;
            rb.ccd = i % 2 == 0;
        }
        w.get_mut::<Collider>(f).unwrap().friction = 0.4 + i as f32 * 0.02;
        // Layer edits that keep both pairs interacting.
        w.get_mut::<Collider>(b).unwrap().layers = if i % 2 == 0 { 3 } else { 1 };
        let events = step(&mut p, &mut w, 1);
        assert_eq!(count(&events), (0, 0), "edit {i} fired {events:?}");
    }
    assert!((p.mass(b).unwrap() - 10.0).abs() < 1e-3);
    // Leaving the floor's mask removes exactly that contact.
    w.get_mut::<Collider>(f).unwrap().mask = !1;
    w.get_mut::<Collider>(b).unwrap().layers = 1;
    let events = step(&mut p, &mut w, 1);
    assert_eq!(count(&events), (0, 1), "{events:?}");
    assert!(events.iter().all(|e| !e.sensor));
    // Turning the sensor solid and back keeps the overlap single.
    w.get_mut::<Collider>(zone).unwrap().mask = !1;
    let events = step(&mut p, &mut w, 1);
    assert_eq!(count(&events), (0, 1), "sensor exit: {events:?}");
}

#[test]
fn zero_scale_pop_in_never_produces_nan() {
    let mut w = World::new();
    let mut p = Physics::default();
    floor(&mut w);
    let b = ball(&mut w, Vec3::new(0.0, 2.0, 0.0));
    w.get_mut::<Transform>(b).unwrap().scale = Vec3::ZERO;
    let hinged = body_box(
        &mut w,
        BodyType::Dynamic,
        Vec3::new(3.0, 2.0, 0.0),
        Quat::from_rotation_y(0.3),
        Vec3::splat(0.5),
    );
    w.get_mut::<Transform>(hinged).unwrap().scale = Vec3::ZERO;
    w.insert(
        hinged,
        Joint {
            kind: JointKind::Hinge {
                axis: Vec3::Z,
                limits: None,
                motor: JointMotor::default(),
            },
            ..Joint::default()
        },
    )
    .unwrap();
    let parent = w.spawn();
    w.insert(
        parent,
        Transform {
            translation: Vec3::new(6.0, 2.0, 0.0),
            scale: Vec3::ZERO,
            ..Transform::default()
        },
    )
    .unwrap();
    w.insert(parent, RigidBody::default()).unwrap();
    let child = w.spawn();
    w.insert(child, Transform::from_translation(Vec3::X))
        .unwrap();
    w.insert(child, Parent(parent)).unwrap();
    w.insert(child, Collider::default()).unwrap();
    for i in 0..90 {
        let s = (i as f32 / 30.0).min(1.0);
        for e in [b, hinged, parent] {
            w.get_mut::<Transform>(e).unwrap().scale = Vec3::splat(s);
        }
        step(&mut p, &mut w, 1);
        for e in [b, hinged, parent, child] {
            let t = *w.get::<Transform>(e).unwrap();
            assert!(
                t.translation.is_finite() && t.rotation.is_finite(),
                "step {i}: entity {e} has {t:?}"
            );
        }
    }
    // Fully grown, everything simulates normally.
    assert!(
        (pos(&w, b).y - 0.5).abs() < 0.05,
        "ball rests at {}",
        pos(&w, b)
    );
    assert!(pos(&w, parent).y < 1.9, "parent body falls");
    assert!(p.has_active_joint(hinged));
    let r = w.get::<Transform>(hinged).unwrap().rotation;
    assert!(
        r.angle_between(Quat::from_rotation_y(0.3)) < 0.05,
        "kept its rotation: {r:?}"
    );
}

#[test]
fn replaced_heightfields_rebuild_and_unchanged_ones_do_not() {
    let mut w = World::new();
    let mut p = Physics::default();
    let flat: std::sync::Arc<[f32]> = vec![0.0; 9].into();
    let e = w.spawn();
    w.insert(e, Transform::default()).unwrap();
    w.insert(
        e,
        MeshCollider {
            shape: MeshColliderShape::Heightfield {
                rows: 3,
                cols: 3,
                heights: flat.clone(),
                size: Vec3::new(10.0, 1.0, 10.0),
            },
        },
    )
    .unwrap();
    step(&mut p, &mut w, 1);
    let height = |p: &Physics| {
        p.raycast(Vec3::new(0.0, 10.0, 0.0), Vec3::NEG_Y, 20.0, None)
            .unwrap()
            .point
            .y
    };
    assert!(height(&p).abs() < 1e-4);
    // Same samples in a new allocation: equal, nothing to do.
    w.insert(
        e,
        MeshCollider {
            shape: MeshColliderShape::Heightfield {
                rows: 3,
                cols: 3,
                heights: flat.to_vec().into(),
                size: Vec3::new(10.0, 1.0, 10.0),
            },
        },
    )
    .unwrap();
    step(&mut p, &mut w, 1);
    assert!(height(&p).abs() < 1e-4);
    // New samples: rebuilt.
    w.insert(
        e,
        MeshCollider {
            shape: MeshColliderShape::Heightfield {
                rows: 3,
                cols: 3,
                heights: vec![2.0; 9].into(),
                size: Vec3::new(10.0, 1.0, 10.0),
            },
        },
    )
    .unwrap();
    step(&mut p, &mut w, 1);
    assert!((height(&p) - 2.0).abs() < 1e-4);
}

fn capsule_char(w: &mut World, at: Vec3) -> EntityId {
    let c = w.spawn();
    w.insert(c, Transform::from_translation(at)).unwrap();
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

#[test]
fn characters_ride_turntables_at_their_radius() {
    let mut w = World::new();
    let mut p = Physics::default();
    let plat = body_box(
        &mut w,
        BodyType::KinematicVelocity,
        Vec3::new(0.0, -0.25, 0.0),
        Quat::IDENTITY,
        Vec3::new(4.0, 0.25, 4.0),
    );
    w.insert(
        plat,
        Velocity {
            linear: Vec3::ZERO,
            angular: Vec3::new(0.0, 1.0, 0.0),
        },
    )
    .unwrap();
    let c = capsule_char(&mut w, Vec3::new(2.0, 0.82, 0.0));
    step(&mut p, &mut w, 1);
    for _ in 0..(std::f32::consts::PI / DT) as usize {
        p.move_character(&mut w, c, Vec3::new(0.0, -5.0, 0.0), DT)
            .unwrap();
        step(&mut p, &mut w, 1);
    }
    let at = pos(&w, c);
    let radius = Vec3::new(at.x, 0.0, at.z).length();
    assert!(
        (radius - 2.0).abs() < 0.05,
        "radius {radius} after half a turn"
    );
    assert!(at.x < -1.9, "carried half way round: {at}");
}

#[test]
fn characters_weigh_on_dynamic_platforms() {
    let sink = |with_character: bool| {
        let mut w = World::new();
        let mut p = Physics::default();
        let plank = body_box(
            &mut w,
            BodyType::Dynamic,
            Vec3::new(0.0, 2.0, 0.0),
            Quat::IDENTITY,
            Vec3::new(1.0, 0.1, 1.0),
        );
        {
            let mut rb = w.get_mut::<RigidBody>(plank).unwrap();
            rb.mass = 10.0;
            rb.lock_rotations = true;
            rb.linear_damping = 5.0;
            rb.can_sleep = false;
        }
        w.insert(
            plank,
            Joint {
                kind: JointKind::Spring {
                    rest_length: 0.0,
                    stiffness: 4000.0,
                    damping: 200.0,
                },
                target_anchor: Vec3::new(0.0, 2.0, 0.0),
                ..Joint::default()
            },
        )
        .unwrap();
        let c = capsule_char(&mut w, Vec3::new(0.0, 2.92, 0.0));
        step(&mut p, &mut w, 1);
        for _ in 0..180 {
            if with_character {
                p.move_character(&mut w, c, Vec3::new(0.0, -5.0, 0.0), DT)
                    .unwrap();
            }
            step(&mut p, &mut w, 1);
        }
        2.0 - pos(&w, plank).y
    };
    let empty = sink(false);
    let loaded = sink(true);
    // 80 kg on a 4000 N/m spring: 0.196 m further down.
    assert!(
        (loaded - empty - 0.196).abs() < 0.03,
        "sank {empty} empty, {loaded} with the character"
    );
}

#[test]
fn character_flags_and_bad_moves() {
    let mut w = World::new();
    let mut p = Physics::default();
    floor(&mut w);
    body_box(
        &mut w,
        BodyType::Fixed,
        Vec3::new(1.0, 1.0, 0.0),
        Quat::IDENTITY,
        Vec3::new(0.1, 1.0, 3.0),
    );
    let c = capsule_char(&mut w, Vec3::new(0.0, 0.82, 0.0));
    step(&mut p, &mut w, 1);
    for _ in 0..30 {
        p.move_character(&mut w, c, Vec3::new(3.0, -5.0, 0.0), DT)
            .unwrap();
        step(&mut p, &mut w, 1);
    }
    assert!(p.character_on_wall(c));
    assert!(!p.character_on_ceiling(c));
    assert!(matches!(
        p.move_character(&mut w, c, Vec3::new(1e30, 0.0, 0.0), 1.0),
        Err(PhysicsError::InvalidArgument(_))
    ));
    w.get_mut::<Transform>(c).unwrap().scale = Vec3::ZERO;
    let err = p
        .move_character(&mut w, c, Vec3::X, DT)
        .unwrap_err()
        .to_string();
    assert!(err.contains("zero scale"), "{err}");
}

#[test]
fn excluding_a_child_collider_skips_its_whole_body() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let body = w.spawn();
    w.insert(body, Transform::default()).unwrap();
    w.insert(body, RigidBody::default()).unwrap();
    let mut parts = Vec::new();
    for y in [0.0f32, 2.0] {
        let part = w.spawn();
        w.insert(part, Transform::from_translation(Vec3::new(0.0, y, 0.0)))
            .unwrap();
        w.insert(part, Parent(body)).unwrap();
        w.insert(part, Collider::default()).unwrap();
        parts.push(part);
    }
    w.update_global_transforms();
    p.sync_from_world(&w);
    // From inside the lower part, straight up through the upper part.
    let options = ember_physics::QueryOptions {
        exclude: Some(parts[0]),
        ..ember_physics::QueryOptions::default()
    };
    let hit = p.raycast_with(Vec3::ZERO, Vec3::Y, 10.0, &options);
    assert!(hit.is_none(), "the sibling part was hit: {hit:?}");
}

#[test]
fn kinematic_bodies_still_report_contacts_with_fixed_ones() {
    let mut w = World::new();
    let mut p = Physics::default();
    let wall = body_box(
        &mut w,
        BodyType::Fixed,
        Vec3::new(2.0, 0.0, 0.0),
        Quat::IDENTITY,
        Vec3::splat(0.5),
    );
    let k = body_box(
        &mut w,
        BodyType::KinematicPosition,
        Vec3::ZERO,
        Quat::IDENTITY,
        Vec3::splat(0.5),
    );
    step(&mut p, &mut w, 1);
    let mut started = Vec::new();
    for _ in 0..60 {
        w.get_mut::<Transform>(k).unwrap().translation.x += 0.05;
        started.extend(step(&mut p, &mut w, 1).into_iter().filter(|e| e.started));
    }
    assert!(
        started
            .iter()
            .any(|e| (e.body_a == k && e.body_b == wall) || (e.body_a == wall && e.body_b == k)),
        "{started:?}"
    );
}

/// A bar held out sideways from a world anchor on a limited ball joint.
fn hitched_bar(w: &mut World, x: [f32; 2], y: [f32; 2], z: [f32; 2]) -> EntityId {
    let bar = body_box(
        w,
        BodyType::Dynamic,
        Vec3::new(1.0, 5.0, 0.0),
        Quat::IDENTITY,
        Vec3::new(1.0, 0.1, 0.1),
    );
    w.get_mut::<RigidBody>(bar).unwrap().can_sleep = false;
    w.insert(
        bar,
        Joint {
            kind: JointKind::LimitedBall { x, y, z },
            anchor: Vec3::new(-1.0, 0.0, 0.0),
            ..Joint::default()
        },
    )
    .unwrap();
    bar
}

#[test]
fn limited_ball_joints_stop_at_their_limits_and_lock_zero_ranges() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::new(0.0, -9.81, 0.0));
    // Swinging down is a rotation about Z: limited to 0.3 rad on one bar,
    // free (±π) on the other.
    let limited = hitched_bar(&mut w, [0.0, 0.0], [-1.0, 1.0], [-0.3, 0.3]);
    let free = hitched_bar(&mut w, [0.0, 0.0], [0.0, 0.0], [-3.1, 3.1]);
    w.get_mut::<Transform>(free).unwrap().translation.z = 4.0;
    let tip = |w: &World, id: EntityId| w.get::<Transform>(id).unwrap().rotation * Vec3::X;
    // The undamped free bar swings like a pendulum: record its lowest point.
    let mut free_lowest = 1.0f32;
    for _ in 0..240 {
        step(&mut p, &mut w, 1);
        free_lowest = free_lowest.min(tip(&w, free).y);
    }
    assert_eq!(p.joint_count(), 2, "{:?}", p.drain_diagnostics());
    let dropped = -tip(&w, limited).y.asin();
    assert!(
        (dropped - 0.3).abs() < 0.05,
        "limited bar should rest at its 0.3 rad limit, dropped {dropped}"
    );
    assert!(
        free_lowest < -0.99,
        "free bar should swing through the bottom: {free_lowest}"
    );
    // The locked X axis keeps the bar from rolling about its own length.
    let up = w.get::<Transform>(limited).unwrap().rotation * Vec3::Z;
    assert!(up.z > 0.99, "locked roll axis moved: {up}");
}

#[test]
fn limited_ball_joints_reject_bad_ranges() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    hitched_bar(&mut w, [0.5, -0.5], [0.0, 0.0], [0.0, 0.0]);
    hitched_bar(&mut w, [0.0, 0.0], [-4.0, 0.0], [0.0, 0.0]);
    hitched_bar(&mut w, [0.0, 0.0], [0.0, 0.0], [0.0, f32::NAN]);
    step(&mut p, &mut w, 1);
    assert_eq!(p.joint_count(), 0);
    let diags = p.drain_diagnostics();
    assert_eq!(diags.len(), 3, "{diags:?}");
    assert!(
        diags.iter().all(|d| d.contains("rotation limits")),
        "{diags:?}"
    );
}
