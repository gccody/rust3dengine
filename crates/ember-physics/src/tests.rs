use super::*;
use ember_core::glam::Vec3;
use ember_core::{ColliderShape, GlobalTransform, Name, Parent, Vehicle, VehicleWheel};

const DT: f32 = 1.0 / 60.0;

fn floor(world: &mut World) -> EntityId {
    let f = world.spawn_named("Floor");
    world
        .insert(f, Transform::from_translation(Vec3::new(0.0, -0.5, 0.0)))
        .unwrap();
    world
        .insert(
            f,
            RigidBody {
                body_type: BodyType::Fixed,
                ..RigidBody::default()
            },
        )
        .unwrap();
    world
        .insert(
            f,
            Collider {
                shape: ColliderShape::Box {
                    half_extents: Vec3::new(20.0, 0.5, 20.0),
                },
                ..Collider::default()
            },
        )
        .unwrap();
    f
}

fn ball(world: &mut World, at: Vec3) -> EntityId {
    let b = world.spawn_named("Ball");
    world.insert(b, Transform::from_translation(at)).unwrap();
    world.insert(b, RigidBody::default()).unwrap();
    world
        .insert(
            b,
            Collider {
                shape: ColliderShape::Sphere { radius: 0.5 },
                ..Collider::default()
            },
        )
        .unwrap();
    b
}

fn step(physics: &mut Physics, world: &mut World, steps: usize) -> Vec<ContactEvent> {
    let mut events = Vec::new();
    for _ in 0..steps {
        world.update_global_transforms();
        physics.sync_from_world(world);
        physics.step(DT);
        physics.write_back(world);
        events.extend(physics.drain_events());
    }
    events
}

fn y(world: &World, id: EntityId) -> f32 {
    world.get::<Transform>(id).unwrap().translation.y
}

#[test]
fn ball_falls_and_rests_on_floor() {
    let mut w = World::new();
    let mut p = Physics::default();
    floor(&mut w);
    let b = ball(&mut w, Vec3::new(0.0, 5.0, 0.0));
    step(&mut p, &mut w, 10);
    assert!(y(&w, b) < 5.0, "ball should fall");
    assert!(w.get::<Velocity>(b).unwrap().linear.y < 0.0);
    step(&mut p, &mut w, 240);
    let rest = y(&w, b);
    assert!((rest - 0.5).abs() < 0.05, "ball rests on floor, y = {rest}");
    assert_eq!(p.body_count(), 2);
    assert_eq!(p.collider_count(), 2);
}

#[test]
fn collision_events_report_entities() {
    let mut w = World::new();
    let mut p = Physics::default();
    let f = floor(&mut w);
    let b = ball(&mut w, Vec3::new(0.0, 2.0, 0.0));
    let events = step(&mut p, &mut w, 120);
    let started: Vec<_> = events.iter().filter(|e| e.started).collect();
    assert_eq!(started.len(), 1, "{events:?}");
    let e = started[0];
    let pair = [e.collider_a, e.collider_b];
    assert!(pair.contains(&f) && pair.contains(&b));
    assert!(!e.sensor);

    // Lift the ball away: a stop event follows.
    w.insert(b, Transform::from_translation(Vec3::new(0.0, 10.0, 0.0)))
        .unwrap();
    let events = step(&mut p, &mut w, 2);
    assert!(events.iter().any(|e| !e.started), "{events:?}");
}

#[test]
fn raycast_hits_floor_before_any_step() {
    let mut w = World::new();
    let mut p = Physics::default();
    let f = floor(&mut w);
    w.update_global_transforms();
    p.sync_from_world(&w);
    let hit = p
        .raycast(Vec3::new(1.0, 10.0, 2.0), Vec3::NEG_Y, 100.0, None)
        .expect("hit");
    assert_eq!(hit.entity, f);
    assert_eq!(hit.body, f);
    assert!((hit.distance - 10.0).abs() < 1e-3);
    assert!(hit.normal.abs_diff_eq(Vec3::Y, 1e-3));
    assert!(hit.point.abs_diff_eq(Vec3::new(1.0, 0.0, 2.0), 1e-3));
    assert!(
        p.raycast(Vec3::new(1.0, 10.0, 2.0), Vec3::Y, 100.0, None)
            .is_none()
    );
    assert!(
        p.raycast(Vec3::new(1.0, 10.0, 2.0), Vec3::NEG_Y, 5.0, None)
            .is_none()
    );
}

#[test]
fn raycast_exclude_and_all() {
    let mut w = World::new();
    let mut p = Physics::default();
    let f = floor(&mut w);
    let b = ball(&mut w, Vec3::new(0.0, 3.0, 0.0));
    w.update_global_transforms();
    p.sync_from_world(&w);
    let hit = p
        .raycast(Vec3::new(0.0, 3.0, 0.0), Vec3::NEG_Y, 50.0, Some(b))
        .unwrap();
    assert_eq!(hit.entity, f);
    let hit = p
        .raycast(Vec3::new(0.0, 10.0, 0.0), Vec3::NEG_Y, 50.0, None)
        .unwrap();
    assert_eq!(hit.entity, b);
    let all = p.raycast_all(Vec3::new(0.0, 10.0, 0.0), Vec3::NEG_Y, 50.0);
    assert_eq!(all.iter().map(|h| h.entity).collect::<Vec<_>>(), vec![b, f]);
}

#[test]
fn raycast_rejects_degenerate_input() {
    let mut w = World::new();
    let mut p = Physics::default();
    floor(&mut w);
    w.update_global_transforms();
    p.sync_from_world(&w);
    assert!(p.raycast(Vec3::ZERO, Vec3::ZERO, 10.0, None).is_none());
    assert!(p.raycast(Vec3::Y, Vec3::NEG_Y, f32::NAN, None).is_none());
    assert!(p.raycast(Vec3::Y, Vec3::NEG_Y, -1.0, None).is_none());
    assert!(
        p.raycast(Vec3::splat(f32::NAN), Vec3::NEG_Y, 1.0, None)
            .is_none()
    );
    assert!(p.raycast_all(Vec3::Y, Vec3::ZERO, 1.0).is_empty());
}

#[test]
fn impulses_and_forces() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let b = ball(&mut w, Vec3::ZERO);
    // Queued before the body exists.
    p.apply_impulse(b, Vec3::new(5.0, 0.0, 0.0));
    step(&mut p, &mut w, 1);
    let v = p.linear_velocity(b).unwrap();
    assert!(v.x > 0.1, "impulse applied: {v}");
    let x0 = w.get::<Transform>(b).unwrap().translation.x;
    step(&mut p, &mut w, 10);
    assert!(w.get::<Transform>(b).unwrap().translation.x > x0);

    let before = p.linear_velocity(b).unwrap().z;
    p.add_force(b, Vec3::new(0.0, 0.0, 100.0));
    step(&mut p, &mut w, 1);
    let after = p.linear_velocity(b).unwrap().z;
    assert!(after > before);
    // Forces are cleared after the step.
    step(&mut p, &mut w, 5);
    assert!((p.linear_velocity(b).unwrap().z - after).abs() < 1e-3);

    p.apply_torque_impulse(b, Vec3::new(0.0, 1.0, 0.0));
    step(&mut p, &mut w, 1);
    assert!(p.angular_velocity(b).unwrap().y > 0.0);
    p.add_torque(b, Vec3::new(0.0, 0.0, 10.0));
    step(&mut p, &mut w, 1);
    let spin = p.angular_velocity(b).unwrap().z;
    assert!(spin > 0.0);
    // Torques are cleared after the step too: the spin only decays
    // (angular damping) instead of growing every step.
    step(&mut p, &mut w, 5);
    let later = p.angular_velocity(b).unwrap().z;
    assert!(later <= spin && later > spin * 0.95, "{spin} -> {later}");
    assert!(p.mass(b).unwrap() > 0.0);
}

/// A step that moved nothing writes nothing: a body at rest is not
/// rewritten into the ECS and the cached transforms are not refreshed. A
/// body that never moves is still written once.
#[test]
fn bodies_at_rest_are_not_rewritten() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let b = ball(&mut w, Vec3::new(1.0, 2.0, 3.0));
    step(&mut p, &mut w, 1);
    assert_eq!(*w.get::<Velocity>(b).unwrap(), Velocity::default());
    assert_eq!(
        w.get::<Transform>(b).unwrap().translation,
        Vec3::new(1.0, 2.0, 3.0)
    );
    // A marker that a global transform refresh would overwrite.
    let marker = w.spawn();
    w.insert(
        marker,
        GlobalTransform(Affine3A::from_translation(Vec3::splat(9.0))),
    )
    .unwrap();
    p.sync_from_world(&w);
    p.step(DT);
    p.write_back(&mut w);
    assert_eq!(w.global_transform(marker).translation(), Vec3::splat(9.0));
    // Edits are still picked up and written.
    w.insert(b, Transform::from_translation(Vec3::new(5.0, 0.0, 0.0)))
        .unwrap();
    w.insert(
        b,
        Velocity {
            linear: Vec3::X,
            angular: Vec3::ZERO,
        },
    )
    .unwrap();
    step(&mut p, &mut w, 1);
    let x = w.get::<Transform>(b).unwrap().translation.x;
    assert!(x > 5.0 && x < 5.1, "{x}");
    assert_eq!(w.global_transform(marker).translation(), Vec3::ZERO);
}

#[test]
fn transform_edits_teleport_bodies() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let b = ball(&mut w, Vec3::ZERO);
    step(&mut p, &mut w, 1);
    w.get_mut::<Transform>(b).unwrap().translation = Vec3::new(3.0, 4.0, 5.0);
    step(&mut p, &mut w, 1);
    let t = w.get::<Transform>(b).unwrap().translation;
    assert!(t.abs_diff_eq(Vec3::new(3.0, 4.0, 5.0), 1e-3), "{t}");
}

#[test]
fn velocity_edits_apply() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let b = ball(&mut w, Vec3::ZERO);
    step(&mut p, &mut w, 1);
    w.insert(
        b,
        Velocity {
            linear: Vec3::new(0.0, 0.0, -2.0),
            angular: Vec3::ZERO,
        },
    )
    .unwrap();
    step(&mut p, &mut w, 30);
    let z = w.get::<Transform>(b).unwrap().translation.z;
    assert!((z + 1.0).abs() < 0.05, "moved ~1m in 0.5s, z = {z}");
}

#[test]
fn set_velocity_applies_immediately() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let b = ball(&mut w, Vec3::ZERO);
    // Before the body exists only the component changes.
    p.set_velocity(&mut w, b, Some(Vec3::X), None);
    assert_eq!(w.get::<Velocity>(b).unwrap().linear, Vec3::X);
    step(&mut p, &mut w, 1);
    assert!((p.linear_velocity(b).unwrap().x - 1.0).abs() < 1e-3);
    p.set_velocity(&mut w, b, Some(Vec3::new(0.0, 0.0, 3.0)), Some(Vec3::Y));
    assert_eq!(p.linear_velocity(b), Some(Vec3::new(0.0, 0.0, 3.0)));
    assert_eq!(p.angular_velocity(b), Some(Vec3::Y));
    assert_eq!(
        w.get::<Velocity>(b).unwrap().linear,
        Vec3::new(0.0, 0.0, 3.0)
    );
    step(&mut p, &mut w, 1);
    assert!((p.linear_velocity(b).unwrap().z - 3.0).abs() < 1e-3);
    // Angular-only update keeps the linear velocity.
    p.set_velocity(&mut w, b, None, Some(Vec3::ZERO));
    assert!((p.linear_velocity(b).unwrap().z - 3.0).abs() < 1e-3);
}

#[test]
fn authored_initial_velocity_is_used() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let b = ball(&mut w, Vec3::ZERO);
    w.insert(
        b,
        Velocity {
            linear: Vec3::X,
            angular: Vec3::ZERO,
        },
    )
    .unwrap();
    step(&mut p, &mut w, 60);
    assert!((w.get::<Transform>(b).unwrap().translation.x - 1.0).abs() < 0.05);
}

#[test]
fn fixed_and_kinematic_bodies() {
    let mut w = World::new();
    let mut p = Physics::default();
    let f = floor(&mut w);
    let k = w.spawn();
    w.insert(
        k,
        RigidBody {
            body_type: BodyType::KinematicPosition,
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.insert(k, Collider::default()).unwrap();
    step(&mut p, &mut w, 30);
    assert_eq!(y(&w, f), -0.5, "fixed body never moves");
    assert_eq!(y(&w, k), 0.0, "kinematic body ignores gravity");
    w.get_mut::<Transform>(k).unwrap().translation = Vec3::new(2.0, 1.0, 0.0);
    step(&mut p, &mut w, 2);
    assert!(
        w.get::<Transform>(k)
            .unwrap()
            .translation
            .abs_diff_eq(Vec3::new(2.0, 1.0, 0.0), 1e-3)
    );

    let kv = w.spawn();
    w.insert(
        kv,
        RigidBody {
            body_type: BodyType::KinematicVelocity,
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.insert(
        kv,
        Velocity {
            linear: Vec3::new(0.0, 1.0, 0.0),
            angular: Vec3::ZERO,
        },
    )
    .unwrap();
    step(&mut p, &mut w, 60);
    assert!((y(&w, kv) - 1.0).abs() < 0.05);
}

#[test]
fn removing_components_and_entities_cleans_up() {
    let mut w = World::new();
    let mut p = Physics::default();
    floor(&mut w);
    let b = ball(&mut w, Vec3::new(0.0, 3.0, 0.0));
    step(&mut p, &mut w, 1);
    assert_eq!(p.body_count(), 2);
    w.remove::<RigidBody>(b);
    step(&mut p, &mut w, 1);
    assert_eq!(p.body_count(), 1);
    assert_eq!(p.collider_count(), 2, "collider becomes static geometry");
    assert!(!p.has_body(b));
    w.despawn(b).unwrap();
    step(&mut p, &mut w, 1);
    assert_eq!(p.collider_count(), 1);
    p.clear();
    assert_eq!(p.body_count(), 0);
}

/// `body_colliders` is what a full scan of the collider states says.
fn assert_body_index(p: &Physics) {
    let mut expected: BTreeMap<EntityId, BTreeSet<EntityId>> = BTreeMap::new();
    for (id, c) in &p.colliders {
        if let Some(b) = c.body {
            expected.entry(b).or_default().insert(*id);
        }
    }
    assert_eq!(p.body_colliders, expected);
    // After a step, exactly the live colliders map back to entities.
    let live: BTreeSet<_> = p
        .world
        .colliders
        .iter()
        .map(|(h, _)| h.into_raw_parts())
        .collect();
    let mapped: BTreeSet<_> = p
        .collider_entities
        .keys()
        .map(|h| h.into_raw_parts())
        .collect();
    assert_eq!(mapped, live);
}

#[test]
fn the_body_collider_index_follows_every_change() {
    let mut w = World::new();
    let mut p = Physics::default();
    floor(&mut w);
    let body = ball(&mut w, Vec3::new(0.0, 3.0, 0.0));
    w.get_mut::<RigidBody>(body).unwrap().mass = 2.0;
    let part = w.spawn_named("Part");
    w.insert(part, Parent(body)).unwrap();
    w.insert(part, Transform::from_translation(Vec3::X))
        .unwrap();
    w.insert(part, Collider::default()).unwrap();
    // A collider that cannot be built is attached without a handle.
    let broken = w.spawn_named("Broken");
    w.insert(broken, Parent(body)).unwrap();
    w.insert(
        broken,
        Collider {
            shape: ColliderShape::Sphere { radius: -1.0 },
            ..Collider::default()
        },
    )
    .unwrap();
    step(&mut p, &mut w, 1);
    assert_eq!(p.body_colliders[&body].len(), 3);
    assert_body_index(&p);
    // Explicit mass is spread over every attached collider.
    assert!((p.world.bodies[p.bodies[&body].handle].mass() - 2.0).abs() < 1e-4);
    // Moving a collider to another body.
    let other = ball(&mut w, Vec3::new(5.0, 3.0, 0.0));
    w.set_parent(part, Some(other)).unwrap();
    step(&mut p, &mut w, 1);
    assert_body_index(&p);
    assert_eq!(p.body_colliders[&other].len(), 2);
    // The collider of a body that loses its RigidBody becomes static.
    w.remove::<RigidBody>(other);
    step(&mut p, &mut w, 1);
    assert_body_index(&p);
    assert!(!p.body_colliders.contains_key(&other));
    // Removing a body removes all of its colliders.
    w.despawn(body).unwrap();
    step(&mut p, &mut w, 1);
    assert_body_index(&p);
    assert!(!p.body_colliders.contains_key(&body));
    assert!(!p.colliders.contains_key(&broken));
}

#[test]
fn excluded_entities_are_dropped_until_synced_again() {
    let mut w = World::new();
    let mut p = Physics::default();
    floor(&mut w);
    let b = ball(&mut w, Vec3::new(0.0, 3.0, 0.0));
    step(&mut p, &mut w, 1);
    assert!(p.has_body(b));
    w.update_global_transforms();
    p.sync_from_world_except(&w, &IdSet::from_iter([b]));
    assert!(!p.has_body(b));
    assert_eq!(p.collider_count(), 1, "only the floor");
    step(&mut p, &mut w, 1);
    assert!(p.has_body(b));
    assert_eq!(p.collider_count(), 2);
}

#[test]
fn authored_changes_rebuild_body() {
    let mut w = World::new();
    let mut p = Physics::default();
    let b = ball(&mut w, Vec3::new(0.0, 3.0, 0.0));
    step(&mut p, &mut w, 5);
    w.get_mut::<RigidBody>(b).unwrap().gravity_scale = 0.0;
    step(&mut p, &mut w, 1);
    let v = p.linear_velocity(b).unwrap();
    assert!(v.y < 0.0, "velocity preserved across rebuild");
    let y0 = y(&w, b);
    w.insert(b, Velocity::default()).unwrap();
    step(&mut p, &mut w, 30);
    assert!((y(&w, b) - y0).abs() < 0.05, "no gravity after edit");
}

#[test]
fn child_collider_attaches_to_ancestor_body() {
    let mut w = World::new();
    let mut p = Physics::default();
    floor(&mut w);
    let body = w.spawn_named("Body");
    w.insert(body, Transform::from_translation(Vec3::new(0.0, 3.0, 0.0)))
        .unwrap();
    w.insert(body, RigidBody::default()).unwrap();
    let part = w.spawn_named("Part");
    w.insert(part, Parent(body)).unwrap();
    w.insert(part, Transform::from_translation(Vec3::new(0.0, -0.5, 0.0)))
        .unwrap();
    w.insert(
        part,
        Collider {
            shape: ColliderShape::Sphere { radius: 0.5 },
            ..Collider::default()
        },
    )
    .unwrap();
    let events = step(&mut p, &mut w, 240);
    // The body comes to rest with its child sphere touching the floor.
    let by = y(&w, body);
    assert!((by - 1.0).abs() < 0.06, "body y = {by}");
    let ev = events.iter().find(|e| e.started).expect("contact");
    assert!(ev.body_a == body || ev.body_b == body);
    assert!(ev.collider_a == part || ev.collider_b == part);
    assert_eq!(w.get::<Name>(part).unwrap().0, "Part");
}

#[test]
fn scale_affects_collider_size() {
    let mut w = World::new();
    let mut p = Physics::default();
    let b = w.spawn();
    w.insert(b, Transform::IDENTITY.with_scale(Vec3::splat(4.0)))
        .unwrap();
    w.insert(b, Collider::default()).unwrap();
    w.update_global_transforms();
    p.sync_from_world(&w);
    let hit = p
        .raycast(Vec3::new(0.0, 10.0, 0.0), Vec3::NEG_Y, 20.0, None)
        .unwrap();
    assert!(
        (hit.point.y - 2.0).abs() < 1e-3,
        "scaled box top at y=2, got {}",
        hit.point.y
    );
    // Changing scale rebuilds the collider.
    w.get_mut::<Transform>(b).unwrap().scale = Vec3::ONE;
    w.update_global_transforms();
    p.sync_from_world(&w);
    let hit = p
        .raycast(Vec3::new(0.0, 10.0, 0.0), Vec3::NEG_Y, 20.0, None)
        .unwrap();
    assert!((hit.point.y - 0.5).abs() < 1e-3);
}

#[test]
fn collider_offset_and_shapes() {
    for (shape, top) in [
        (ColliderShape::Sphere { radius: 1.0 }, 3.0),
        (
            ColliderShape::Capsule {
                half_height: 1.0,
                radius: 0.5,
            },
            3.5,
        ),
        (
            ColliderShape::Cylinder {
                half_height: 1.0,
                radius: 0.5,
            },
            3.0,
        ),
    ] {
        let mut w = World::new();
        let mut p = Physics::default();
        let e = w.spawn();
        w.insert(
            e,
            Collider {
                shape,
                offset: Vec3::new(0.0, 2.0, 0.0),
                ..Collider::default()
            },
        )
        .unwrap();
        w.update_global_transforms();
        p.sync_from_world(&w);
        let hit = p
            .raycast(Vec3::new(0.0, 10.0, 0.0), Vec3::NEG_Y, 20.0, None)
            .unwrap();
        assert!(
            (hit.point.y - top).abs() < 1e-3,
            "{shape:?}: {}",
            hit.point.y
        );
    }
}

#[test]
fn sensors_detect_without_blocking() {
    let mut w = World::new();
    let mut p = Physics::default();
    let s = w.spawn_named("Trigger");
    w.insert(
        s,
        Collider {
            shape: ColliderShape::Box {
                half_extents: Vec3::new(5.0, 0.5, 5.0),
            },
            is_sensor: true,
            ..Collider::default()
        },
    )
    .unwrap();
    let b = ball(&mut w, Vec3::new(0.0, 3.0, 0.0));
    let events = step(&mut p, &mut w, 120);
    assert!(y(&w, b) < -2.0, "ball falls through sensor");
    let started: Vec<_> = events.iter().filter(|e| e.started).collect();
    assert_eq!(started.len(), 1);
    assert!(started[0].sensor);
    assert!(events.iter().any(|e| !e.started && e.sensor), "exit event");
    // Raycasts ignore sensors.
    assert!(
        p.raycast(Vec3::new(0.0, 10.0, 0.0), Vec3::NEG_Y, 9.0, None)
            .is_none()
    );
}

#[test]
fn overlap_sphere_finds_colliders() {
    let mut w = World::new();
    let mut p = Physics::default();
    let f = floor(&mut w);
    let b = ball(&mut w, Vec3::new(10.0, 3.0, 0.0));
    w.update_global_transforms();
    p.sync_from_world(&w);
    assert_eq!(p.overlap_sphere(Vec3::ZERO, 0.5), vec![f]);
    assert_eq!(p.overlap_sphere(Vec3::new(10.0, 3.0, 0.0), 0.1), vec![b]);
    assert!(p.overlap_sphere(Vec3::new(0.0, 50.0, 0.0), 1.0).is_empty());
    assert!(p.overlap_sphere(Vec3::ZERO, -1.0).is_empty());
}

#[test]
fn locked_rotations_stay_upright() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let b = ball(&mut w, Vec3::ZERO);
    w.get_mut::<RigidBody>(b).unwrap().lock_rotations = true;
    step(&mut p, &mut w, 1);
    p.apply_torque_impulse(b, Vec3::new(1.0, 1.0, 1.0));
    step(&mut p, &mut w, 10);
    let r = w.get::<Transform>(b).unwrap().rotation;
    assert!(r.abs_diff_eq(Quat::IDENTITY, 1e-4), "{r:?}");
}

#[test]
fn gravity_and_invalid_dt() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let b = ball(&mut w, Vec3::ZERO);
    step(&mut p, &mut w, 10);
    assert_eq!(y(&w, b), 0.0);
    p.set_gravity(Vec3::new(0.0, 9.81, 0.0));
    assert_eq!(p.gravity(), Vec3::new(0.0, 9.81, 0.0));
    step(&mut p, &mut w, 10);
    assert!(y(&w, b) > 0.0);
    let before = y(&w, b);
    p.step(f32::NAN);
    p.step(-1.0);
    p.step(0.0);
    p.write_back(&mut w);
    assert_eq!(y(&w, b), before);
}

#[test]
fn parented_dynamic_body_writes_local_transform() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let holder = w.spawn();
    w.insert(
        holder,
        Transform::from_translation(Vec3::new(10.0, 0.0, 0.0)),
    )
    .unwrap();
    let b = ball(&mut w, Vec3::new(1.0, 0.0, 0.0));
    w.set_parent(b, Some(holder)).unwrap();
    step(&mut p, &mut w, 3);
    let local = w.get::<Transform>(b).unwrap().translation;
    assert!(local.abs_diff_eq(Vec3::new(1.0, 0.0, 0.0), 1e-3), "{local}");
    assert!(
        w.global_transform(b)
            .translation()
            .abs_diff_eq(Vec3::new(11.0, 0.0, 0.0), 1e-3)
    );
}

#[test]
fn simulation_is_deterministic() {
    let run = || {
        let mut w = World::new();
        let mut p = Physics::default();
        floor(&mut w);
        let mut balls = Vec::new();
        for i in 0..10 {
            balls.push(ball(
                &mut w,
                Vec3::new(i as f32 * 0.3, 2.0 + i as f32, 0.1 * i as f32),
            ));
        }
        step(&mut p, &mut w, 120);
        balls
            .iter()
            .map(|b| w.get::<Transform>(*b).unwrap().translation)
            .collect::<Vec<_>>()
    };
    assert_eq!(run(), run());
}

#[test]
fn body_under_scaled_parent_keeps_its_scale() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let parent = w.spawn();
    w.insert(
        parent,
        Transform::from_translation(Vec3::new(1.0, 0.0, 0.0)).with_scale(Vec3::splat(2.0)),
    )
    .unwrap();
    let b = ball(&mut w, Vec3::new(1.0, 0.0, 0.0));
    w.set_parent(b, Some(parent)).unwrap();
    let mut started = 0;
    for _ in 0..30 {
        started += step(&mut p, &mut w, 1).iter().filter(|e| e.started).count();
    }
    let t = *w.get::<Transform>(b).unwrap();
    assert!(
        t.scale.abs_diff_eq(Vec3::ONE, 1e-5),
        "local scale unchanged: {}",
        t.scale
    );
    assert!(
        t.translation.abs_diff_eq(Vec3::new(1.0, 0.0, 0.0), 1e-3),
        "{}",
        t.translation
    );
    let g = w.global_transform(b).to_transform();
    assert!(g.scale.abs_diff_eq(Vec3::splat(2.0), 1e-4));
    assert!(g.translation.abs_diff_eq(Vec3::new(3.0, 0.0, 0.0), 1e-3));
    assert_eq!(started, 0, "no collider churn");
}

#[test]
fn velocity_edit_survives_body_rebuild_in_same_frame() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let b = ball(&mut w, Vec3::ZERO);
    step(&mut p, &mut w, 1);
    w.get_mut::<RigidBody>(b).unwrap().linear_damping = 0.0;
    w.insert(
        b,
        Velocity {
            linear: Vec3::new(2.0, 0.0, 0.0),
            angular: Vec3::ZERO,
        },
    )
    .unwrap();
    step(&mut p, &mut w, 1);
    assert!((p.linear_velocity(b).unwrap().x - 2.0).abs() < 1e-3);
}

#[test]
fn child_body_with_lower_id_than_parent_body() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::new(0.0, -9.81, 0.0));
    let child = ball(&mut w, Vec3::new(0.0, 1.0, 0.0));
    let parent = w.spawn();
    w.insert(
        parent,
        Transform::from_translation(Vec3::new(5.0, 10.0, 0.0)),
    )
    .unwrap();
    w.insert(
        parent,
        RigidBody {
            body_type: BodyType::KinematicPosition,
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.set_parent(child, Some(parent)).unwrap();
    step(&mut p, &mut w, 10);
    let g = w.global_transform(child).translation();
    assert!((g.x - 5.0).abs() < 1e-3 && g.y < 11.0 && g.y > 10.0, "{g}");
}

#[test]
fn force_at_point_spins_and_point_velocity() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let b = ball(&mut w, Vec3::ZERO);
    p.add_force_at_point(b, Vec3::new(0.0, 0.0, 50.0), Vec3::new(0.5, 0.0, 0.0));
    step(&mut p, &mut w, 1);
    assert!(
        p.angular_velocity(b).unwrap().y.abs() > 1e-3,
        "off-centre force creates torque"
    );
    assert!(p.linear_velocity(b).unwrap().z > 0.0);
    p.apply_impulse_at_point(b, Vec3::new(0.0, 1.0, 0.0), Vec3::ZERO);
    step(&mut p, &mut w, 1);
    let c = w.global_transform(b).translation();
    let v_center = p.velocity_at_point(b, c).unwrap();
    assert!((v_center - p.linear_velocity(b).unwrap()).length() < 1e-3);
    let v_edge = p.velocity_at_point(b, c + Vec3::X).unwrap();
    assert!(
        (v_edge - v_center).length() > 1e-4,
        "rotation adds tangential velocity"
    );
    assert!(p.velocity_at_point(EntityId(999), Vec3::ZERO).is_none());
}

/// Position after `steps` steps of a constant unit acceleration from rest
/// with the given number of solver substeps.
fn displacement_under_constant_force(substeps: Option<u32>, steps: usize) -> f32 {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    if let Some(n) = substeps {
        p.set_solver_substeps(n);
    }
    let b = ball(&mut w, Vec3::ZERO);
    w.update_global_transforms();
    p.sync_from_world(&w);
    let m = p.mass(b).unwrap();
    for _ in 0..steps {
        p.add_force(b, Vec3::new(m, 0.0, 0.0));
        step(&mut p, &mut w, 1);
    }
    w.get::<Transform>(b).unwrap().translation.x
}

#[test]
fn solver_substeps_set_how_forces_integrate() {
    let k = 10.0f32;
    // Default: 4 substeps, x = dt^2 * (k(k-1)/2 + k * 5/8).
    assert_eq!(Physics::default().solver_substeps(), 4);
    let four = displacement_under_constant_force(None, 10);
    let expected4 = DT * DT * (k * (k - 1.0) / 2.0 + k * 5.0 / 8.0);
    assert!((four - expected4).abs() < 1e-6, "{four} vs {expected4}");
    // One substep: symplectic Euler, x = dt^2 * k(k+1)/2.
    let one = displacement_under_constant_force(Some(1), 10);
    let expected1 = DT * DT * k * (k + 1.0) / 2.0;
    assert!((one - expected1).abs() < 1e-6, "{one} vs {expected1}");
}

#[test]
fn solver_substeps_are_clamped_and_survive_clear() {
    let mut p = Physics::default();
    p.set_solver_substeps(0);
    assert_eq!(p.solver_substeps(), 1);
    p.set_solver_substeps(1000);
    assert_eq!(p.solver_substeps(), 16);
    p.set_solver_substeps(2);
    p.set_gravity(Vec3::new(0.0, -1.0, 0.0));
    p.clear();
    assert_eq!(p.solver_substeps(), 2);
    assert_eq!(p.gravity(), Vec3::new(0.0, -1.0, 0.0));
}

/// A capsule pressed against a high-friction wall in mid-air: with the
/// default `Average` rule it is held up by friction, with `Min` and zero
/// friction it slides down freely (what character controllers need).
#[test]
fn friction_combine_min_lets_characters_slide_along_walls() {
    fn fall_while_pushing(rule: CombineRule) -> f32 {
        let mut w = World::new();
        let mut p = Physics::default();
        let wall = w.spawn_named("Wall");
        w.insert(wall, Transform::from_translation(Vec3::new(1.0, 5.0, 0.0)))
            .unwrap();
        w.insert(
            wall,
            RigidBody {
                body_type: BodyType::Fixed,
                ..RigidBody::default()
            },
        )
        .unwrap();
        w.insert(
            wall,
            Collider {
                shape: ColliderShape::Box {
                    half_extents: Vec3::new(0.5, 5.0, 5.0),
                },
                friction: 1.0,
                ..Collider::default()
            },
        )
        .unwrap();
        let body = w.spawn_named("Character");
        w.insert(body, Transform::from_translation(Vec3::new(0.05, 5.0, 0.0)))
            .unwrap();
        w.insert(
            body,
            RigidBody {
                lock_rotations: true,
                can_sleep: false,
                ..RigidBody::default()
            },
        )
        .unwrap();
        w.insert(
            body,
            Collider {
                shape: ColliderShape::Capsule {
                    half_height: 0.5,
                    radius: 0.4,
                },
                friction: 0.0,
                friction_combine: rule,
                ..Collider::default()
            },
        )
        .unwrap();
        for _ in 0..30 {
            // Keep pushing into the wall every step, like a player holding a key.
            let v = w
                .get::<Velocity>(body)
                .map(|v| v.linear)
                .unwrap_or(Vec3::ZERO);
            p.set_velocity(&mut w, body, Some(Vec3::new(8.0, v.y, 0.0)), None);
            step(&mut p, &mut w, 1);
        }
        5.0 - y(&w, body)
    }
    let average = fall_while_pushing(CombineRule::Average);
    let min = fall_while_pushing(CombineRule::Min);
    // Free fall for 0.5 s is ~1.2 m.
    assert!(min > 1.0, "frictionless character slides down, fell {min}");
    assert!(
        average < min * 0.5,
        "average friction holds the character (fell {average} vs {min})"
    );
}

#[test]
fn inactive_entities_have_no_physics_and_resume_cleanly() {
    let mut w = World::new();
    let mut p = Physics::default();
    floor(&mut w);
    // A sensor-free ball resting on the floor plus a falling one that is
    // switched off mid-air.
    let resting = ball(&mut w, Vec3::new(3.0, 0.5, 0.0));
    let b = ball(&mut w, Vec3::new(0.0, 5.0, 0.0));
    step(&mut p, &mut w, 10);
    let y_before = y(&w, b);
    let v_before = w.get::<Velocity>(b).unwrap().linear;
    assert!(v_before.y < 0.0);

    w.set_active(b, false).unwrap();
    step(&mut p, &mut w, 30);
    assert_eq!(y(&w, b), y_before, "frozen while inactive");
    assert_eq!(p.body_count(), 2, "body removed");
    assert!(!p.has_body(b));
    assert!(
        p.raycast(Vec3::new(0.0, 10.0, 0.0), Vec3::NEG_Y, 20.0, None)
            .is_none_or(|h| h.entity != b),
        "no query hits"
    );
    assert!(
        !p.overlap_sphere(Vec3::new(0.0, y_before, 0.0), 0.6)
            .contains(&b)
    );

    // Reactivate: rebuilt at the same pose with the stored velocity.
    w.set_active(b, true).unwrap();
    step(&mut p, &mut w, 1);
    assert!(p.has_body(b));
    assert!(y(&w, b) < y_before, "falls again from where it stopped");
    assert!(y(&w, b) > y_before - 0.5, "no teleport or velocity burst");
    step(&mut p, &mut w, 240);
    assert!((y(&w, b) - 0.5).abs() < 0.05);
    assert!((y(&w, resting) - 0.5).abs() < 0.05);
}

#[test]
fn deactivating_a_parent_removes_child_colliders_and_ends_contacts() {
    let mut w = World::new();
    let mut p = Physics::default();
    let f = floor(&mut w);
    let holder = w.spawn_named("Holder");
    let b = ball(&mut w, Vec3::new(0.0, 0.5, 0.0));
    w.set_parent(b, Some(holder)).unwrap();
    let events = step(&mut p, &mut w, 5);
    assert!(events.iter().any(|e| e.started));
    w.set_active(holder, false).unwrap();
    let events = step(&mut p, &mut w, 2);
    assert!(!p.has_body(b));
    assert_eq!(p.collider_count(), 1, "only the floor remains");
    // Contacts with the floor end (the floor's script would see it).
    assert!(
        events
            .iter()
            .any(|e| !e.started && (e.body_a == f || e.body_b == f)),
        "{events:?}"
    );
    let events = step(&mut p, &mut w, 10);
    assert!(events.is_empty(), "no contacts while inactive");
}

#[test]
fn awake_bodies_and_contact_pairs_are_counted() {
    let mut world = World::new();
    let mut physics = Physics::default();
    floor(&mut world);
    let a = ball(&mut world, Vec3::new(0.0, 3.0, 0.0));
    ball(&mut world, Vec3::new(5.0, 3.0, 0.0));
    step(&mut physics, &mut world, 1);
    assert_eq!(physics.body_count(), 3);
    // Both balls fall; the fixed floor is never "awake".
    assert_eq!(physics.awake_body_count(), 2);
    assert_eq!(physics.contact_pair_count(), 0);
    // Resting on the floor: one touching pair per ball.
    step(&mut physics, &mut world, 90);
    assert_eq!(physics.contact_pair_count(), 2);
    // Removing one ball leaves one pair; at rest, the other falls asleep.
    world.despawn(a).unwrap();
    step(&mut physics, &mut world, 1);
    assert_eq!(physics.contact_pair_count(), 1);
    step(&mut physics, &mut world, 300);
    assert_eq!(physics.awake_body_count(), 0);
}

/// Syncs only look at the entities edited since the last sync: a write
/// that bypasses the world's change log is not seen until the entity is
/// marked as changed.
#[test]
fn syncs_follow_the_change_log() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let b = ball(&mut w, Vec3::ZERO);
    // Fixed: nothing writes the body back over the raw edits below.
    w.get_mut::<RigidBody>(b).unwrap().body_type = BodyType::Fixed;
    step(&mut p, &mut w, 1);
    let e = w.handle(b).unwrap();
    w.ecs().get::<&mut Transform>(e).unwrap().translation = Vec3::new(4.0, 0.0, 0.0);
    step(&mut p, &mut w, 1);
    assert_eq!(p.body_pose(b).unwrap().0, Vec3::ZERO);
    w.mark_changed(b);
    step(&mut p, &mut w, 1);
    assert_eq!(p.body_pose(b).unwrap().0, Vec3::new(4.0, 0.0, 0.0));
    // A cleared simulation compares everything at its next sync.
    p.clear();
    assert_eq!(p.change_cursor, None);
}

/// The simulation's own writes (write-back poses and velocities, render
/// poses) are left out of the next sync, which would otherwise compare every
/// awake body again each step (and, past a quarter of the world, re-read
/// everything), while edits made by anything else in between are still
/// synced.
#[test]
fn syncs_skip_the_simulations_own_writes() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::new(0.0, -10.0, 0.0));
    let balls: Vec<EntityId> = (0..3)
        .map(|i| ball(&mut w, Vec3::new(i as f32 * 2.0, 5.0, 0.0)))
        .collect();
    for b in &balls {
        w.get_mut::<RigidBody>(*b).unwrap().interpolate = true;
    }
    let pending = |p: &Physics, w: &World| {
        w.changes_since_skipping(p.change_cursor, &p.own_writes, usize::MAX)
            .0
    };
    step(&mut p, &mut w, 2);
    p.update_interpolation(&mut w, 0.5);
    assert!(w.has::<InterpolatedPose>(balls[0]));
    assert_eq!(p.awake_body_count(), 3);
    assert_eq!(pending(&p, &w), Changes::Entities(vec![]));
    // An edit between the simulation's writes is synced: the body teleports.
    w.get_mut::<Transform>(balls[0]).unwrap().translation.x = 10.0;
    p.update_interpolation(&mut w, 0.7);
    assert_eq!(pending(&p, &w), Changes::Entities(vec![balls[0]]));
    step(&mut p, &mut w, 1);
    assert_eq!(p.body_pose(balls[0]).unwrap().0.x, 10.0);
    assert_eq!(pending(&p, &w), Changes::Entities(vec![]));
}

/// A pile of awake bodies is written back with parallel passes over the ECS
/// (`Physics::write_back_roots`), with bit-identical results to the
/// sequential write-back, including the first one, which inserts the
/// missing velocities.
#[test]
fn parallel_write_backs_match_sequential_ones() {
    let run = |sequential: bool| {
        let mut w = World::new();
        floor(&mut w);
        let balls: Vec<EntityId> = (0..600)
            .map(|i| {
                ball(
                    &mut w,
                    Vec3::new(
                        (i % 10) as f32 * 1.1,
                        1.0 + (i / 100) as f32 * 1.1,
                        ((i / 10) % 10) as f32 * 1.1,
                    ),
                )
            })
            .collect();
        let mut p = Physics::new(Vec3::new(0.0, -10.0, 0.0));
        p.sequential_write_back = sequential;
        step(&mut p, &mut w, 1);
        assert!(balls.iter().all(|b| w.has::<Velocity>(*b)));
        w.get_mut::<Transform>(balls[7]).unwrap().translation.y += 3.0;
        step(&mut p, &mut w, 40);
        balls
            .iter()
            .map(|b| {
                let t = *w.get::<Transform>(*b).unwrap();
                let v = *w.get::<Velocity>(*b).unwrap();
                (
                    t.translation.to_array(),
                    t.rotation.to_array(),
                    v.linear.to_array(),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(run(false), run(true));
}

/// Resting and sleeping bodies cost nothing: once everything sleeps a step
/// writes nothing into the ECS (the change log stays empty) and no body
/// keeps a render pose.
#[test]
fn sleeping_bodies_are_left_alone() {
    let mut w = World::new();
    let mut p = Physics::default();
    floor(&mut w);
    let balls: Vec<EntityId> = (0..4)
        .map(|i| ball(&mut w, Vec3::new(i as f32 * 2.0, 1.0, 0.0)))
        .collect();
    for b in &balls {
        w.get_mut::<RigidBody>(*b).unwrap().interpolate = true;
    }
    step(&mut p, &mut w, 10);
    p.update_interpolation(&mut w, 0.5);
    assert!(balls.iter().all(|b| w.has::<InterpolatedPose>(*b)));
    step(&mut p, &mut w, 400);
    assert_eq!(p.awake_body_count(), 0);
    p.update_interpolation(&mut w, 0.5);
    assert!(balls.iter().all(|b| !w.has::<InterpolatedPose>(*b)));
    let rested: Vec<Transform> = balls
        .iter()
        .map(|b| *w.get::<Transform>(*b).unwrap())
        .collect();
    let quiet = w.change_cursor();
    step(&mut p, &mut w, 5);
    assert_eq!(w.changes_since(Some(quiet)).0, Changes::Entities(vec![]));
    // A push wakes a body; it moves and is written again.
    p.apply_impulse(balls[2], Vec3::new(0.0, 0.0, 2.0));
    step(&mut p, &mut w, 1);
    assert!(p.awake_body_count() > 0);
    assert_ne!(*w.get::<Transform>(balls[2]).unwrap(), rested[2]);
    assert_eq!(*w.get::<Transform>(balls[0]).unwrap(), rested[0]);
}

/// A fixed body parented to a dynamic one follows it, although only the
/// dynamic body is written back.
#[test]
fn fixed_children_follow_their_moving_parent() {
    let mut w = World::new();
    let mut p = Physics::new(Vec3::new(0.0, -10.0, 0.0));
    let parent = ball(&mut w, Vec3::new(0.0, 10.0, 0.0));
    let child = w.spawn();
    w.insert(child, Transform::from_translation(Vec3::X))
        .unwrap();
    w.insert(
        child,
        RigidBody {
            body_type: BodyType::Fixed,
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.set_parent(child, Some(parent)).unwrap();
    step(&mut p, &mut w, 30);
    w.update_global_transforms();
    let (parent_at, _) = p.body_pose(parent).unwrap();
    assert!(parent_at.y < 9.0, "{parent_at}");
    // The fixed child is synced one step behind its parent's write-back.
    let (child_at, _) = p.body_pose(child).unwrap();
    assert!(
        (child_at - w.global_transform(child).translation()).length() < 0.2,
        "{child_at} vs {}",
        w.global_transform(child).translation()
    );
}

/// The same edits give bit-identical results whether each sync compares
/// only the edited entities or every entity.
#[test]
fn incremental_syncs_match_full_ones() {
    fn scene() -> (World, Vec<EntityId>) {
        let mut w = World::new();
        floor(&mut w);
        let mut ids = Vec::new();
        for i in 0..12 {
            let b = ball(
                &mut w,
                Vec3::new((i % 4) as f32 * 0.9, 1.0 + (i / 4) as f32, 0.0),
            );
            if i % 3 == 0 {
                // A compound body: a box collider on a child entity.
                let part = w.spawn();
                w.insert(part, Transform::from_translation(Vec3::new(0.0, 0.6, 0.0)))
                    .unwrap();
                w.insert(
                    part,
                    Collider {
                        shape: ColliderShape::Box {
                            half_extents: Vec3::splat(0.2),
                        },
                        ..Collider::default()
                    },
                )
                .unwrap();
                w.set_parent(part, Some(b)).unwrap();
                ids.push(part);
            }
            if i % 4 == 1 {
                // A fixed body below a dynamic one: not written back, but
                // moved by the sync as its parent falls.
                let pin = w.spawn();
                w.insert(pin, Transform::from_translation(Vec3::new(0.0, 0.0, 0.7)))
                    .unwrap();
                w.insert(
                    pin,
                    RigidBody {
                        body_type: BodyType::Fixed,
                        ..RigidBody::default()
                    },
                )
                .unwrap();
                w.insert(
                    pin,
                    Collider {
                        shape: ColliderShape::Sphere { radius: 0.1 },
                        ..Collider::default()
                    },
                )
                .unwrap();
                w.set_parent(pin, Some(b)).unwrap();
            }
            ids.push(b);
        }
        (w, ids)
    }
    let run = |full: bool| {
        let (mut w, ids) = scene();
        let mut p = Physics::default();
        for t in 0..240 {
            match t {
                30 => w.get_mut::<Transform>(ids[1]).unwrap().translation.x += 3.0,
                60 => w.set_active(ids[4], false).unwrap(),
                90 => w.set_active(ids[4], true).unwrap(),
                100 => {
                    w.get_mut::<Collider>(ids[0]).unwrap().shape =
                        ColliderShape::Sphere { radius: 0.3 }
                }
                120 => {
                    w.despawn(ids[6]).unwrap();
                }
                150 => w.get_mut::<RigidBody>(ids[7]).unwrap().body_type = BodyType::Fixed,
                _ => {}
            }
            if full {
                p.change_cursor = None;
            }
            step(&mut p, &mut w, 1);
        }
        let mut poses: Vec<(EntityId, Vec3, Quat)> = p
            .bodies
            .keys()
            .map(|id| {
                let (t, r) = p.body_pose(*id).unwrap();
                (*id, t, r)
            })
            .collect();
        poses.sort_by_key(|(id, ..)| *id);
        poses
    };
    let incremental = run(false);
    let full = run(true);
    assert_eq!(incremental.len(), full.len());
    for (a, b) in incremental.iter().zip(&full) {
        assert_eq!(a.0, b.0);
        assert_eq!(a.1.to_array(), b.1.to_array(), "{:?}", a.0);
        assert_eq!(a.2.to_array(), b.2.to_array(), "{:?}", a.0);
    }
}

/// Among many sleeping bodies, only the few awake ones are visited (the
/// sparse path of `step` and `write_back`): a pushed body moves, is written
/// and interpolated, and the others stay exactly as they were.
#[test]
fn a_woken_body_among_many_sleeping_ones_moves_alone() {
    let mut w = World::new();
    let mut p = Physics::default();
    floor(&mut w);
    let balls: Vec<EntityId> = (0..64)
        .map(|i| {
            ball(
                &mut w,
                Vec3::new((i % 8) as f32 * 2.0, 0.5, (i / 8) as f32 * 2.0),
            )
        })
        .collect();
    for b in &balls {
        w.get_mut::<RigidBody>(*b).unwrap().interpolate = true;
    }
    for _ in 0..40 {
        step(&mut p, &mut w, 60);
        if p.awake_body_count() == 0 {
            break;
        }
    }
    assert_eq!(p.awake_body_count(), 0);
    let rested: Vec<Transform> = balls
        .iter()
        .map(|b| *w.get::<Transform>(*b).unwrap())
        .collect();
    let pushed = balls[27];
    // Straight up: it hops and lands where it was.
    p.apply_impulse(pushed, Vec3::new(0.0, 1.5, 0.0));
    step(&mut p, &mut w, 3);
    assert_eq!(p.awake_body_count(), 1);
    p.update_interpolation(&mut w, 0.5);
    for (b, rest) in balls.iter().zip(&rested) {
        let now = *w.get::<Transform>(*b).unwrap();
        if *b == pushed {
            assert!(now.translation.y > rest.translation.y + 0.05, "{now:?}");
            assert!(w.has::<InterpolatedPose>(*b));
            assert!(w.get::<Velocity>(*b).unwrap().linear.y > 0.0);
        } else {
            assert_eq!(now, *rest, "{b}");
            assert!(!w.has::<InterpolatedPose>(*b));
        }
    }
    // It lands and sleeps again: its velocity is written as zero.
    for _ in 0..40 {
        step(&mut p, &mut w, 60);
        if p.awake_body_count() == 0 {
            break;
        }
    }
    assert_eq!(p.awake_body_count(), 0);
    assert_eq!(w.get::<Velocity>(pushed).unwrap().linear, Vec3::ZERO);
    assert!(p.moving.is_empty());
}

/// A minivan of four wheels (the front ones steer) at `at`.
fn test_van(w: &mut World, at: Vec3) -> EntityId {
    let body = w.spawn_named("Van");
    w.insert(body, Transform::from_translation(at)).unwrap();
    w.insert(
        body,
        RigidBody {
            body_type: BodyType::Dynamic,
            mass: 40.0,
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.insert(body, Vehicle::default()).unwrap();
    w.insert(
        body,
        Collider {
            shape: ColliderShape::Box {
                half_extents: Vec3::new(0.48, 0.4, 1.16),
            },
            ..Collider::default()
        },
    )
    .unwrap();
    for (x, z) in [(0.57, 1.1), (0.57, -0.78), (-0.57, 1.1), (-0.57, -0.78)] {
        let wheel = w.spawn_named("Wheel");
        w.insert(wheel, Parent(body)).unwrap();
        w.insert(wheel, Transform::from_translation(Vec3::new(x, -0.3, z)))
            .unwrap();
        w.insert(
            wheel,
            VehicleWheel {
                radius: 0.25,
                suspension_stiffness: 40.0,
                traction: true,
                steering: z > 0.0,
                ..VehicleWheel::default()
            },
        )
        .unwrap();
    }
    body
}

/// Twelve vans driving into each other and over a loose plank for four
/// seconds; returns their final poses.
fn drive_vans(sequential: bool) -> Vec<([f32; 3], [f32; 4])> {
    let mut w = World::new();
    let f = floor(&mut w);
    w.get_mut::<Collider>(f).unwrap().shape = ColliderShape::Box {
        half_extents: Vec3::new(100.0, 0.5, 100.0),
    };
    let plank = ball(&mut w, Vec3::new(0.0, 0.5, 6.0));
    w.get_mut::<Collider>(plank).unwrap().shape = ColliderShape::Box {
        half_extents: Vec3::new(3.0, 0.15, 1.0),
    };
    let vans: Vec<EntityId> = (0..12)
        .map(|i| {
            let at = Vec3::new((i % 4) as f32 * 1.5 - 2.0, 0.8, (i / 4) as f32 * 3.5);
            test_van(&mut w, at)
        })
        .collect();
    for (i, &v) in vans.iter().enumerate() {
        *w.get_mut::<Vehicle>(v).unwrap() = Vehicle {
            engine_force: 40.0 + 10.0 * i as f32,
            brake: 0.0,
            steering: (i as f32 - 6.0) * 0.05,
        };
    }
    let mut p = Physics::new(Vec3::new(0.0, -9.81, 0.0));
    p.vehicles.sequential = sequential;
    step(&mut p, &mut w, 240);
    assert_eq!(p.vehicle_count(), 12);
    vans.iter()
        .map(|&v| {
            let t = *w.get::<Transform>(v).unwrap();
            (t.translation.to_array(), t.rotation.to_array())
        })
        .collect()
}

/// Many vehicles cast their wheel rays in parallel (`Vehicles::update`),
/// with bit-identical results to casting one vehicle after another, wheels
/// on other dynamic bodies included.
#[test]
fn parallel_vehicle_casts_match_sequential_ones() {
    let parallel = drive_vans(false);
    assert_eq!(parallel, drive_vans(true));
    // The vans did drive (more than 4 m from the origin).
    assert!(
        parallel.iter().all(|(t, _)| t[0].hypot(t[2]) > 4.0),
        "{parallel:?}"
    );
}

/// Small steps of several simulations at once share the small step pool
/// (one at a time, the others on their own pool) without waiting on each
/// other forever, and give the same results as one simulation alone.
#[test]
fn simultaneous_small_steps_finish_alike() {
    let alone = drive_vans(false);
    let results: Vec<_> = std::thread::scope(|scope| {
        let runs: Vec<_> = (0..6).map(|_| scope.spawn(|| drive_vans(false))).collect();
        runs.into_iter().map(|r| r.join().unwrap()).collect()
    });
    for r in results {
        assert_eq!(r, alone);
    }
}

/// Edits that outnumber the physics objects (an animated crowd writing its
/// bones every frame) make the sync compare every object once instead of
/// following each edit; a body moved among them is still synced.
#[test]
fn edits_beyond_the_cap_take_the_full_pass() {
    assert_eq!(sync_edit_cap(140_000, 2), 264);
    assert_eq!(sync_edit_cap(100, 1000), 100);
    assert_eq!(sync_edit_cap(usize::MAX, usize::MAX), usize::MAX);
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    let b = ball(&mut w, Vec3::ZERO);
    let bones: Vec<EntityId> = (0..2000)
        .map(|i| {
            let e = w.spawn();
            w.insert(e, Transform::from_translation(Vec3::X * i as f32))
                .unwrap();
            e
        })
        .collect();
    step(&mut p, &mut w, 1);
    for (i, &e) in bones.iter().enumerate() {
        w.get_mut::<Transform>(e).unwrap().translation.y = i as f32;
    }
    w.get_mut::<Transform>(b).unwrap().translation = Vec3::new(3.0, 4.0, 5.0);
    assert!(
        matches!(
            w.changes_since_skipping(p.change_cursor, &p.own_writes, sync_edit_cap(w.len(), 2)),
            (Changes::All, _)
        ),
        "the edits exceed the cap"
    );
    step(&mut p, &mut w, 1);
    let t = w.get::<Transform>(b).unwrap().translation;
    assert!(t.abs_diff_eq(Vec3::new(3.0, 4.0, 5.0), 1e-3), "{t}");
    let (at, _) = p.body_pose(b).unwrap();
    assert!(at.abs_diff_eq(Vec3::new(3.0, 4.0, 5.0), 1e-3), "{at}");
}

/// A pile spawned at once is stepped on every thread, not on the small-step
/// pool: its bodies count before rapier has woken them.
#[test]
fn a_spawned_pile_is_not_a_small_step() {
    let mut w = World::new();
    floor(&mut w);
    let mut p = Physics::default();
    step(&mut p, &mut w, 1);
    assert!(p.small_step(), "a floor alone");
    for i in 0..SMALL_STEP_BODIES + 1 {
        ball(&mut w, Vec3::new(i as f32 * 1.5 - 200.0, 1.0, 0.0));
    }
    w.update_global_transforms();
    p.sync_from_world(&w);
    assert_eq!(
        p.world.islands.num_active_bodies(),
        0,
        "rapier wakes them in the step"
    );
    assert!(!p.small_step(), "{} new bodies", SMALL_STEP_BODIES + 1);
}

#[test]
fn moved_fixed_bodies_are_reported() {
    let mut world = World::new();
    let f = floor(&mut world);
    let b = ball(&mut world, Vec3::new(0.0, 3.0, 0.0));
    let mut physics = Physics::new(Vec3::new(0.0, -9.81, 0.0));
    step(&mut physics, &mut world, 2);
    assert!(
        physics.take_moved_fixed().is_empty(),
        "creating is not moving"
    );
    // A script moves the floor (fixed) and the ball (dynamic) every step.
    for i in 1..=3 {
        world.get_mut::<Transform>(f).unwrap().translation.x = i as f32 * 0.1;
        world.get_mut::<Transform>(b).unwrap().translation.x = i as f32 * 0.1;
        step(&mut physics, &mut world, 1);
    }
    assert_eq!(physics.take_moved_fixed(), [f, f, f], "only the fixed body");
    assert!(physics.take_moved_fixed().is_empty(), "taken");
    step(&mut physics, &mut world, 2);
    assert!(physics.take_moved_fixed().is_empty(), "left alone");
    // A trigger may move however it likes (a spinning coin).
    world.get_mut::<Collider>(f).unwrap().is_sensor = true;
    step(&mut physics, &mut world, 1);
    for i in 1..=3 {
        world.get_mut::<Transform>(f).unwrap().translation.x = i as f32 * 0.2;
        step(&mut physics, &mut world, 1);
    }
    assert!(
        physics.take_moved_fixed().is_empty(),
        "triggers are not reported"
    );
}
