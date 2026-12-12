//! Editable polygon meshes stored in the scene itself.
//!
//! Level designers block out with boxes and then need angled and cut
//! geometry: a bevelled ledge, a doorway cut into a deck, an extruded
//! balcony. An [`EditableMesh`] is the polygon mesh behind that workflow
//! (ProBuilder's `ProBuilderMesh`, Unreal's modeling-mode static meshes):
//! vertex positions and n-gon faces, each face with a material slot, a
//! smoothing group and a planar UV projection. The editor edits it
//! (`ember-editor`'s mesh edit mode); the renderer, physics and navigation
//! only *read* it through [`EditableMesh::triangulate`] and
//! [`EditableMesh::collision_triangles`].
//!
//! The mesh lives in [`crate::MeshSource::Editable`], so a scene, prefab or
//! exported game carries it with no sidecar asset, undo snapshots share it
//! (`Arc`), and every system that already follows a mesh renderer's source
//! (drawing, picking, snapping, mesh colliders, navmesh baking) follows it
//! too. Equality and hashing compare the exact bits of the coordinates, so
//! two copies of the same mesh share one GPU mesh and one collider shape.
//!
//! Data from a scene file is untrusted: [`EditableMesh::validate`] reports
//! what is wrong, and the readers never panic on a broken mesh (faces with
//! indices out of range, fewer than three corners or non-finite corners are
//! skipped).

use std::hash::{Hash, Hasher};

use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};

/// Most vertices one editable mesh may have.
pub const MAX_MESH_VERTICES: usize = 1 << 16;
/// Most faces one editable mesh may have.
pub const MAX_MESH_FACES: usize = 1 << 16;
/// Most corners one face may have.
pub const MAX_FACE_VERTICES: usize = 1024;
/// Most material slots a face may refer to (`material < MAX_MATERIAL_SLOTS`).
pub const MAX_MATERIAL_SLOTS: u32 = 64;

/// Why an [`EditableMesh`] cannot be used as it is.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EditableMeshError {
    /// More vertices, faces or face corners than the limits allow.
    #[error("the mesh has {count} {what} (at most {max} are supported)")]
    TooMany {
        /// `"vertices"`, `"faces"` or `"corners in one face"`.
        what: &'static str,
        /// How many there are.
        count: usize,
        /// The limit.
        max: usize,
    },
    /// A vertex coordinate is NaN or infinite.
    #[error("vertex {0} is NaN or infinite")]
    NonFinite(usize),
    /// A face refers to a vertex that does not exist.
    #[error("face {face} uses vertex {vertex}, but the mesh has {count} vertices")]
    BadIndex {
        /// The face.
        face: usize,
        /// The index it uses.
        vertex: u32,
        /// How many vertices there are.
        count: usize,
    },
    /// A face with fewer than three distinct corners.
    #[error("face {0} has fewer than three corners")]
    Degenerate(usize),
    /// A face uses the same vertex twice.
    #[error("face {face} uses vertex {vertex} more than once")]
    RepeatedVertex {
        /// The face.
        face: usize,
        /// The repeated vertex.
        vertex: u32,
    },
    /// A face's material slot is past [`MAX_MATERIAL_SLOTS`].
    #[error("face {face} uses material slot {slot} (slots go up to {max})")]
    BadMaterial {
        /// The face.
        face: usize,
        /// Its slot.
        slot: u32,
        /// The highest slot.
        max: u32,
    },
    /// A face's UV settings are not finite or scale by zero.
    #[error("face {0} has a UV scale of zero or a non-finite UV setting")]
    BadUv(usize),
}

/// How a face's texture coordinates are made: the face is projected onto
/// the axis plane its normal faces most (a box projection, one metre per
/// UV unit), then scaled, rotated and offset.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct FaceUv {
    /// Added to the coordinates last (in UV units).
    pub offset: Vec2,
    /// Tiling: 2 repeats a texture twice per metre. Never zero.
    pub scale: Vec2,
    /// Rotation of the texture on the face, in degrees (counter-clockwise).
    pub rotation: f32,
}

impl Default for FaceUv {
    fn default() -> Self {
        Self {
            offset: Vec2::ZERO,
            scale: Vec2::ONE,
            rotation: 0.0,
        }
    }
}

impl FaceUv {
    /// Is this the default projection (one metre per unit, no rotation)?
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Are all settings finite with a non-zero scale?
    pub fn is_valid(&self) -> bool {
        self.offset.is_finite()
            && self.scale.is_finite()
            && self.rotation.is_finite()
            && self.scale.x != 0.0
            && self.scale.y != 0.0
    }

    /// The texture coordinate of the planar coordinate `planar` (metres).
    pub fn apply(&self, planar: Vec2) -> Vec2 {
        if !self.is_valid() {
            return planar;
        }
        let scaled = planar * self.scale;
        Vec2::from_angle(self.rotation.to_radians()).rotate(scaled) + self.offset
    }
}

impl PartialEq for FaceUv {
    fn eq(&self, other: &Self) -> bool {
        self.bits() == other.bits()
    }
}

impl Eq for FaceUv {}

impl Hash for FaceUv {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.bits().hash(state);
    }
}

impl FaceUv {
    fn bits(&self) -> [u32; 5] {
        [
            self.offset.x.to_bits(),
            self.offset.y.to_bits(),
            self.scale.x.to_bits(),
            self.scale.y.to_bits(),
            self.rotation.to_bits(),
        ]
    }
}

fn is_zero(v: &u32) -> bool {
    *v == 0
}

/// One polygon of an [`EditableMesh`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MeshFace {
    /// The corners, counter-clockwise seen from the front (the side the
    /// face's normal points to). Any simple polygon, convex or not; it
    /// should be planar (a bent face is drawn as its triangulation).
    pub vertices: Vec<u32>,
    /// Material slot: 0 draws with the mesh renderer's material; slot `n`
    /// with `MeshRenderer::material_slots[n]` when that is set (else the
    /// renderer's material too).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub material: u32,
    /// Smoothing group: faces sharing a non-zero group share their vertex
    /// normals (a cylinder's side); 0 keeps the face flat (hard edges).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub smooth: u32,
    /// Texture projection.
    #[serde(default, skip_serializing_if = "FaceUv::is_default")]
    pub uv: FaceUv,
}

impl MeshFace {
    /// A face with the given corners and default settings.
    pub fn new(vertices: Vec<u32>) -> Self {
        Self {
            vertices,
            ..Self::default()
        }
    }

    /// The face's edges as `(from, to)` vertex pairs in winding order.
    pub fn edges(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        let n = self.vertices.len();
        (0..n).map(move |i| (self.vertices[i], self.vertices[(i + 1) % n]))
    }
}

/// A polygon mesh stored in the scene (see the module docs).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EditableMesh {
    /// Corner positions in the entity's space (metres).
    pub vertices: Vec<Vec3>,
    /// The polygons.
    pub faces: Vec<MeshFace>,
}

impl PartialEq for EditableMesh {
    fn eq(&self, other: &Self) -> bool {
        self.vertices.len() == other.vertices.len()
            && self
                .vertices
                .iter()
                .zip(&other.vertices)
                .all(|(a, b)| vec_bits(*a) == vec_bits(*b))
            && self.faces == other.faces
    }
}

impl Eq for EditableMesh {}

impl Hash for EditableMesh {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.vertices.len().hash(state);
        for v in &self.vertices {
            vec_bits(*v).hash(state);
        }
        self.faces.hash(state);
    }
}

fn vec_bits(v: Vec3) -> [u32; 3] {
    v.to_array().map(f32::to_bits)
}

/// One run of triangles drawn with one material slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeshPart {
    /// The material slot.
    pub material: u32,
    /// First index (into [`MeshTriangles::indices`]).
    pub first: u32,
    /// Number of indices (three per triangle).
    pub count: u32,
}

/// Render-ready triangles of an [`EditableMesh`]: every face gets its own
/// corners (so flat faces keep hard edges and their own UVs), grouped by
/// material slot.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MeshTriangles {
    /// Corner positions.
    pub positions: Vec<Vec3>,
    /// Unit normals.
    pub normals: Vec<Vec3>,
    /// Texture coordinates.
    pub uvs: Vec<Vec2>,
    /// Counter-clockwise triangles, three indices each, grouped by part.
    pub indices: Vec<u32>,
    /// The material runs, ascending by slot.
    pub parts: Vec<MeshPart>,
    /// The face each triangle came from (one entry per triangle).
    pub triangle_faces: Vec<u32>,
}

impl EditableMesh {
    /// A mesh from positions and faces (no checks; see [`Self::validate`]).
    pub fn new(vertices: Vec<Vec3>, faces: Vec<MeshFace>) -> Self {
        Self { vertices, faces }
    }

    /// An axis-aligned box from `min` to `max`, six quads facing out.
    pub fn cuboid(min: Vec3, max: Vec3) -> Self {
        let v = |x: bool, y: bool, z: bool| {
            Vec3::new(
                if x { max.x } else { min.x },
                if y { max.y } else { min.y },
                if z { max.z } else { min.z },
            )
        };
        // Index = x + 2y + 4z.
        let vertices = (0..8)
            .map(|i| v(i & 1 != 0, i & 2 != 0, i & 4 != 0))
            .collect();
        let quads: [[u32; 4]; 6] = [
            [1, 3, 7, 5], // +X
            [0, 4, 6, 2], // -X
            [2, 6, 7, 3], // +Y
            [0, 1, 5, 4], // -Y
            [4, 5, 7, 6], // +Z
            [0, 2, 3, 1], // -Z
        ];
        Self {
            vertices,
            faces: quads.iter().map(|q| MeshFace::new(q.to_vec())).collect(),
        }
    }

    /// A closed prism standing on `y = 0`: an elliptic cylinder of `radius`
    /// (X and Z), `height` tall, with `sides` flat sides (3..=128) that
    /// shade smoothly and flat caps.
    pub fn cylinder(radius: Vec2, height: f32, sides: u32) -> Self {
        let n = sides.clamp(3, 128);
        let mut vertices = Vec::with_capacity(n as usize * 2);
        for y in [0.0, height] {
            for i in 0..n {
                let a = i as f32 / n as f32 * std::f32::consts::TAU;
                vertices.push(Vec3::new(a.cos() * radius.x, y, -a.sin() * radius.y));
            }
        }
        let mut faces = Vec::with_capacity(n as usize + 2);
        for i in 0..n {
            let j = (i + 1) % n;
            faces.push(MeshFace {
                vertices: vec![i, j, n + j, n + i],
                smooth: 1,
                ..MeshFace::default()
            });
        }
        // Bottom faces down (clockwise from above), top faces up.
        faces.push(MeshFace::new((0..n).rev().collect()));
        faces.push(MeshFace::new((n..2 * n).collect()));
        Self { vertices, faces }
    }

    /// Checks the limits, finiteness, indices, corner counts, material
    /// slots and UV settings.
    pub fn validate(&self) -> Result<(), EditableMeshError> {
        if self.vertices.len() > MAX_MESH_VERTICES {
            return Err(EditableMeshError::TooMany {
                what: "vertices",
                count: self.vertices.len(),
                max: MAX_MESH_VERTICES,
            });
        }
        if self.faces.len() > MAX_MESH_FACES {
            return Err(EditableMeshError::TooMany {
                what: "faces",
                count: self.faces.len(),
                max: MAX_MESH_FACES,
            });
        }
        if let Some(i) = self.vertices.iter().position(|v| !v.is_finite()) {
            return Err(EditableMeshError::NonFinite(i));
        }
        let count = self.vertices.len();
        for (fi, f) in self.faces.iter().enumerate() {
            if f.vertices.len() > MAX_FACE_VERTICES {
                return Err(EditableMeshError::TooMany {
                    what: "corners in one face",
                    count: f.vertices.len(),
                    max: MAX_FACE_VERTICES,
                });
            }
            if f.vertices.len() < 3 {
                return Err(EditableMeshError::Degenerate(fi));
            }
            if let Some(&v) = f.vertices.iter().find(|v| **v as usize >= count) {
                return Err(EditableMeshError::BadIndex {
                    face: fi,
                    vertex: v,
                    count,
                });
            }
            let mut seen = f.vertices.clone();
            seen.sort_unstable();
            if let Some(w) = seen.windows(2).find(|w| w[0] == w[1]) {
                return Err(EditableMeshError::RepeatedVertex {
                    face: fi,
                    vertex: w[0],
                });
            }
            if f.material >= MAX_MATERIAL_SLOTS {
                return Err(EditableMeshError::BadMaterial {
                    face: fi,
                    slot: f.material,
                    max: MAX_MATERIAL_SLOTS - 1,
                });
            }
            if !f.uv.is_valid() {
                return Err(EditableMeshError::BadUv(fi));
            }
        }
        Ok(())
    }

    /// Is face `f` usable (enough corners, every index in range, finite)?
    fn face_ok(&self, f: &MeshFace) -> bool {
        f.vertices.len() >= 3
            && f.vertices.len() <= MAX_FACE_VERTICES
            && f.vertices
                .iter()
                .all(|&v| self.vertices.get(v as usize).is_some_and(|p| p.is_finite()))
    }

    /// Positions of face `f`'s corners (empty for an unusable face).
    pub fn face_points(&self, f: usize) -> Vec<Vec3> {
        match self.faces.get(f) {
            Some(face) if self.face_ok(face) => face
                .vertices
                .iter()
                .map(|&v| self.vertices[v as usize])
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Unit normal of face `f` (Newell's method, robust for bent and
    /// concave polygons); zero for a degenerate or unusable face.
    pub fn face_normal(&self, f: usize) -> Vec3 {
        polygon_normal(&self.face_points(f))
    }

    /// Area of face `f` (of its Newell polygon).
    pub fn face_area(&self, f: usize) -> f32 {
        polygon_area_vector(&self.face_points(f)).length() * 0.5
    }

    /// Centroid of face `f`'s corners (zero for an unusable face).
    pub fn face_center(&self, f: usize) -> Vec3 {
        let p = self.face_points(f);
        if p.is_empty() {
            return Vec3::ZERO;
        }
        p.iter().copied().sum::<Vec3>() / p.len() as f32
    }

    /// Every edge once, as `[low, high]` vertex pairs in ascending order.
    pub fn edges(&self) -> Vec<[u32; 2]> {
        let mut out: Vec<[u32; 2]> = self
            .faces
            .iter()
            .filter(|f| self.face_ok(f))
            .flat_map(|f| f.edges().map(|(a, b)| [a.min(b), a.max(b)]))
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Bounding box of the vertices used by faces (`None` without any).
    pub fn bounds(&self) -> Option<(Vec3, Vec3)> {
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        let mut any = false;
        for f in self.faces.iter().filter(|f| self.face_ok(f)) {
            for &v in &f.vertices {
                let p = self.vertices[v as usize];
                lo = lo.min(p);
                hi = hi.max(p);
                any = true;
            }
        }
        any.then_some((lo, hi))
    }

    /// Triangles of face `f` as indices into the mesh's vertices (ear
    /// clipping in the face's plane, so concave faces work); empty for an
    /// unusable face.
    pub fn face_triangles(&self, f: usize) -> Vec<[u32; 3]> {
        let Some(face) = self.faces.get(f).filter(|face| self.face_ok(face)) else {
            return Vec::new();
        };
        let points = self.face_points(f);
        triangulate_polygon(&points)
            .into_iter()
            .map(|t| t.map(|i| face.vertices[i]))
            .collect()
    }

    /// The face's planar texture coordinate at `p` (see [`FaceUv`]).
    pub fn face_uv(&self, f: usize, p: Vec3) -> Vec2 {
        let normal = self.face_normal(f);
        let uv = self.faces.get(f).map(|face| face.uv).unwrap_or_default();
        uv.apply(box_project(normal, p))
    }

    /// The render triangles (see [`MeshTriangles`]). Unusable faces are
    /// skipped; it never panics.
    pub fn triangulate(&self) -> MeshTriangles {
        let normals = self.smooth_normals();
        let mut order: Vec<usize> = (0..self.faces.len())
            .filter(|&f| self.face_ok(&self.faces[f]))
            .collect();
        order.sort_by_key(|&f| (self.faces[f].material, f));
        let mut out = MeshTriangles::default();
        for f in order {
            let face = &self.faces[f];
            let points = self.face_points(f);
            let tris = triangulate_polygon(&points);
            if tris.is_empty() {
                continue;
            }
            let normal = polygon_normal(&points);
            let base = out.positions.len() as u32;
            for (&v, &p) in face.vertices.iter().zip(&points) {
                out.positions.push(p);
                let n = if face.smooth != 0 {
                    normals
                        .get(&(face.smooth, v))
                        .copied()
                        .filter(|n| *n != Vec3::ZERO)
                        .unwrap_or(normal)
                } else {
                    normal
                };
                out.normals.push(if n == Vec3::ZERO { Vec3::Y } else { n });
                out.uvs.push(face.uv.apply(box_project(normal, p)));
            }
            let first = out.indices.len() as u32;
            for t in tris {
                out.indices.extend(t.map(|k| base + k as u32));
                out.triangle_faces.push(f as u32);
            }
            match out.parts.last_mut() {
                Some(part) if part.material == face.material => {
                    part.count += out.indices.len() as u32 - first;
                }
                _ => out.parts.push(MeshPart {
                    material: face.material,
                    first,
                    count: out.indices.len() as u32 - first,
                }),
            }
        }
        out
    }

    /// Area-weighted vertex normals per `(smoothing group, vertex)`.
    fn smooth_normals(&self) -> std::collections::HashMap<(u32, u32), Vec3> {
        let mut sums: std::collections::HashMap<(u32, u32), Vec3> =
            std::collections::HashMap::new();
        for (f, face) in self.faces.iter().enumerate() {
            if face.smooth == 0 || !self.face_ok(face) {
                continue;
            }
            // Newell's vector is the normal times twice the area.
            let weighted = polygon_area_vector(&self.face_points(f));
            for &v in &face.vertices {
                *sums.entry((face.smooth, v)).or_default() += weighted;
            }
        }
        for n in sums.values_mut() {
            *n = n.normalize_or_zero();
        }
        sums
    }

    /// Collision triangles over the shared vertices (every usable face,
    /// whatever its material): what a triangle-mesh collider, the navmesh
    /// bake and the editor's ray casts use.
    pub fn collision_triangles(&self) -> (Vec<Vec3>, Vec<[u32; 3]>) {
        let vertices = self
            .vertices
            .iter()
            .map(|v| if v.is_finite() { *v } else { Vec3::ZERO })
            .collect();
        let triangles = (0..self.faces.len())
            .flat_map(|f| self.face_triangles(f))
            .collect();
        (vertices, triangles)
    }

    /// The largest material slot any face uses (0 without faces).
    pub fn max_material(&self) -> u32 {
        self.faces.iter().map(|f| f.material).max().unwrap_or(0)
    }
}

/// Newell's vector of a polygon: its normal times twice its area.
pub fn polygon_area_vector(points: &[Vec3]) -> Vec3 {
    let n = points.len();
    if n < 3 {
        return Vec3::ZERO;
    }
    // Relative to the first corner, for precision far from the origin.
    let o = points[0];
    let mut sum = Vec3::ZERO;
    for i in 0..n {
        let a = points[i] - o;
        let b = points[(i + 1) % n] - o;
        sum += a.cross(b);
    }
    sum
}

/// Unit normal of a polygon (zero when degenerate).
pub fn polygon_normal(points: &[Vec3]) -> Vec3 {
    polygon_area_vector(points).normalize_or_zero()
}

/// The planar coordinate (metres) of `p` on the axis plane `normal` faces
/// most, oriented so a texture reads upright on walls and unmirrored from
/// the front.
pub fn box_project(normal: Vec3, p: Vec3) -> Vec2 {
    let a = normal.abs();
    if a.y >= a.x && a.y >= a.z {
        if normal.y >= 0.0 {
            Vec2::new(p.x, p.z)
        } else {
            Vec2::new(p.x, -p.z)
        }
    } else if a.x >= a.z {
        if normal.x >= 0.0 {
            Vec2::new(-p.z, -p.y)
        } else {
            Vec2::new(p.z, -p.y)
        }
    } else if normal.z >= 0.0 {
        Vec2::new(p.x, -p.y)
    } else {
        Vec2::new(-p.x, -p.y)
    }
}

/// Triangulates a simple polygon (convex or concave, roughly planar) by
/// ear clipping in its own plane. Returns triangles as indices into
/// `points`, counter-clockwise like the polygon. Falls back to a fan when
/// the polygon is not simple, so every polygon of `n` corners yields
/// `n - 2` triangles.
pub fn triangulate_polygon(points: &[Vec3]) -> Vec<[usize; 3]> {
    let n = points.len();
    if n < 3 {
        return Vec::new();
    }
    if n == 3 {
        return vec![[0, 1, 2]];
    }
    let normal = polygon_normal(points);
    if normal == Vec3::ZERO {
        return (1..n - 1).map(|i| [0, i, i + 1]).collect();
    }
    // A 2D frame in the plane with the polygon counter-clockwise.
    let u = normal.any_orthonormal_vector();
    let v = normal.cross(u);
    let p2: Vec<Vec2> = points
        .iter()
        .map(|p| Vec2::new(p.dot(u), p.dot(v)))
        .collect();
    let mut remaining: Vec<usize> = (0..n).collect();
    let mut out = Vec::with_capacity(n - 2);
    let cross = |a: Vec2, b: Vec2, c: Vec2| (b - a).perp_dot(c - a);
    let scale = p2
        .iter()
        .fold(0.0f32, |m, p| m.max(p.abs().max_element()))
        .max(1e-6);
    let eps = scale * scale * 1e-9;
    let mut guard = 0;
    while remaining.len() > 3 && guard < n * n {
        guard += 1;
        let m = remaining.len();
        let mut clipped = false;
        for i in 0..m {
            let (ia, ib, ic) = (
                remaining[(i + m - 1) % m],
                remaining[i],
                remaining[(i + 1) % m],
            );
            let (a, b, c) = (p2[ia], p2[ib], p2[ic]);
            let turn = cross(a, b, c);
            if turn <= eps {
                continue; // Reflex or collinear: not an ear.
            }
            let inside = remaining.iter().any(|&k| {
                if k == ia || k == ib || k == ic {
                    return false;
                }
                let p = p2[k];
                cross(a, b, p) >= -eps && cross(b, c, p) >= -eps && cross(c, a, p) >= -eps
            });
            if inside {
                continue;
            }
            out.push([ia, ib, ic]);
            remaining.remove(i);
            clipped = true;
            break;
        }
        if !clipped {
            // Collinear runs: drop a straight corner instead of failing.
            let straight = (0..m).find(|&i| {
                let (a, b, c) = (
                    p2[remaining[(i + m - 1) % m]],
                    p2[remaining[i]],
                    p2[remaining[(i + 1) % m]],
                );
                cross(a, b, c).abs() <= eps
            });
            match straight {
                Some(i) => {
                    remaining.remove(i);
                }
                None => break,
            }
        }
    }
    if remaining.len() == 3 {
        let t = [remaining[0], remaining[1], remaining[2]];
        if cross(p2[t[0]], p2[t[1]], p2[t[2]]).abs() > eps || out.is_empty() {
            out.push(t);
        }
    } else if remaining.len() > 3 {
        // Not simple: fan the rest.
        for i in 1..remaining.len() - 1 {
            out.push([remaining[0], remaining[i], remaining[i + 1]]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn total_area(m: &EditableMesh) -> f32 {
        let t = m.triangulate();
        t.indices
            .chunks(3)
            .map(|c| {
                let [a, b, c] = [c[0], c[1], c[2]].map(|i| t.positions[i as usize]);
                (b - a).cross(c - a).length() * 0.5
            })
            .sum()
    }

    #[test]
    fn a_cuboid_is_closed_faces_out_and_triangulates() {
        let m = EditableMesh::cuboid(Vec3::ZERO, Vec3::new(2.0, 1.0, 3.0));
        m.validate().unwrap();
        assert_eq!(m.edges().len(), 12);
        let c = Vec3::new(1.0, 0.5, 1.5);
        for f in 0..6 {
            let n = m.face_normal(f);
            assert!(n.dot(m.face_center(f) - c) > 0.0, "face {f} faces out");
        }
        let t = m.triangulate();
        assert_eq!(t.indices.len(), 36);
        assert_eq!(t.triangle_faces.len(), 12);
        assert_eq!(t.parts.len(), 1);
        assert!((total_area(&m) - 2.0 * (2.0 + 6.0 + 3.0)).abs() < 1e-4);
        // Triangles wind like their faces.
        for (k, c) in t.indices.chunks(3).enumerate() {
            let [a, b, cc] = [c[0], c[1], c[2]].map(|i| t.positions[i as usize]);
            let n = (b - a).cross(cc - a).normalize();
            let f = t.triangle_faces[k] as usize;
            assert!(n.dot(m.face_normal(f)) > 0.99);
        }
        assert_eq!(m.bounds(), Some((Vec3::ZERO, Vec3::new(2.0, 1.0, 3.0))));
    }

    #[test]
    fn concave_faces_triangulate_without_spilling() {
        // An L-shaped floor (area 3), counter-clockwise from above.
        let pts = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 2.0),
            Vec3::new(2.0, 0.0, 2.0),
            Vec3::new(2.0, 0.0, 1.0),
            Vec3::new(1.0, 0.0, 1.0),
            Vec3::new(1.0, 0.0, 0.0),
        ];
        let m = EditableMesh::new(pts.to_vec(), vec![MeshFace::new((0..6).collect())]);
        assert!(m.face_normal(0).abs_diff_eq(Vec3::Y, 1e-6));
        assert_eq!(m.face_triangles(0).len(), 4);
        assert!((total_area(&m) - 3.0).abs() < 1e-5);
        // Collinear corners are fine too.
        let line = [
            Vec3::ZERO,
            Vec3::new(0.0, 0.0, 1.0),
            Vec3::new(1.0, 0.0, 1.0),
            Vec3::new(2.0, 0.0, 1.0),
            Vec3::new(2.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
        ];
        let m = EditableMesh::new(line.to_vec(), vec![MeshFace::new((0..6).collect())]);
        assert!((total_area(&m) - 2.0).abs() < 1e-5);
    }

    #[test]
    fn broken_meshes_are_reported_and_never_panic() {
        let mut m = EditableMesh::cuboid(Vec3::ZERO, Vec3::ONE);
        m.faces.push(MeshFace::new(vec![0, 1, 99]));
        assert!(matches!(
            m.validate(),
            Err(EditableMeshError::BadIndex { vertex: 99, .. })
        ));
        assert_eq!(m.triangulate().triangle_faces.len(), 12, "bad face skipped");
        m.faces.pop();
        m.faces.push(MeshFace::new(vec![0, 1]));
        assert_eq!(m.validate(), Err(EditableMeshError::Degenerate(6)));
        m.faces.pop();
        m.faces.push(MeshFace::new(vec![0, 1, 0]));
        assert!(matches!(
            m.validate(),
            Err(EditableMeshError::RepeatedVertex { vertex: 0, .. })
        ));
        m.faces.pop();
        m.vertices[3] = Vec3::NAN;
        assert_eq!(m.validate(), Err(EditableMeshError::NonFinite(3)));
        let t = m.triangulate();
        assert!(t.positions.iter().all(|p| p.is_finite()));
        let (v, tris) = m.collision_triangles();
        assert!(v.iter().all(|p| p.is_finite()));
        assert!(tris.iter().flatten().all(|i| (*i as usize) < v.len()));
        let mut m = EditableMesh::cuboid(Vec3::ZERO, Vec3::ONE);
        m.faces[0].material = MAX_MATERIAL_SLOTS;
        assert!(matches!(
            m.validate(),
            Err(EditableMeshError::BadMaterial { .. })
        ));
        m.faces[0].material = 0;
        m.faces[0].uv.scale = Vec2::new(0.0, 1.0);
        assert_eq!(m.validate(), Err(EditableMeshError::BadUv(0)));
    }

    #[test]
    fn materials_split_the_triangles_into_parts() {
        let mut m = EditableMesh::cuboid(Vec3::ZERO, Vec3::ONE);
        m.faces[2].material = 2;
        m.faces[5].material = 1;
        let t = m.triangulate();
        assert_eq!(
            t.parts.iter().map(|p| p.material).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        assert_eq!(t.parts.iter().map(|p| p.count).sum::<u32>(), 36);
        assert_eq!(t.parts[2].count, 6);
        assert_eq!(m.max_material(), 2);
    }

    #[test]
    fn uvs_are_metres_on_the_facing_axis_plane() {
        let m = EditableMesh::cuboid(Vec3::ZERO, Vec3::new(4.0, 2.0, 1.0));
        // +Z face: u along x, v down y.
        assert_eq!(m.face_uv(4, Vec3::new(3.0, 2.0, 1.0)), Vec2::new(3.0, -2.0));
        let uv = FaceUv {
            offset: Vec2::new(0.5, 0.0),
            scale: Vec2::splat(2.0),
            rotation: 90.0,
        };
        let p = uv.apply(Vec2::new(1.0, 0.0));
        assert!(p.abs_diff_eq(Vec2::new(0.5, 2.0), 1e-5), "{p}");
        // Floors use x and z: a 1 m grid stays a 1 m grid.
        assert_eq!(
            box_project(Vec3::Y, Vec3::new(1.0, 5.0, 2.0)),
            Vec2::new(1.0, 2.0)
        );
    }

    #[test]
    fn smoothing_groups_share_normals() {
        let m = EditableMesh::cylinder(Vec2::splat(1.0), 2.0, 8);
        m.validate().unwrap();
        let t = m.triangulate();
        // A side corner's normal points straight out (not the face's).
        let side = t
            .positions
            .iter()
            .zip(&t.normals)
            .find(|(p, n)| (p.x - 1.0).abs() < 1e-5 && p.z.abs() < 1e-5 && n.y.abs() < 1e-3)
            .unwrap();
        assert!(side.1.abs_diff_eq(Vec3::X, 1e-4), "{:?}", side.1);
        // Caps stay flat.
        let top = m.faces.len() - 1;
        assert!(m.face_normal(top).abs_diff_eq(Vec3::Y, 1e-5));
        assert!(m.face_normal(top - 1).abs_diff_eq(Vec3::NEG_Y, 1e-5));
    }

    #[test]
    fn equality_and_hashing_follow_the_bits_and_serde_round_trips() {
        use std::collections::hash_map::DefaultHasher;
        let a = EditableMesh::cuboid(Vec3::ZERO, Vec3::ONE);
        let mut b = a.clone();
        assert_eq!(a, b);
        let h = |m: &EditableMesh| {
            let mut s = DefaultHasher::new();
            m.hash(&mut s);
            s.finish()
        };
        assert_eq!(h(&a), h(&b));
        b.vertices[0].x = 1e-7;
        assert_ne!(a, b);
        let ron = ron::to_string(&a).unwrap();
        assert!(!ron.contains("material"), "defaults are left out: {ron}");
        assert_eq!(ron::from_str::<EditableMesh>(&ron).unwrap(), a);
        let json = serde_json::to_value(&a).unwrap();
        assert_eq!(serde_json::from_value::<EditableMesh>(json).unwrap(), a);
    }
}
