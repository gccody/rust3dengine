//! The Mesh Collider inspector section and the viewport wireframe of inline
//! collider geometry.
//!
//! Inline shapes ([`MeshColliderShape::ConvexPoints`],
//! [`MeshColliderShape::TriangleList`]) carry thousands of numbers that are
//! never edited by hand (converters and scripts write them), so the
//! inspector summarises them (kind, counts, size) and shows what is wrong
//! with them instead of listing every coordinate. The other shapes keep the
//! generic reflection editor. The wireframe lets users see a shape that has
//! no mesh renderer of its own.

use egui::{RichText, Ui};
use ember_runtime::core::glam::{Mat4, Vec3, Vec4};
use ember_runtime::core::{MeshCollider, MeshColliderShape};
use ember_runtime::renderer::DebugLine;
use serde_json::Value as Json;

use super::reflect::{self, FieldCtx};
use super::theme::PALETTE;
use super::widgets;

/// Most triangles of an inline triangle list drawn as a wireframe (bigger
/// lists draw this many; their bounds are still drawn).
pub const MAX_WIRE_TRIANGLES: usize = 8192;

/// Most points whose convex hull the wireframe computes each frame; bigger
/// point sets draw their bounding box only.
pub const MAX_WIRE_HULL_POINTS: usize = 2048;

/// The read-only rows the inspector shows for a mesh collider shape:
/// its kind and counts (and, for glTF meshes, where the mesh comes from).
pub fn summary_rows(shape: &MeshColliderShape) -> Vec<(&'static str, String)> {
    match shape {
        MeshColliderShape::ConvexPoints { points } => vec![
            ("Shape", "Inline convex hull".into()),
            ("Points", points.len().to_string()),
        ],
        MeshColliderShape::TriangleList {
            vertices,
            triangles,
        } => vec![
            ("Shape", "Inline triangle mesh".into()),
            ("Vertices", vertices.len().to_string()),
            ("Triangles", triangles.len().to_string()),
        ],
        MeshColliderShape::GltfMesh { path, mesh, convex } => vec![
            (
                "Shape",
                if *convex {
                    "Convex hull of a glTF mesh"
                } else {
                    "Triangles of a glTF mesh"
                }
                .into(),
            ),
            ("Model", path.clone()),
            ("Mesh", mesh.to_string()),
        ],
        MeshColliderShape::TriMesh { .. } => vec![("Shape", "Triangle mesh of a model".into())],
        MeshColliderShape::ConvexHull { .. } => vec![("Shape", "Convex hull of a model".into())],
        MeshColliderShape::Heightfield { rows, cols, .. } => {
            vec![("Shape", format!("Heightfield, {rows} × {cols} samples"))]
        }
    }
}

/// Size (bounding box extents) of an inline shape's points, `None` for
/// other shapes or invalid data.
pub fn inline_extent(shape: &MeshColliderShape) -> Option<Vec3> {
    let points = match shape {
        MeshColliderShape::ConvexPoints { points } => points,
        MeshColliderShape::TriangleList { vertices, .. } => vertices,
        _ => return None,
    };
    let (min, max) = bounds(points)?;
    Some(max - min)
}

/// Bounding box of finite `points`.
fn bounds(points: &[Vec3]) -> Option<(Vec3, Vec3)> {
    if points.is_empty() || !points.iter().all(|p| p.is_finite()) {
        return None;
    }
    Some(points.iter().fold(
        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
        |(lo, hi), p| (lo.min(*p), hi.max(*p)),
    ))
}

/// The inspector body: a summary and problems for inline shapes (which
/// cannot be edited here, only replaced), the generic editor otherwise.
/// Returns whether the JSON changed.
pub fn mesh_collider_ui(
    u: &mut Ui,
    collider: Option<&MeshCollider>,
    json: &mut Json,
    ctx: &mut FieldCtx<'_>,
) -> bool {
    let Some(collider) = collider else {
        return reflect::edit_object(u, "mesh_collider", json, ctx);
    };
    let shape = &collider.shape;
    for (label, value) in summary_rows(shape) {
        widgets::row(u, label, |u| {
            u.label(RichText::new(value).color(PALETTE.text));
        });
    }
    if !shape.is_convex() {
        u.label(
            RichText::new("Collides only on fixed or kinematic bodies (or without a body).")
                .small()
                .color(PALETTE.text_faint),
        );
    }
    if !shape.is_inline() {
        if matches!(shape, MeshColliderShape::GltfMesh { .. }) {
            return false;
        }
        return reflect::edit_object(u, "mesh_collider", json, ctx);
    }
    if let Some(size) = inline_extent(shape) {
        widgets::row(u, "Size", |u| {
            u.label(
                RichText::new(format!("{:.3} × {:.3} × {:.3}", size.x, size.y, size.z))
                    .color(PALETTE.text_dim),
            );
        });
    }
    if let Err(e) = shape.validate() {
        u.label(RichText::new(format!("⚠ {e}: no collider is created")).color(PALETTE.warning));
    }
    u.label(
        RichText::new(
            "The geometry is stored in the scene. Replace it with a converter, a script \
             (add_convex_collider / add_trimesh_collider) or the RPC API.",
        )
        .small()
        .color(PALETTE.text_faint),
    );
    false
}

/// Appends the wireframe of an inline mesh collider shape, placed by `m`
/// (the entity's world matrix times the collider's offset and rotation).
/// Asset-backed shapes draw nothing (their model is visible).
pub fn wire_lines(out: &mut Vec<DebugLine>, m: Mat4, shape: &MeshColliderShape, color: Vec4) {
    let line = |a: Vec3, b: Vec3| {
        ember_runtime::render::line(m.transform_point3(a), m.transform_point3(b), color)
    };
    match shape {
        MeshColliderShape::TriangleList {
            vertices,
            triangles,
        } => {
            let count = vertices.len();
            for t in triangles.iter().take(MAX_WIRE_TRIANGLES) {
                if t.iter().any(|&i| i as usize >= count) {
                    continue;
                }
                let [a, b, c] = t.map(|i| vertices[i as usize]);
                if !(a.is_finite() && b.is_finite() && c.is_finite()) {
                    continue;
                }
                out.extend([line(a, b), line(b, c), line(c, a)]);
            }
        }
        MeshColliderShape::ConvexPoints { points } => {
            let hull = (points.len() <= MAX_WIRE_HULL_POINTS)
                .then(|| ember_runtime::physics::convex_hull_mesh(points))
                .flatten();
            match hull {
                Some(h) => {
                    for t in &h.triangles {
                        let [a, b, c] = t.map(|i| h.vertices[i as usize]);
                        // Each edge is shared by two faces; draw it once.
                        for (p, q, i, j) in
                            [(a, b, t[0], t[1]), (b, c, t[1], t[2]), (c, a, t[2], t[0])]
                        {
                            if i < j {
                                out.push(line(p, q));
                            }
                        }
                    }
                }
                None => {
                    if let Some((lo, hi)) = bounds(points) {
                        box_wire(out, &line, lo, hi);
                    }
                }
            }
        }
        _ => {}
    }
}

/// The twelve edges of the box `lo`..`hi`.
fn box_wire(out: &mut Vec<DebugLine>, line: &dyn Fn(Vec3, Vec3) -> DebugLine, lo: Vec3, hi: Vec3) {
    let c = |i: usize| {
        Vec3::new(
            if i & 1 == 0 { lo.x } else { hi.x },
            if i & 2 == 0 { lo.y } else { hi.y },
            if i & 4 == 0 { lo.z } else { hi.z },
        )
    };
    for i in 0..8 {
        for bit in [1, 2, 4] {
            if i & bit == 0 {
                out.push(line(c(i), c(i | bit)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tetra() -> Vec<Vec3> {
        vec![Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::Z]
    }

    #[test]
    fn summaries_and_sizes() {
        let text = |shape: &MeshColliderShape| {
            summary_rows(shape)
                .into_iter()
                .map(|(l, v)| format!("{l}: {v}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let hull = MeshColliderShape::convex_points(tetra()).unwrap();
        assert_eq!(text(&hull), "Shape: Inline convex hull, Points: 4");
        assert_eq!(inline_extent(&hull), Some(Vec3::ONE));
        let list = MeshColliderShape::triangle_list(tetra(), vec![[0, 1, 2], [0, 2, 3]]).unwrap();
        assert_eq!(
            text(&list),
            "Shape: Inline triangle mesh, Vertices: 4, Triangles: 2"
        );
        let gltf = MeshColliderShape::GltfMesh {
            path: "a.glb".into(),
            mesh: 2,
            convex: false,
        };
        assert_eq!(
            text(&gltf),
            "Shape: Triangles of a glTF mesh, Model: a.glb, Mesh: 2"
        );
        assert_eq!(inline_extent(&gltf), None);
    }

    #[test]
    fn wireframes_of_inline_shapes() {
        let color = Vec4::ONE;
        let mut lines = Vec::new();
        let hull = MeshColliderShape::convex_points(tetra()).unwrap();
        wire_lines(&mut lines, Mat4::IDENTITY, &hull, color);
        assert_eq!(lines.len(), 6, "a tetrahedron has six edges");
        lines.clear();
        let moved = Mat4::from_translation(Vec3::Y * 10.0);
        let list = MeshColliderShape::triangle_list(tetra(), vec![[0, 1, 2]]).unwrap();
        wire_lines(&mut lines, moved, &list, color);
        assert_eq!(lines.len(), 3);
        assert!(lines.iter().all(|l| l.a.y >= 10.0 && l.b.y >= 10.0));
        // Invalid data draws what it can and never panics.
        lines.clear();
        let bad = MeshColliderShape::TriangleList {
            vertices: vec![Vec3::ZERO, Vec3::NAN, Vec3::X].into(),
            triangles: vec![[0, 1, 2], [0, 2, 9]].into(),
        };
        wire_lines(&mut lines, Mat4::IDENTITY, &bad, color);
        assert!(lines.is_empty());
        let flat = MeshColliderShape::ConvexPoints {
            points: vec![Vec3::ZERO, Vec3::X].into(),
        };
        wire_lines(&mut lines, Mat4::IDENTITY, &flat, color);
        assert_eq!(lines.len(), 12, "too few points for a hull: bounding box");
    }
}
