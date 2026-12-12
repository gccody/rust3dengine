//! Making editable meshes from what a level already has: built-in shapes
//! and parametric blockout pieces ("Convert to editable mesh", and the
//! inputs of a boolean).
//!
//! The result looks like what it replaces: a cube becomes six quads, a
//! wedge its five faces, a cylinder a smooth-shaded prism with flat caps,
//! and a blockout piece the union of its parts (a staircase is one solid
//! with an L-shaped profile per step, not a pile of boxes with hidden
//! faces inside).

use ember_runtime::core::editable_mesh::{EditableMesh, MeshFace};
use ember_runtime::core::glam::{Mat4, Vec3};
use ember_runtime::core::{Blockout, Primitive};
use ember_runtime::render::primitive_mesh;

use super::csg::{self, BooleanOp, CsgError, WELD_TOLERANCE};
use super::ops::compact;
use crate::core::blockout::piece_specs;

/// The editable mesh of a built-in shape in its canonical size (unit cube,
/// unit wedge, 1×1 plane, radius-0.5 cylinder/cone/sphere, 2 m capsule).
pub fn primitive(p: Primitive) -> EditableMesh {
    match p {
        Primitive::Cube => EditableMesh::cuboid(Vec3::splat(-0.5), Vec3::splat(0.5)),
        Primitive::Wedge => wedge(),
        Primitive::Plane => EditableMesh::new(
            vec![
                Vec3::new(-0.5, 0.0, -0.5),
                Vec3::new(-0.5, 0.0, 0.5),
                Vec3::new(0.5, 0.0, 0.5),
                Vec3::new(0.5, 0.0, -0.5),
            ],
            vec![MeshFace::new(vec![0, 1, 2, 3])],
        ),
        other => from_render_mesh(other),
    }
}

/// The unit wedge of [`Primitive::Wedge`]: bottom at `y = -0.5`, vertical
/// back face at `z = +0.5`, slope rising from the bottom's front edge.
fn wedge() -> EditableMesh {
    let v = |x: f32, y: f32, z: f32| Vec3::new(x, y, z);
    EditableMesh::new(
        vec![
            v(-0.5, -0.5, -0.5),
            v(0.5, -0.5, -0.5),
            v(-0.5, -0.5, 0.5),
            v(0.5, -0.5, 0.5),
            v(-0.5, 0.5, 0.5),
            v(0.5, 0.5, 0.5),
        ],
        vec![
            MeshFace::new(vec![0, 1, 3, 2]),
            MeshFace::new(vec![2, 3, 5, 4]),
            MeshFace::new(vec![0, 4, 5, 1]),
            MeshFace::new(vec![0, 2, 4]),
            MeshFace::new(vec![1, 5, 3]),
        ],
    )
}

/// A curved built-in shape from the renderer's own mesh: corners welded,
/// triangles merged into flat polygons, curved parts in smoothing group 1.
fn from_render_mesh(p: Primitive) -> EditableMesh {
    let data = primitive_mesh(p);
    let positions: Vec<Vec3> = data
        .vertices
        .iter()
        .map(|v| Vec3::from_array(v.position))
        .collect();
    let normals: Vec<Vec3> = data
        .vertices
        .iter()
        .map(|v| Vec3::from_array(v.normal))
        .collect();
    let mut welded: Vec<Vec3> = Vec::new();
    let mut map = Vec::with_capacity(positions.len());
    for p in &positions {
        let found = welded.iter().position(|w| w.distance(*p) <= WELD_TOLERANCE);
        map.push(match found {
            Some(i) => i as u32,
            None => {
                welded.push(*p);
                (welded.len() - 1) as u32
            }
        });
    }
    let mut faces = Vec::new();
    for t in data.indices.as_chunks::<3>().0 {
        let (a, b, c) = (t[0] as usize, t[1] as usize, t[2] as usize);
        let n = (positions[b] - positions[a])
            .cross(positions[c] - positions[a])
            .normalize_or_zero();
        if n == Vec3::ZERO {
            continue;
        }
        // A triangle whose corner normals differ from its own is curved.
        let curved = [a, b, c].iter().any(|i| normals[*i].dot(n) < 0.9995);
        let vs = vec![map[a], map[b], map[c]];
        if vs[0] == vs[1] || vs[1] == vs[2] || vs[0] == vs[2] {
            continue;
        }
        faces.push(MeshFace {
            vertices: vs,
            smooth: u32::from(curved),
            ..MeshFace::default()
        });
    }
    let mut mesh = EditableMesh::new(welded, faces);
    csg::merge_coplanar(&mut mesh);
    csg::remove_straight_corners(&mut mesh);
    compact(&mut mesh);
    mesh
}

/// `mesh` with every vertex transformed by `m` (faces reversed when `m`
/// mirrors, so they keep facing out).
pub fn transformed(mesh: &EditableMesh, m: Mat4) -> EditableMesh {
    let mut out = mesh.clone();
    for v in &mut out.vertices {
        *v = m.transform_point3(*v);
    }
    if m.determinant() < 0.0 {
        for f in &mut out.faces {
            f.vertices.reverse();
        }
    }
    out
}

/// The editable mesh of a blockout piece in the piece's own space: the
/// union of its parts.
pub fn blockout(piece: &Blockout) -> Result<EditableMesh, String> {
    let specs = piece_specs(piece)?;
    let mut acc: Option<EditableMesh> = None;
    for spec in specs {
        let part = transformed(
            &primitive(spec.mesh),
            Mat4::from(spec.transform.to_affine()),
        );
        acc = Some(match acc {
            None => part,
            Some(a) => match csg::boolean(&a, &part, BooleanOp::Union) {
                Ok(m) => m,
                Err(CsgError::EmptyResult(_)) => a,
                Err(e) => return Err(e.to_string()),
            },
        });
    }
    let mut mesh = acc.ok_or_else(|| "the piece has no parts".to_string())?;
    // A single part never went through a boolean: tidy it the same way.
    csg::merge_coplanar(&mut mesh);
    compact(&mut mesh);
    Ok(mesh)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::mesh_edit::csg::{is_closed, volume};
    use ember_runtime::core::{BlockoutPivot, BlockoutShape};

    #[test]
    fn built_in_shapes_become_closed_polygon_meshes() {
        for p in Primitive::ALL {
            let m = primitive(p);
            m.validate().unwrap();
            if p != Primitive::Plane {
                assert!(is_closed(&m), "{p:?} is closed");
                assert!(volume(&m) > 0.0, "{p:?} faces out");
            }
        }
        assert_eq!(primitive(Primitive::Cube).faces.len(), 6);
        assert_eq!(primitive(Primitive::Wedge).faces.len(), 5);
        assert!((volume(&primitive(Primitive::Wedge)) - 0.5).abs() < 1e-5);
        let cyl = primitive(Primitive::Cylinder);
        // Side quads (smooth) and two flat n-gon caps.
        let caps = cyl.faces.iter().filter(|f| f.smooth == 0).count();
        assert_eq!(caps, 2, "{} faces", cyl.faces.len());
        assert!(
            cyl.faces
                .iter()
                .filter(|f| f.smooth != 0)
                .all(|f| f.vertices.len() == 4)
        );
    }

    #[test]
    fn blockout_pieces_become_one_solid() {
        let stairs = Blockout {
            shape: BlockoutShape::DEFAULT_STAIRS,
            pivot: BlockoutPivot::LowEdge,
        };
        let m = blockout(&stairs).unwrap();
        assert!(is_closed(&m));
        // 8 steps, 15 cm × 30 cm, 2 m wide: a staircase profile.
        let expected: f32 = (1..=8).map(|i| 0.15 * i as f32 * 0.3 * 2.0).sum();
        assert!((volume(&m) - expected).abs() < 1e-3, "{}", volume(&m));
        // Two side faces (staircase n-gons), the back, the bottom and
        // 8 treads + 8 risers.
        assert_eq!(m.faces.len(), 2 + 1 + 1 + 16, "{m:?}");
        let door = Blockout::new(BlockoutShape::DEFAULT_DOOR_WALL);
        let w = blockout(&door).unwrap();
        assert!(is_closed(&w));
        assert!((volume(&w) - (4.0 * 3.0 - 1.2 * 2.3) * 0.2).abs() < 1e-3);
        let ramp = blockout(&Blockout::new(BlockoutShape::DEFAULT_RAMP)).unwrap();
        assert_eq!(ramp.faces.len(), 5);
    }

    #[test]
    fn mirrored_transforms_keep_faces_outward() {
        let m = transformed(
            &primitive(Primitive::Cube),
            Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0)),
        );
        assert!(volume(&m) > 0.0);
    }
}
