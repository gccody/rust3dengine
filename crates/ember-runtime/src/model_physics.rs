//! Physics components for placed glTF models, from the file's
//! `OMI_physics_body` / `OMI_physics_shape` extensions.
//!
//! Godot (and other tools) export collision with the model: bodies on some
//! nodes, collider and trigger shapes on others, and trimesh or convex
//! shapes that point at collision meshes no node draws. The renderer's glTF
//! parser decodes that into plain data ([`GltfNodePhysics`]); this module
//! turns it into Ember components when a model is instantiated, so placing
//! such a model (in the editor or with `world.spawn_model`) gives it its
//! authored collision without a separate collision file. Mesh shapes become
//! [`MeshColliderShape::GltfMesh`] references (the geometry stays in the
//! model and is loaded and shared by the physics), primitives become plain
//! [`Collider`] shapes.

use ember_core::glam::Vec3;
use ember_core::{
    BodyType, Collider, ColliderShape, EntityId, MeshCollider, MeshColliderShape, Parent,
    RigidBody, Transform, Velocity, World,
};
use ember_renderer::gltf_physics::{
    GltfMotionType, GltfNodePhysics, GltfPhysicsMotion, GltfPhysicsShape,
};

/// The rigid body (and initial velocity, when it has one) of a glTF body.
pub fn rigid_body(motion: &GltfPhysicsMotion) -> (RigidBody, Option<Velocity>) {
    let body_type = match motion.kind {
        GltfMotionType::Static => BodyType::Fixed,
        GltfMotionType::Kinematic => BodyType::KinematicPosition,
        GltfMotionType::Dynamic => BodyType::Dynamic,
    };
    let body = RigidBody {
        body_type,
        mass: motion.mass.unwrap_or(0.0),
        center_of_mass: motion.center_of_mass,
        gravity_scale: motion.gravity_factor,
        ..RigidBody::default()
    };
    let moving = motion.linear_velocity != Vec3::ZERO || motion.angular_velocity != Vec3::ZERO;
    let velocity = (moving && body_type == BodyType::Dynamic).then_some(Velocity {
        linear: motion.linear_velocity,
        angular: motion.angular_velocity,
    });
    (body, velocity)
}

/// The collider (and mesh collider, for mesh shapes) of a glTF shape;
/// `sensor` makes it a trigger. Mesh shapes refer to mesh `mesh` of `path`.
pub fn collider(
    shape: &GltfPhysicsShape,
    path: &str,
    sensor: bool,
) -> (Collider, Option<MeshCollider>) {
    let primitive = |shape: ColliderShape| Collider {
        shape,
        is_sensor: sensor,
        ..Collider::default()
    };
    let mesh = |mesh: usize, convex: bool| {
        (
            primitive(ColliderShape::default()),
            Some(MeshCollider {
                shape: MeshColliderShape::GltfMesh {
                    path: path.to_string(),
                    mesh,
                    convex,
                },
            }),
        )
    };
    match *shape {
        GltfPhysicsShape::Box { size } => (
            primitive(ColliderShape::Box {
                half_extents: size * 0.5,
            }),
            None,
        ),
        GltfPhysicsShape::Sphere { radius } => (primitive(ColliderShape::Sphere { radius }), None),
        // OMI heights include the caps; Ember's half height is the cylinder part's.
        GltfPhysicsShape::Capsule { radius, height } => (
            primitive(ColliderShape::Capsule {
                half_height: (height * 0.5 - radius).max(0.0),
                radius,
            }),
            None,
        ),
        GltfPhysicsShape::Cylinder { radius, height } => (
            primitive(ColliderShape::Cylinder {
                half_height: height * 0.5,
                radius,
            }),
            None,
        ),
        GltfPhysicsShape::Convex { mesh: m } => mesh(m, true),
        GltfPhysicsShape::Trimesh { mesh: m } => mesh(m, false),
    }
}

/// Adds the physics components of one instantiated node to its entity `id`.
/// A node with both a collider and a trigger keeps the collider and gets a
/// child entity for the trigger (an entity has one collider). Entities that
/// already have a collider or body keep theirs.
pub fn apply(world: &mut World, id: EntityId, physics: &GltfNodePhysics, path: &str) {
    if let Some(motion) = &physics.motion
        && !world.has::<RigidBody>(id)
    {
        let (body, velocity) = rigid_body(motion);
        let _ = world.insert(id, body);
        if let Some(v) = velocity {
            let _ = world.insert(id, v);
        }
    }
    let insert = |world: &mut World, target: EntityId, shape, sensor| {
        if world.has::<Collider>(target) || world.has::<MeshCollider>(target) {
            return;
        }
        let (c, mesh) = collider(shape, path, sensor);
        let _ = world.insert(target, c);
        if let Some(m) = mesh {
            let _ = world.insert(target, m);
        }
    };
    if let Some(shape) = &physics.collider {
        insert(world, id, shape, false);
    }
    if let Some(shape) = &physics.trigger {
        let target = if physics.collider.is_some() {
            let name = format!("{} Trigger", world.name(id));
            let child = world.spawn_named(name);
            let _ = world.insert(child, Transform::default());
            let _ = world.insert(child, Parent(id));
            child
        } else {
            id
        };
        insert(world, target, shape, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_and_bodies_map_to_components() {
        let (c, m) = collider(
            &GltfPhysicsShape::Capsule {
                radius: 0.5,
                height: 3.0,
            },
            "a.glb",
            true,
        );
        assert!(m.is_none() && c.is_sensor);
        assert_eq!(
            c.shape,
            ColliderShape::Capsule {
                half_height: 1.0,
                radius: 0.5
            }
        );
        let (c, _) = collider(
            &GltfPhysicsShape::Box {
                size: Vec3::new(2.0, 4.0, 6.0),
            },
            "a.glb",
            false,
        );
        assert_eq!(
            c.shape,
            ColliderShape::Box {
                half_extents: Vec3::new(1.0, 2.0, 3.0)
            }
        );
        let (_, m) = collider(&GltfPhysicsShape::Trimesh { mesh: 4 }, "a.glb", false);
        assert_eq!(
            m.unwrap().shape,
            MeshColliderShape::GltfMesh {
                path: "a.glb".into(),
                mesh: 4,
                convex: false
            }
        );
        let motion = GltfPhysicsMotion {
            kind: GltfMotionType::Dynamic,
            mass: Some(3.0),
            linear_velocity: Vec3::X,
            angular_velocity: Vec3::ZERO,
            center_of_mass: None,
            gravity_factor: 0.5,
        };
        let (body, v) = rigid_body(&motion);
        assert_eq!(body.body_type, BodyType::Dynamic);
        assert_eq!((body.mass, body.gravity_scale), (3.0, 0.5));
        assert_eq!(v.unwrap().linear, Vec3::X);
        let (body, v) = rigid_body(&GltfPhysicsMotion {
            kind: GltfMotionType::Static,
            mass: None,
            ..motion
        });
        assert_eq!((body.body_type, body.mass), (BodyType::Fixed, 0.0));
        assert!(v.is_none(), "static bodies do not move");
    }

    #[test]
    fn a_trigger_next_to_a_collider_gets_its_own_child() {
        let mut w = World::new();
        let e = w.spawn_named("Door");
        let physics = GltfNodePhysics {
            motion: None,
            collider: Some(GltfPhysicsShape::Sphere { radius: 1.0 }),
            trigger: Some(GltfPhysicsShape::Box { size: Vec3::ONE }),
        };
        apply(&mut w, e, &physics, "door.glb");
        assert!(!w.get::<Collider>(e).unwrap().is_sensor);
        let kids = w.children(e);
        assert_eq!(kids.len(), 1);
        assert!(w.get::<Collider>(kids[0]).unwrap().is_sensor);
        assert_eq!(w.name(kids[0]), "Door Trigger");
        // Existing components are kept.
        let f = w.spawn();
        w.insert(
            f,
            RigidBody {
                body_type: BodyType::KinematicVelocity,
                ..RigidBody::default()
            },
        )
        .unwrap();
        let only_body = GltfNodePhysics {
            motion: Some(GltfPhysicsMotion {
                kind: GltfMotionType::Dynamic,
                mass: None,
                linear_velocity: Vec3::ZERO,
                angular_velocity: Vec3::ZERO,
                center_of_mass: None,
                gravity_factor: 1.0,
            }),
            ..GltfNodePhysics::default()
        };
        apply(&mut w, f, &only_body, "x.glb");
        assert_eq!(
            w.get::<RigidBody>(f).unwrap().body_type,
            BodyType::KinematicVelocity
        );
    }
}
