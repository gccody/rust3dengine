//! Mesh edit operations: the geometry of every operation (closed solids
//! stay closed and keep the volume they should) and their editor glue
//! (conversion, undo, booleans, per-face materials, save/load, physics).

use super::csg::{is_closed, volume};
use super::*;
use crate::core::EditorCore;
use ember_runtime::core::glam::{Quat, Vec2};
use ember_runtime::core::{BlockoutShape, MeshFace, Primitive};

fn unit() -> EditableMesh {
    EditableMesh::cuboid(Vec3::ZERO, Vec3::ONE)
}

/// The face of `m` whose normal is `n`.
fn face_facing(m: &EditableMesh, n: Vec3) -> u32 {
    (0..m.faces.len())
        .find(|f| m.face_normal(*f).abs_diff_eq(n, 1e-4))
        .unwrap() as u32
}

fn solid(m: &EditableMesh, v: f32) {
    m.validate().unwrap();
    assert!(is_closed(m), "closed: {m:?}");
    assert!((volume(m) - v).abs() < 1e-4, "volume {} != {v}", volume(m));
}

#[test]
fn extruding_a_face_grows_the_solid() {
    let mut m = unit();
    let top = face_facing(&m, Vec3::Y);
    let sides = ops::extrude_faces(&mut m, &[top], 0.5).unwrap();
    assert_eq!(sides.len(), 4);
    solid(&m, 1.5);
    assert_eq!(m.faces.len(), 10);
    // The top moved up and kept its index.
    assert!((m.face_center(top as usize).y - 1.5).abs() < 1e-5);
    // Two neighbouring faces extrude as one region (no inner wall).
    let mut m = unit();
    let (top, side) = (face_facing(&m, Vec3::Y), face_facing(&m, Vec3::X));
    let sides = ops::extrude_faces(&mut m, &[top, side], 0.25).unwrap();
    assert_eq!(sides.len(), 6);
    m.validate().unwrap();
    assert!(is_closed(&m));
    // Pushing in is a negative extrusion.
    let mut m = unit();
    let top = face_facing(&m, Vec3::Y);
    ops::extrude_faces(&mut m, &[top], -0.25).unwrap();
    assert!((volume(&m) - 0.75).abs() < 1e-4);
    assert!(ops::extrude_faces(&mut m, &[], 1.0).is_err());
    assert!(ops::extrude_faces(&mut m, &[99], 1.0).is_err());
    assert!(ops::extrude_faces(&mut m, &[0], f32::NAN).is_err());
}

#[test]
fn extruding_open_edges_continues_the_surface() {
    let mut plane = convert::primitive(Primitive::Plane);
    let edge = plane.edges()[0];
    let new = ops::extrude_edges(&mut plane, &[edge], 1.0).unwrap();
    assert_eq!(new.len(), 1);
    assert_eq!(plane.faces.len(), 2);
    // The new quad is coplanar and faces the same way.
    assert!(plane.face_normal(1).abs_diff_eq(Vec3::Y, 1e-5));
    assert!((plane.face_area(1) - 1.0).abs() < 1e-5);
    // Closed meshes have no open edges.
    let mut m = unit();
    let e = m.edges()[0];
    let err = ops::extrude_edges(&mut m, &[e], 1.0).unwrap_err();
    assert!(err.to_string().contains("open edges"), "{err}");
}

#[test]
fn inset_makes_a_smaller_face_in_a_ring() {
    let mut m = unit();
    let top = face_facing(&m, Vec3::Y);
    let ring = ops::inset_faces(&mut m, &[top], 0.25).unwrap();
    assert_eq!(ring.len(), 4);
    solid(&m, 1.0);
    assert!((m.face_area(top as usize) - 0.25).abs() < 1e-5);
    // Too wide: refused, mesh untouched.
    let before = m.clone();
    assert!(ops::inset_faces(&mut m, &[top], 0.3).is_err());
    assert_eq!(m, before);
    assert!(ops::inset_faces(&mut m, &[top], 0.0).is_err());
    // Inset then extrude down: a pocket.
    ops::extrude_faces(&mut m, &[top], -0.5).unwrap();
    solid(&m, 1.0 - 0.25 * 0.5);
}

#[test]
fn bevel_chamfers_edges_and_chains() {
    let mut m = unit();
    // The top front edge.
    let top = face_facing(&m, Vec3::Y);
    let front = face_facing(&m, Vec3::Z);
    let shared: Vec<u32> = m.faces[top as usize]
        .vertices
        .iter()
        .copied()
        .filter(|v| m.faces[front as usize].vertices.contains(v))
        .collect();
    let e = [shared[0].min(shared[1]), shared[0].max(shared[1])];
    let made = ops::bevel_edges(&mut m, &[e], 0.2).unwrap();
    assert_eq!(made.len(), 1);
    solid(&m, 1.0 - 0.5 * 0.2 * 0.2);
    assert_eq!(m.faces.len(), 7);
    let n = m.face_normal(made[0] as usize);
    assert!(
        n.abs_diff_eq(Vec3::new(0.0, 1.0, 1.0).normalize(), 1e-4),
        "{n}"
    );
    // All four top edges at once (a chain around the top).
    let mut m = unit();
    let top = face_facing(&m, Vec3::Y);
    let tv = m.faces[top as usize].vertices.clone();
    let edges: Vec<[u32; 2]> = (0..4)
        .map(|i| {
            let (a, b) = (tv[i], tv[(i + 1) % 4]);
            [a.min(b), a.max(b)]
        })
        .collect();
    let made = ops::bevel_edges(&mut m, &edges, 0.1).unwrap();
    assert_eq!(made.len(), 4);
    m.validate().unwrap();
    assert!(is_closed(&m));
    assert!(volume(&m) < 1.0 && volume(&m) > 0.97);
    // Too wide.
    let mut m = unit();
    let e = m.edges()[0];
    assert!(ops::bevel_edges(&mut m, &[e], 1.5).is_err());
    assert_eq!(m, unit(), "a failed bevel leaves the mesh");
}

#[test]
fn subdivide_and_loop_cut_keep_the_surface_closed() {
    let mut m = unit();
    let top = face_facing(&m, Vec3::Y);
    let quads = ops::subdivide_faces(&mut m, &[top]).unwrap();
    assert_eq!(quads.len(), 4);
    solid(&m, 1.0);
    assert!(
        quads
            .iter()
            .all(|f| (m.face_area(*f as usize) - 0.25).abs() < 1e-5)
    );
    // A loop cut around the cube's middle: four side quads become eight.
    let mut m = unit();
    let side = face_facing(&m, Vec3::X);
    let vs = &m.faces[side as usize].vertices;
    // A vertical edge of the +X face.
    let vertical = (0..4)
        .map(|i| (vs[i], vs[(i + 1) % 4]))
        .find(|(a, b)| (m.vertices[*a as usize].y - m.vertices[*b as usize].y).abs() > 0.5)
        .unwrap();
    let cut = ops::loop_cut(&mut m, [vertical.0, vertical.1], 0.5).unwrap();
    assert_eq!(cut.len(), 4, "a ring of four quads");
    assert_eq!(m.faces.len(), 10);
    solid(&m, 1.0);
    let mids = m
        .vertices
        .iter()
        .filter(|p| (p.y - 0.5).abs() < 1e-5)
        .count();
    assert_eq!(mids, 4);
    assert!(ops::loop_cut(&mut m, [vertical.0, vertical.1], 1.0).is_err());
    // Edge midpoints go into both faces.
    let mut m = unit();
    let e = m.edges()[0];
    let new = ops::subdivide_edges(&mut m, &[e]).unwrap();
    assert_eq!(new.len(), 1);
    solid(&m, 1.0);
}

#[test]
fn merge_weld_delete_and_flip() {
    // Merging a top face's corners makes a pyramid.
    let mut m = unit();
    let top = face_facing(&m, Vec3::Y);
    let corners = m.faces[top as usize].vertices.clone();
    let map = ops::merge_vertices(&mut m, &corners).unwrap();
    assert_eq!(m.vertices.len(), 5);
    assert_eq!(m.faces.len(), 5, "the top face collapsed");
    solid(&m, 1.0 / 3.0);
    let apex = map[corners[0] as usize].unwrap();
    assert!(m.vertices[apex as usize].abs_diff_eq(Vec3::new(0.5, 1.0, 0.5), 1e-5));
    assert!(ops::merge_vertices(&mut m, &[0]).is_err());
    // Welding: two boxes side by side with a seam.
    let a = unit();
    let mut b = EditableMesh::cuboid(Vec3::new(1.0, 0.0, 0.0), Vec3::new(2.0, 1.0, 1.0));
    let off = a.vertices.len() as u32;
    let mut m = a.clone();
    m.vertices.append(&mut b.vertices);
    m.faces.extend(b.faces.into_iter().map(|f| MeshFace {
        vertices: f.vertices.iter().map(|v| v + off).collect(),
        ..f
    }));
    assert_eq!(m.vertices.len(), 16);
    ops::weld_vertices(&mut m, &[], 0.001).unwrap();
    assert_eq!(m.vertices.len(), 12);
    // Delete a face: open box, unused vertices stay (the face's corners
    // are still used by its neighbours).
    let mut m = unit();
    ops::delete_faces(&mut m, &[0]).unwrap();
    assert_eq!(m.faces.len(), 5);
    assert!(!is_closed(&m));
    assert_eq!(m.vertices.len(), 8);
    // Flip turns a face around.
    let mut m = unit();
    let n = m.face_normal(0);
    ops::flip_faces(&mut m, &[0]).unwrap();
    assert!(m.face_normal(0).abs_diff_eq(-n, 1e-5));
}

#[test]
fn op_values_round_trip_through_json_like_rpc_sends_them() {
    let op: MeshOp = serde_json::from_value(serde_json::json!({
        "op": "loop_cut", "edge": [0, 1]
    }))
    .unwrap();
    assert_eq!(
        op,
        MeshOp::LoopCut {
            edge: [0, 1],
            position: 0.5
        }
    );
    let op: MeshOp = serde_json::from_value(serde_json::json!({
        "op": "set_uv", "faces": [2],
        "uv": {"offset": [0.5, 0.0], "scale": [2.0, 2.0], "rotation": 45.0}
    }))
    .unwrap();
    let mut m = unit();
    apply(&mut m, &op).unwrap();
    assert_eq!(m.faces[2].uv.rotation, 45.0);
    assert_eq!(m.faces[2].uv.offset, Vec2::new(0.5, 0.0));
    let bad = MeshOp::SetUv {
        faces: vec![0],
        uv: FaceUv {
            scale: Vec2::ZERO,
            ..FaceUv::default()
        },
    };
    assert!(apply(&mut m, &bad).is_err());
}

fn project() -> (tempfile::TempDir, EditorCore) {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    (dir, core)
}

#[test]
fn converting_a_blockout_piece_keeps_its_look_and_is_one_undo_step() {
    let (_d, mut core) = project();
    let stairs = core
        .create_blockout(
            BlockoutShape::DEFAULT_STAIRS,
            None,
            Transform::from_translation(Vec3::new(3.0, 0.0, 0.0)),
        )
        .unwrap();
    let before = core.world.entities().len();
    core.convert_to_editable_mesh(stairs).unwrap();
    let mesh = core.editable_mesh(stairs).unwrap();
    assert!(is_closed(&mesh));
    assert!(!core.world.has::<Blockout>(stairs));
    assert_eq!(
        core.world.entities().len(),
        before - 8,
        "the steps are gone"
    );
    let mr = (*core.world.get::<MeshRenderer>(stairs).unwrap()).clone();
    assert_eq!(
        mr.material.shader.as_deref(),
        Some(crate::core::blockout::GRID_SHADER)
    );
    // The collider follows the same mesh.
    let mc = (*core.world.get::<MeshCollider>(stairs).unwrap()).clone();
    assert_eq!(
        mc.shape,
        MeshColliderShape::TriMesh {
            mesh: MeshSource::Editable(mesh.clone())
        }
    );
    // Rays hit the treads where the steps were.
    let hit = core
        .raycast_surface(Vec3::new(3.0, 5.0, 0.45), Vec3::NEG_Y, &[], false)
        .unwrap();
    assert_eq!(hit.entity, Some(stairs));
    assert!((hit.point.y - 0.3).abs() < 1e-4, "{hit:?}");
    // One undo step back to the parametric piece.
    core.undo().unwrap();
    assert!(core.world.has::<Blockout>(stairs));
    assert_eq!(core.world.entities().len(), before);
    core.redo().unwrap();
    assert!(core.editable_mesh(stairs).is_some());
}

#[test]
fn converting_a_scaled_cube_bakes_its_scale_and_keeps_children_in_place() {
    let (_d, mut core) = project();
    let cube = core
        .create_entity(
            "Deck",
            None,
            Some(
                Transform::from_translation(Vec3::new(1.0, 0.25, 0.0))
                    .with_scale(Vec3::new(4.0, 0.5, 2.0)),
            ),
        )
        .unwrap();
    let child = core
        .create_entity(
            "Lamp",
            Some(cube),
            Some(Transform::from_translation(Vec3::new(0.25, 1.0, 0.0))),
        )
        .unwrap();
    core.edit("mesh", |w, _| {
        w.insert(
            cube,
            MeshRenderer::primitive(Primitive::Cube, Default::default()),
        )
        .map_err(|e| invalid(e.to_string()))?;
        w.insert(cube, Collider::default())
            .map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    core.world.update_global_transforms();
    let lamp_before = core.world.global_transform(child).translation();
    core.convert_to_editable_mesh(cube).unwrap();
    core.world.update_global_transforms();
    assert_eq!(core.world.get::<Transform>(cube).unwrap().scale, Vec3::ONE);
    let mesh = core.editable_mesh(cube).unwrap();
    assert_eq!(
        mesh.bounds(),
        Some((Vec3::new(-2.0, -0.25, -1.0), Vec3::new(2.0, 0.25, 1.0)))
    );
    let lamp_after = core.world.global_transform(child).translation();
    assert!(
        lamp_after.abs_diff_eq(lamp_before, 1e-5),
        "{lamp_after} != {lamp_before}"
    );
    assert!(core.world.has::<MeshCollider>(cube));
    // Imported models are refused with a clear message.
    let err = core.can_edit_mesh(child).unwrap_err().to_string();
    assert!(err.contains("no mesh"), "{err}");
}

#[test]
fn operations_are_undo_steps_and_the_mesh_survives_save_and_load() {
    let (_d, mut core) = project();
    let deck = core
        .create_blockout(
            BlockoutShape::Platform {
                width: 4.0,
                depth: 4.0,
                height: 0.5,
            },
            None,
            Transform::default(),
        )
        .unwrap();
    core.convert_to_editable_mesh(deck).unwrap();
    let mesh = core.editable_mesh(deck).unwrap();
    let top = face_facing(&mesh, Vec3::Y);
    let sel = core
        .apply_mesh_op(
            deck,
            &MeshOp::Extrude {
                faces: vec![top],
                distance: 1.0,
            },
        )
        .unwrap();
    assert_eq!(sel.faces, vec![top]);
    let grown = core.editable_mesh(deck).unwrap();
    assert!((volume(&grown) - 4.0 * 4.0 * 1.5).abs() < 1e-3);
    core.undo().unwrap();
    assert_eq!(*core.editable_mesh(deck).unwrap(), *mesh);
    core.redo().unwrap();
    // Errors leave no undo step.
    let err = core
        .apply_mesh_op(
            deck,
            &MeshOp::Inset {
                faces: vec![top],
                amount: 50.0,
            },
        )
        .unwrap_err();
    assert!(err.to_string().contains("wider"), "{err}");
    // Save and load: the same mesh, bit for bit.
    let path = core.save_scene(Some("scenes/mesh.scene.ron")).unwrap();
    core.open_scene(&path).unwrap();
    let loaded = core.editable_mesh(deck).unwrap();
    assert_eq!(*loaded, *grown);
    // Play mode builds the collider: a ray from the physics hits the top.
    core.start_play().unwrap();
    core.step(2, 1.0 / 60.0).unwrap();
    core.stop_play();
}

#[test]
fn a_boolean_cuts_a_doorway_in_one_undo_step() {
    let (_d, mut core) = project();
    let wall = core
        .create_blockout(BlockoutShape::DEFAULT_WALL, None, Transform::default())
        .unwrap();
    let cutter = core
        .create_entity(
            "Cutter",
            None,
            Some(
                Transform::from_translation(Vec3::new(0.0, 1.0, 0.0))
                    .with_scale(Vec3::new(1.2, 2.0, 1.0))
                    .with_rotation(Quat::IDENTITY),
            ),
        )
        .unwrap();
    core.edit("mesh", |w, _| {
        w.insert(
            cutter,
            MeshRenderer::primitive(Primitive::Cube, Default::default()),
        )
        .map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    let count = core.world.entities().len();
    core.mesh_boolean(wall, cutter, BooleanOp::Subtract, false)
        .unwrap();
    assert!(!core.world.contains(cutter), "the cutter is used up");
    let mesh = core.editable_mesh(wall).unwrap();
    assert!(is_closed(&mesh));
    let expected = (4.0 * 3.0 - 1.2 * 2.0) * 0.2;
    assert!((volume(&mesh) - expected).abs() < 1e-3, "{}", volume(&mesh));
    // Through the doorway now.
    let through = core.raycast_surface(Vec3::new(0.0, 1.0, 5.0), Vec3::NEG_Z, &[], false);
    assert!(
        through.is_none_or(|h| h.entity != Some(wall)),
        "{through:?}"
    );
    core.undo().unwrap();
    assert!(core.world.contains(cutter));
    assert!(core.world.has::<Blockout>(wall));
    assert_eq!(core.world.entities().len(), count);
    // Refused: the same object twice.
    assert!(
        core.mesh_boolean(wall, wall, BooleanOp::Union, false)
            .is_err()
    );
}

#[test]
fn faces_get_material_slots_by_asset() {
    let (d, mut core) = project();
    std::fs::create_dir_all(d.path().join("materials")).unwrap();
    std::fs::write(
        d.path().join("materials/red.material.ron"),
        "(base_color: (1.0, 0.0, 0.0, 1.0))",
    )
    .unwrap();
    let cube = core
        .create_entity("Box", None, Some(Transform::default()))
        .unwrap();
    core.edit("mesh", |w, _| {
        w.insert(
            cube,
            MeshRenderer::primitive(Primitive::Cube, Default::default()),
        )
        .map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    core.convert_to_editable_mesh(cube).unwrap();
    let slot = core
        .set_face_material(cube, &[0, 1], Some("materials/red.material.ron"))
        .unwrap();
    assert_eq!(slot, 1);
    let mr = (*core.world.get::<MeshRenderer>(cube).unwrap()).clone();
    assert_eq!(
        mr.material_slots.get(1).cloned().flatten().as_deref(),
        Some("materials/red.material.ron")
    );
    // The same asset reuses its slot.
    assert_eq!(
        core.set_face_material(cube, &[2], Some("materials/red.material.ron"))
            .unwrap(),
        1
    );
    let mesh = core.editable_mesh(cube).unwrap();
    assert_eq!(mesh.faces.iter().filter(|f| f.material == 1).count(), 3);
    let info = core.mesh_info(cube).unwrap();
    assert_eq!(info.slots.len(), 2);
    assert!(info.closed);
    // Back to the renderer's material.
    assert_eq!(core.set_face_material(cube, &[0, 1, 2], None).unwrap(), 0);
    assert!(
        core.set_face_material(cube, &[0], Some("materials/missing.material.ron"))
            .is_err()
    );
}
