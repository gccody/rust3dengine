//! Scene helpers shared by the physics integration tests.

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ember_core::glam::{Quat, Vec3};
use ember_core::{
    BodyType, Collider, ColliderShape, EntityId, MeshSource, RigidBody, Transform, World,
};
use ember_physics::{ContactEvent, MeshGeometry, MeshProvider, Physics};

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

/// A mesh provider serving in-memory meshes by glTF path and counting how
/// often it is asked.
#[derive(Clone, Debug, Default)]
pub struct TestMeshes {
    pub meshes: HashMap<String, Arc<MeshGeometry>>,
    pub calls: Arc<AtomicUsize>,
}

impl TestMeshes {
    /// Adds a mesh served for `MeshSource::Gltf { path, .. }`.
    pub fn with(mut self, path: &str, mesh: MeshGeometry) -> Self {
        self.meshes.insert(path.to_string(), Arc::new(mesh));
        self
    }
}

impl MeshProvider for TestMeshes {
    fn mesh(&self, source: &MeshSource) -> Result<Arc<MeshGeometry>, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match source {
            MeshSource::Gltf { path, .. } => self
                .meshes
                .get(path)
                .cloned()
                .ok_or_else(|| format!("{path}: not found")),
            MeshSource::Primitive(p) => Err(format!("no primitive {p:?} in tests")),
            MeshSource::Editable(m) => {
                let (vertices, triangles) = m.collision_triangles();
                Ok(Arc::new(MeshGeometry {
                    vertices,
                    triangles,
                }))
            }
            MeshSource::Generated(m) => {
                let (vertices, triangles) = m.collision_triangles();
                Ok(Arc::new(MeshGeometry {
                    vertices,
                    triangles,
                }))
            }
        }
    }

    /// Serves `"<path>#<mesh>"` entries for glTF mesh indices.
    fn gltf_mesh(&self, path: &str, mesh: usize) -> Result<Arc<MeshGeometry>, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.meshes
            .get(&format!("{path}#{mesh}"))
            .cloned()
            .ok_or_else(|| format!("{path} mesh {mesh}: not found"))
    }
}

/// A flat square of side `2 * half` at height `y`, facing up.
pub fn quad_mesh(half: f32, y: f32) -> MeshGeometry {
    MeshGeometry {
        vertices: vec![
            Vec3::new(-half, y, -half),
            Vec3::new(half, y, -half),
            Vec3::new(half, y, half),
            Vec3::new(-half, y, half),
        ],
        triangles: vec![[0, 2, 1], [0, 3, 2]],
    }
}

/// A unit cube (side 1) centred on the origin.
pub fn cube_mesh() -> MeshGeometry {
    let mut vertices = Vec::new();
    for i in 0..8 {
        vertices.push(Vec3::new(
            if i & 1 == 0 { -0.5 } else { 0.5 },
            if i & 2 == 0 { -0.5 } else { 0.5 },
            if i & 4 == 0 { -0.5 } else { 0.5 },
        ));
    }
    let triangles = vec![
        [0, 2, 1],
        [1, 2, 3],
        [4, 5, 6],
        [5, 7, 6],
        [0, 1, 4],
        [1, 5, 4],
        [2, 6, 3],
        [3, 6, 7],
        [0, 4, 2],
        [2, 4, 6],
        [1, 3, 5],
        [3, 7, 5],
    ];
    MeshGeometry {
        vertices,
        triangles,
    }
}
