//! Scene helpers shared by the physics integration tests.

#![allow(dead_code)]

use ember_core::glam::{Quat, Vec3};
use ember_core::{BodyType, Collider, ColliderShape, EntityId, RigidBody, Transform, World};
use ember_physics::{ContactEvent, Physics};

/// The fixed step used by the tests (60 Hz).
pub const DT: f32 = 1.0 / 60.0;

/// A 40×1×40 fixed floor whose top face is at y = 0.
pub fn floor(world: &mut World) -> EntityId {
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

/// A dynamic ball of radius 0.5.
pub fn ball(world: &mut World, at: Vec3) -> EntityId {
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

/// A body of the given type with a box collider.
pub fn body_box(
    world: &mut World,
    body_type: BodyType,
    at: Vec3,
    rotation: Quat,
    half_extents: Vec3,
) -> EntityId {
    let b = world.spawn();
    world
        .insert(b, Transform::from_translation(at).with_rotation(rotation))
        .unwrap();
    world
        .insert(
            b,
            RigidBody {
                body_type,
                ..RigidBody::default()
            },
        )
        .unwrap();
    world
        .insert(
            b,
            Collider {
                shape: ColliderShape::Box { half_extents },
                ..Collider::default()
            },
        )
        .unwrap();
    b
}

/// Runs `steps` fixed steps exactly like the runtime does and returns the
/// collision events.
pub fn step(physics: &mut Physics, world: &mut World, steps: usize) -> Vec<ContactEvent> {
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

/// Local translation of an entity.
pub fn pos(world: &World, id: EntityId) -> Vec3 {
    world.get::<Transform>(id).unwrap().translation
}
