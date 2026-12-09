//! Triangle-mesh, convex-hull and heightfield colliders: contact accuracy,
//! shape sharing and validation of bad data.

mod common;

use std::sync::atomic::Ordering;

use common::*;
use ember_core::glam::{Quat, Vec3};
use ember_core::{
    BodyType, Collider, EntityId, MeshCollider, MeshColliderShape, MeshSource, RigidBody,
    Transform, World,
};
use ember_physics::{MeshGeometry, Physics};

fn gltf(path: &str) -> MeshSource {
    MeshSource::Gltf {
        path: path.into(),
        node: 0,
    }
}

fn mesh_entity(
    w: &mut World,
    at: Vec3,
    body: Option<BodyType>,
    shape: MeshColliderShape,
) -> EntityId {
    let e = w.spawn();
    w.insert(e, Transform::from_translation(at)).unwrap();
    if let Some(body_type) = body {
        w.insert(
            e,
            RigidBody {
                body_type,
                ..RigidBody::default()
            },
        )
        .unwrap();
    }
    w.insert(e, MeshCollider { shape }).unwrap();
    e
}

fn trimesh(path: &str) -> MeshColliderShape {
    MeshColliderShape::TriMesh { mesh: gltf(path) }
}

#[test]
fn ball_rests_on_a_triangle_mesh_and_rays_hit_its_faces() {
    let mut w = World::new();
    let mut p = Physics::default();
    p.set_mesh_provider(Box::new(
        TestMeshes::default().with("ground.glb", quad_mesh(10.0, 0.0)),
    ));
    let ground = mesh_entity(
        &mut w,
        Vec3::ZERO,
        Some(BodyType::Fixed),
        trimesh("ground.glb"),
    );
    let b = ball(&mut w, Vec3::new(1.0, 3.0, -2.0));
    step(&mut p, &mut w, 240);
    let rest = pos(&w, b);
    assert!((rest.y - 0.5).abs() < 0.01, "ball rests at {rest}");
    assert!(
        (rest.x - 1.0).abs() < 0.01 && (rest.z + 2.0).abs() < 0.01,
        "no drift: {rest}"
    );
    let hit = p
        .raycast(Vec3::new(3.0, 5.0, 3.0), Vec3::NEG_Y, 10.0, Some(b))
        .expect("ray hits the mesh");
    assert_eq!(hit.entity, ground);
    assert!(
        hit.normal.abs_diff_eq(Vec3::Y, 1e-4),
        "normal {}",
        hit.normal
    );
    assert!(hit.point.y.abs() < 1e-4);
    // Without a body the mesh is static geometry, and a kinematic mesh
    // also works.
    let mut w = World::new();
    let mut p = Physics::default();
    p.set_mesh_provider(Box::new(
        TestMeshes::default().with("ground.glb", quad_mesh(10.0, 0.0)),
    ));
    mesh_entity(&mut w, Vec3::ZERO, None, trimesh("ground.glb"));
    mesh_entity(
        &mut w,
        Vec3::new(30.0, 0.0, 0.0),
        Some(BodyType::KinematicPosition),
        trimesh("ground.glb"),
    );
    let a = ball(&mut w, Vec3::new(0.0, 2.0, 0.0));
    let k = ball(&mut w, Vec3::new(30.0, 2.0, 0.0));
    step(&mut p, &mut w, 180);
    assert!((pos(&w, a).y - 0.5).abs() < 0.01);
    assert!((pos(&w, k).y - 0.5).abs() < 0.01);
    assert_eq!(p.mesh_shape_count(), 1);
}

#[test]
fn a_thousand_instances_share_one_shape() {
    let mut w = World::new();
    let mut p = Physics::default();
    let provider = TestMeshes::default().with("rock.glb", cube_mesh());
    let calls = provider.calls.clone();
    p.set_mesh_provider(Box::new(provider));
    for i in 0..1000 {
        let x = (i % 40) as f32 * 2.0;
        let z = (i / 40) as f32 * 2.0;
        mesh_entity(
            &mut w,
            Vec3::new(x, 0.0, z),
            Some(BodyType::Fixed),
            trimesh("rock.glb"),
        );
    }
    step(&mut p, &mut w, 2);
    assert_eq!(p.collider_count(), 1000);
    assert_eq!(
        p.mesh_shape_count(),
        1,
        "one shape for the same mesh and scale"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1, "the mesh is loaded once");
    // A different scale is a different shape.
    let scaled = mesh_entity(
        &mut w,
        Vec3::new(0.0, 0.0, -10.0),
        Some(BodyType::Fixed),
        trimesh("rock.glb"),
    );
    w.get_mut::<Transform>(scaled).unwrap().scale = Vec3::splat(2.0);
    step(&mut p, &mut w, 1);
    assert_eq!(p.mesh_shape_count(), 2);
    let hit = p
        .raycast(Vec3::new(0.0, 5.0, -10.0), Vec3::NEG_Y, 10.0, None)
        .unwrap();
    // Mesh shapes use the scale rounded to 1% steps.
    assert!(
        (hit.point.y - 1.0).abs() < 0.005,
        "scaled cube top at {:?}",
        hit.point
    );
}

#[test]
fn convex_hulls_work_on_dynamic_bodies() {
    let mut w = World::new();
    let mut p = Physics::default();
    p.set_mesh_provider(Box::new(
        TestMeshes::default().with("crate.glb", cube_mesh()),
    ));
    floor(&mut w);
    let c = mesh_entity(
        &mut w,
        Vec3::new(0.0, 3.0, 0.0),
        Some(BodyType::Dynamic),
        MeshColliderShape::ConvexHull {
            mesh: gltf("crate.glb"),
        },
    );
    step(&mut p, &mut w, 240);
    assert!(
        (pos(&w, c).y - 0.5).abs() < 0.02,
        "hull rests at {}",
        pos(&w, c)
    );
    let mass = p.mass(c).unwrap();
    assert!((mass - 1.0).abs() < 1e-3, "unit cube of density 1: {mass}");
}

#[test]
fn heightfields_support_bodies_at_the_right_height() {
    let mut w = World::new();
    let mut p = Physics::default();
    // A 3x3 grid, 10 m wide, rising by 2 m from -Z to +Z.
    let heights = vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 2.0, 2.0, 2.0];
    let field = mesh_entity(
        &mut w,
        Vec3::ZERO,
        Some(BodyType::Fixed),
        MeshColliderShape::Heightfield {
            rows: 3,
            cols: 3,
            heights: heights.into(),
            size: Vec3::new(10.0, 1.0, 10.0),
        },
    );
    w.update_global_transforms();
    p.sync_from_world(&w);
    let at = |z: f32| {
        p.raycast(Vec3::new(1.0, 10.0, z), Vec3::NEG_Y, 20.0, None)
            .map(|h| (h.entity, h.point.y))
    };
    assert_eq!(at(-5.0 + 1e-3).map(|h| h.0), Some(field));
    assert!((at(-2.5).unwrap().1 - 0.5).abs() < 1e-3);
    assert!((at(0.0).unwrap().1 - 1.0).abs() < 1e-3);
    assert!((at(4.9).unwrap().1 - 1.98).abs() < 1e-3);
    let b = ball(&mut w, Vec3::new(0.0, 3.0, 0.0));
    w.get_mut::<RigidBody>(b).unwrap().lock_translation = [true, false, true];
    step(&mut p, &mut w, 180);
    assert!(
        (pos(&w, b).y - (1.0 + 0.5 * (1.0f32 + 0.04).sqrt())).abs() < 0.02,
        "{}",
        pos(&w, b)
    );
}

#[test]
fn bad_mesh_data_is_reported_once_and_never_panics() {
    let mut w = World::new();
    let mut p = Physics::default();
    let mut nan = quad_mesh(1.0, 0.0);
    nan.vertices[2].y = f32::NAN;
    let degenerate = MeshGeometry {
        vertices: vec![Vec3::ZERO, Vec3::X, Vec3::X * 2.0],
        triangles: vec![[0, 1, 2]],
    };
    p.set_mesh_provider(Box::new(
        TestMeshes::default()
            .with("nan.glb", nan)
            .with("empty.glb", MeshGeometry::default())
            .with("flat.glb", degenerate)
            .with("cube.glb", cube_mesh()),
    ));
    let cases: Vec<(MeshColliderShape, Option<BodyType>, &str)> = vec![
        (trimesh("nan.glb"), Some(BodyType::Fixed), "NaN"),
        (trimesh("empty.glb"), Some(BodyType::Fixed), "no vertices"),
        (trimesh("flat.glb"), None, "degenerate"),
        (trimesh("missing.glb"), None, "not found"),
        (
            MeshColliderShape::ConvexHull {
                mesh: gltf("flat.glb"),
            },
            None,
            "degenerate",
        ),
        (
            trimesh("cube.glb"),
            Some(BodyType::Dynamic),
            "fixed or kinematic",
        ),
        (
            MeshColliderShape::Heightfield {
                rows: 2,
                cols: 2,
                heights: vec![0.0; 3].into(),
                size: Vec3::ONE,
            },
            None,
            "needs 4 heights",
        ),
        (
            MeshColliderShape::Heightfield {
                rows: 2,
                cols: 2,
                heights: vec![0.0, f32::INFINITY, 0.0, 0.0].into(),
                size: Vec3::ONE,
            },
            None,
            "NaN or infinite",
        ),
        (
            MeshColliderShape::Heightfield {
                rows: 2,
                cols: 2,
                heights: vec![0.0; 4].into(),
                size: Vec3::ONE,
            },
            Some(BodyType::Dynamic),
            "fixed or kinematic",
        ),
    ];
    let mut ids = Vec::new();
    for (i, (shape, body, _)) in cases.iter().enumerate() {
        ids.push(mesh_entity(
            &mut w,
            Vec3::new(i as f32 * 5.0, 0.0, 0.0),
            *body,
            shape.clone(),
        ));
    }
    step(&mut p, &mut w, 10);
    let diags = p.drain_diagnostics();
    assert_eq!(diags.len(), cases.len(), "{diags:#?}");
    for ((_, _, expected), id) in cases.iter().zip(&ids) {
        let msg = diags
            .iter()
            .find(|d| d.starts_with(&format!("entity {id}:")))
            .unwrap_or_else(|| panic!("no diagnostic for {id}: {diags:#?}"));
        assert!(msg.contains(expected), "{msg} should mention {expected}");
        assert!(!p.has_collider(*id));
    }
    assert_eq!(p.collider_count(), 0);
    step(&mut p, &mut w, 10);
    assert!(p.drain_diagnostics().is_empty(), "reported once");

    // Fixing the data creates the collider and clears the problem.
    w.insert(
        ids[6],
        MeshCollider {
            shape: MeshColliderShape::Heightfield {
                rows: 2,
                cols: 2,
                heights: vec![0.0; 4].into(),
                size: Vec3::ONE,
            },
        },
    )
    .unwrap();
    w.get_mut::<RigidBody>(ids[5]).unwrap().body_type = BodyType::KinematicPosition;
    step(&mut p, &mut w, 1);
    assert!(p.has_collider(ids[6]) && p.has_collider(ids[5]));
    assert!(p.drain_diagnostics().is_empty());
}

#[test]
fn mesh_colliders_need_a_provider_and_keep_collider_settings() {
    let mut w = World::new();
    let mut p = Physics::default();
    let e = mesh_entity(&mut w, Vec3::ZERO, None, trimesh("ground.glb"));
    step(&mut p, &mut w, 1);
    assert!(p.drain_diagnostics()[0].contains("no mesh source"));
    assert!(!p.has_collider(e));

    // With a provider and a Collider: offset, rotation, layers and sensor
    // flags still apply to the mesh shape.
    let mut w = World::new();
    let mut p = Physics::new(Vec3::ZERO);
    p.set_mesh_provider(Box::new(
        TestMeshes::default().with("ground.glb", quad_mesh(1.0, 0.0)),
    ));
    let e = mesh_entity(
        &mut w,
        Vec3::ZERO,
        Some(BodyType::Fixed),
        trimesh("ground.glb"),
    );
    w.insert(
        e,
        Collider {
            offset: Vec3::new(0.0, 2.0, 0.0),
            rotation: Quat::from_rotation_x(std::f32::consts::PI),
            layers: 4,
            ..Collider::default()
        },
    )
    .unwrap();
    step(&mut p, &mut w, 1);
    let hit = p
        .raycast_with(
            Vec3::new(0.0, 5.0, 0.0),
            Vec3::NEG_Y,
            10.0,
            &ember_physics::QueryOptions::masked(4),
        )
        .expect("offset mesh is hit");
    assert!((hit.point.y - 2.0).abs() < 1e-4);
    assert!(
        p.raycast_with(
            Vec3::new(0.0, 5.0, 0.0),
            Vec3::NEG_Y,
            10.0,
            &ember_physics::QueryOptions::masked(1)
        )
        .is_none()
    );
    // Removing the mesh collider falls back to the primitive collider.
    w.remove::<MeshCollider>(e);
    step(&mut p, &mut w, 1);
    assert!(p.has_collider(e));
    let hit = p
        .raycast(Vec3::new(0.0, 5.0, 0.0), Vec3::NEG_Y, 10.0, None)
        .unwrap();
    assert!(
        (hit.point.y - 2.5).abs() < 1e-4,
        "default box at the offset: {:?}",
        hit.point
    );
}

/// The corners of an axis-aligned box of half extents `h`.
fn box_points(h: Vec3) -> Vec<Vec3> {
    (0..8)
        .map(|i| {
            Vec3::new(
                if i & 1 == 0 { -h.x } else { h.x },
                if i & 2 == 0 { -h.y } else { h.y },
                if i & 4 == 0 { -h.z } else { h.z },
            )
        })
        .collect()
}

#[test]
fn inline_shapes_collide_like_their_asset_twins() {
    let mut w = World::new();
    let mut p = Physics::default();
    // No mesh provider at all: inline geometry needs none.
    let quad = quad_mesh(10.0, 0.0);
    let ground = mesh_entity(
        &mut w,
        Vec3::ZERO,
        Some(BodyType::Fixed),
        MeshColliderShape::triangle_list(quad.vertices, quad.triangles).unwrap(),
    );
    let hull = mesh_entity(
        &mut w,
        Vec3::new(0.0, 3.0, 0.0),
        Some(BodyType::Dynamic),
        MeshColliderShape::convex_points(box_points(Vec3::splat(0.5))).unwrap(),
    );
    step(&mut p, &mut w, 240);
    assert!(p.drain_diagnostics().is_empty());
    assert!(
        (pos(&w, hull).y - 0.5).abs() < 0.02,
        "hull rests on the triangle list at {}",
        pos(&w, hull)
    );
    let mass = p.mass(hull).unwrap();
    assert!((mass - 1.0).abs() < 1e-3, "unit cube of density 1: {mass}");
    let hit = p
        .raycast(Vec3::new(4.0, 5.0, -4.0), Vec3::NEG_Y, 10.0, None)
        .expect("ray hits the triangle list");
    assert_eq!(hit.entity, ground);
    assert!(hit.point.y.abs() < 1e-4);

    // The entity's scale applies, as for every mesh shape.
    w.get_mut::<Transform>(hull).unwrap().scale = Vec3::splat(2.0);
    step(&mut p, &mut w, 240);
    assert!(
        (pos(&w, hull).y - 1.0).abs() < 0.03,
        "scaled hull rests at {}",
        pos(&w, hull)
    );
}

#[test]
fn equal_inline_shapes_share_one_built_shape() {
    let mut w = World::new();
    let mut p = Physics::default();
    // Separate allocations with the same content (as every instance of a
    // prefab has after loading) share one cached shape.
    for i in 0..4 {
        mesh_entity(
            &mut w,
            Vec3::new(i as f32 * 3.0, 0.0, 0.0),
            Some(BodyType::Fixed),
            MeshColliderShape::convex_points(box_points(Vec3::ONE)).unwrap(),
        );
    }
    let other = mesh_entity(
        &mut w,
        Vec3::new(0.0, 0.0, 9.0),
        Some(BodyType::Fixed),
        MeshColliderShape::convex_points(box_points(Vec3::splat(2.0))).unwrap(),
    );
    step(&mut p, &mut w, 1);
    assert_eq!(p.mesh_shape_count(), 2);
    // Replacing the points with new ones rebuilds the shape; an unchanged
    // component is not rebuilt.
    let before = p.mesh_shape_count();
    step(&mut p, &mut w, 5);
    assert_eq!(p.mesh_shape_count(), before);
    w.insert(
        other,
        MeshCollider {
            shape: MeshColliderShape::convex_points(box_points(Vec3::splat(3.0))).unwrap(),
        },
    )
    .unwrap();
    step(&mut p, &mut w, 1);
    let hit = p
        .raycast(Vec3::new(0.0, 10.0, 9.0), Vec3::NEG_Y, 20.0, None)
        .unwrap();
    assert!((hit.point.y - 3.0).abs() < 1e-3, "{}", hit.point);
}

#[test]
fn bad_inline_shapes_are_reported_and_never_panic() {
    let mut w = World::new();
    let mut p = Physics::default();
    let flat = MeshColliderShape::ConvexPoints {
        points: box_points(Vec3::new(1.0, 0.0, 1.0)).into(),
    };
    let nan = MeshColliderShape::ConvexPoints {
        points: vec![Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::splat(f32::NAN)].into(),
    };
    let few = MeshColliderShape::ConvexPoints {
        points: vec![Vec3::ZERO, Vec3::X].into(),
    };
    let out_of_range = MeshColliderShape::TriangleList {
        vertices: vec![Vec3::ZERO, Vec3::X, Vec3::Z].into(),
        triangles: vec![[0, 1, 7]].into(),
    };
    let degenerate = MeshColliderShape::TriangleList {
        vertices: vec![Vec3::ZERO, Vec3::X, Vec3::X * 2.0].into(),
        triangles: vec![[0, 1, 2]].into(),
    };
    let quad = quad_mesh(1.0, 0.0);
    let dynamic_tris = MeshColliderShape::TriangleList {
        vertices: quad.vertices.into(),
        triangles: quad.triangles.into(),
    };
    let cases: Vec<(MeshColliderShape, Option<BodyType>, &str)> = vec![
        (flat, None, "flat"),
        (nan, Some(BodyType::Dynamic), "NaN"),
        (few, None, "at least 4"),
        (out_of_range, None, "only 3 vertices"),
        (degenerate, None, "zero area"),
        (dynamic_tris, Some(BodyType::Dynamic), "fixed or kinematic"),
        (
            MeshColliderShape::GltfMesh {
                path: "town.glb".into(),
                mesh: 9,
                convex: false,
            },
            None,
            "no mesh source",
        ),
    ];
    let ids: Vec<EntityId> = cases
        .iter()
        .enumerate()
        .map(|(i, (shape, body, _))| {
            mesh_entity(
                &mut w,
                Vec3::new(i as f32 * 5.0, 0.0, 0.0),
                *body,
                shape.clone(),
            )
        })
        .collect();
    step(&mut p, &mut w, 5);
    let diags = p.drain_diagnostics();
    assert_eq!(diags.len(), cases.len(), "{diags:#?}");
    for ((_, _, expected), id) in cases.iter().zip(&ids) {
        let msg = diags
            .iter()
            .find(|d| d.starts_with(&format!("entity {id}:")))
            .unwrap_or_else(|| panic!("no diagnostic for {id}: {diags:#?}"));
        assert!(msg.contains(expected), "{msg} should mention {expected}");
        assert!(!p.has_collider(*id));
    }
    step(&mut p, &mut w, 5);
    assert!(p.drain_diagnostics().is_empty(), "reported once");
}

#[test]
fn gltf_mesh_shapes_load_meshes_by_index() {
    let mut w = World::new();
    let mut p = Physics::default();
    let meshes = TestMeshes::default()
        .with("town.glb#3", quad_mesh(10.0, 0.0))
        .with("town.glb#4", cube_mesh());
    let calls = meshes.calls.clone();
    p.set_mesh_provider(Box::new(meshes));
    mesh_entity(
        &mut w,
        Vec3::ZERO,
        None,
        MeshColliderShape::GltfMesh {
            path: "town.glb".into(),
            mesh: 3,
            convex: false,
        },
    );
    let crate_ = mesh_entity(
        &mut w,
        Vec3::new(0.0, 3.0, 0.0),
        Some(BodyType::Dynamic),
        MeshColliderShape::GltfMesh {
            path: "town.glb".into(),
            mesh: 4,
            convex: true,
        },
    );
    step(&mut p, &mut w, 240);
    assert!(p.drain_diagnostics().is_empty());
    assert!(
        (pos(&w, crate_).y - 0.5).abs() < 0.02,
        "{}",
        pos(&w, crate_)
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2, "each mesh loaded once");
}
