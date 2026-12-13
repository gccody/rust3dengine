//! CPU-side mesh data, bounding boxes, normal/tangent generation and primitive generators.
//!
//! Conventions (matching glTF 2.0):
//! - right-handed coordinates, +Y up, counter-clockwise front faces;
//! - texture coordinates have their origin at the top-left of the image (`v` grows downwards);
//! - `tangent.w` is the bitangent sign: `bitangent = cross(normal, tangent.xyz) * tangent.w`,
//!   where the bitangent points towards *decreasing* `v` (image "up"), which is what
//!   OpenGL-convention (+Y up) normal maps such as glTF's expect.
//!
//! Skinned meshes carry a second vertex stream ([`SkinVertex`]: four joint indices and
//! weights) and morphable meshes a list of [`MorphTarget`]s (per-vertex position and normal
//! deltas). Both are optional, so rigid meshes pay nothing for them.

use std::f32::consts::{PI, TAU};

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec2, Vec3, Vec4};

use crate::error::RenderError;

/// A single interleaved vertex as uploaded to the GPU (64 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct Vertex {
    /// Object-space position.
    pub position: [f32; 3],
    /// Object-space unit normal.
    pub normal: [f32; 3],
    /// Texture coordinate (set 0).
    pub uv: [f32; 2],
    /// Object-space unit tangent (`xyz`) and bitangent sign (`w`, ±1).
    pub tangent: [f32; 4],
    /// Linear RGBA vertex color (glTF `COLOR_0`), multiplied with the base color. White
    /// unless the asset provides colors.
    pub color: [f32; 4],
}

impl Default for Vertex {
    fn default() -> Self {
        Self {
            position: [0.0; 3],
            normal: [0.0; 3],
            uv: [0.0; 2],
            tangent: [0.0; 4],
            color: [1.0; 4],
        }
    }
}

impl Vertex {
    /// Creates a white vertex with a zero tangent (call [`MeshData::generate_tangents`]
    /// afterwards).
    #[must_use]
    pub fn new(position: Vec3, normal: Vec3, uv: Vec2) -> Self {
        Self {
            position: position.to_array(),
            normal: normal.to_array(),
            uv: uv.to_array(),
            tangent: [0.0; 4],
            color: [1.0; 4],
        }
    }

    /// Byte stride of one vertex in the vertex buffer.
    pub const STRIDE: u64 = size_of::<Self>() as u64;
}

/// The part of a [`Vertex`] that the depth prepass and shadow casters of opaque rigid
/// meshes read (20 bytes instead of 64), uploaded as a second copy of the vertex stream.
///
/// Those passes draw every visible mesh again (the prepass once, each shadow view once
/// more) and need only where a vertex is and which way it faces, so fetching the whole
/// vertex would spend most of their memory traffic on attributes they discard. The
/// position stays exact (`Float32x3`, so the prepass depth matches the forward pass bit
/// for bit); the normal is `Snorm16x4` (`w` unused), about 0.002° from the original.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct SlimVertex {
    /// Object-space position, a copy of [`Vertex::position`].
    pub position: [f32; 3],
    /// Object-space normal as signed normalized 16-bit integers (`w` is zero).
    pub normal: [i16; 4],
}

impl SlimVertex {
    /// Byte stride of one slim vertex.
    pub const STRIDE: u64 = size_of::<Self>() as u64;

    /// The slim copy of a vertex. A normal component that is not finite becomes zero.
    #[must_use]
    pub fn from_vertex(v: &Vertex) -> Self {
        let snorm = |x: f32| {
            if x.is_finite() {
                (x.clamp(-1.0, 1.0) * 32767.0).round() as i16
            } else {
                0
            }
        };
        Self {
            position: v.position,
            normal: [
                snorm(v.normal[0]),
                snorm(v.normal[1]),
                snorm(v.normal[2]),
                0,
            ],
        }
    }

    /// The slim copies of `vertices`, in order.
    #[must_use]
    pub fn from_vertices(vertices: &[Vertex]) -> Vec<Self> {
        vertices.iter().map(Self::from_vertex).collect()
    }
}

/// Largest number of morph targets per mesh.
pub const MAX_MORPH_TARGETS: usize = 256;

/// Skinning attributes of one vertex (glTF `JOINTS_0` / `WEIGHTS_0`), uploaded as a second
/// vertex stream (24 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct SkinVertex {
    /// Indices into the skin's joint list.
    pub joints: [u16; 4],
    /// Influence of each joint. The importer normalizes them to sum to one; the shader
    /// normalizes again, and an all-zero set leaves the vertex in its bind pose.
    pub weights: [f32; 4],
}

impl SkinVertex {
    /// Byte stride of one skin vertex in its vertex buffer.
    pub const STRIDE: u64 = size_of::<Self>() as u64;

    /// A vertex fully bound to `joint`.
    #[must_use]
    pub fn single(joint: u16) -> Self {
        Self {
            joints: [joint, 0, 0, 0],
            weights: [1.0, 0.0, 0.0, 0.0],
        }
    }
}

/// One morph target (blend shape): per-vertex displacements added with a weight.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MorphTarget {
    /// Position delta of every vertex.
    pub positions: Vec<[f32; 3]>,
    /// Normal delta of every vertex (empty when the target does not change normals).
    pub normals: Vec<[f32; 3]>,
}

impl MorphTarget {
    /// Largest absolute position delta along each axis (used to grow culling bounds).
    #[must_use]
    pub fn max_displacement(&self) -> Vec3 {
        self.positions
            .iter()
            .fold(Vec3::ZERO, |m, p| m.max(Vec3::from(*p).abs()))
    }
}

/// Axis-aligned bounding box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    /// Minimum corner.
    pub min: Vec3,
    /// Maximum corner.
    pub max: Vec3,
}

impl Aabb {
    /// Creates a box from two corners (components are sorted).
    #[must_use]
    pub fn new(a: Vec3, b: Vec3) -> Self {
        Self {
            min: a.min(b),
            max: a.max(b),
        }
    }

    /// Smallest box containing all `points`, or `None` when the iterator is empty.
    pub fn from_points(points: impl IntoIterator<Item = Vec3>) -> Option<Self> {
        let mut iter = points.into_iter();
        let first = iter.next()?;
        let (min, max) = iter.fold((first, first), |(min, max), p| (min.min(p), max.max(p)));
        Some(Self { min, max })
    }

    /// Center point of the box.
    #[must_use]
    pub fn center(&self) -> Vec3 {
        (self.min + self.max) * 0.5
    }

    /// Half of the box size along each axis.
    #[must_use]
    pub fn half_extents(&self) -> Vec3 {
        (self.max - self.min) * 0.5
    }

    /// Full size of the box along each axis.
    #[must_use]
    pub fn size(&self) -> Vec3 {
        self.max - self.min
    }

    /// The eight corners of the box.
    #[must_use]
    pub fn corners(&self) -> [Vec3; 8] {
        let (a, b) = (self.min, self.max);
        [
            Vec3::new(a.x, a.y, a.z),
            Vec3::new(b.x, a.y, a.z),
            Vec3::new(a.x, b.y, a.z),
            Vec3::new(b.x, b.y, a.z),
            Vec3::new(a.x, a.y, b.z),
            Vec3::new(b.x, a.y, b.z),
            Vec3::new(a.x, b.y, b.z),
            Vec3::new(b.x, b.y, b.z),
        ]
    }

    /// Returns `true` when `p` lies inside or on the boundary of the box.
    #[must_use]
    pub fn contains(&self, p: Vec3) -> bool {
        p.cmpge(self.min).all() && p.cmple(self.max).all()
    }

    /// Union of two boxes.
    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }

    /// Conservative box of this box transformed by an affine matrix (Arvo's method).
    #[must_use]
    pub fn transformed(&self, m: &Mat4) -> Self {
        let center = m.transform_point3(self.center());
        let he = self.half_extents();
        let abs_x = m.x_axis.truncate().abs();
        let abs_y = m.y_axis.truncate().abs();
        let abs_z = m.z_axis.truncate().abs();
        let extent = abs_x * he.x + abs_y * he.y + abs_z * he.z;
        Self {
            min: center - extent,
            max: center + extent,
        }
    }

    /// Ray intersection; returns the entry distance along `dir` (which need not be normalized),
    /// or `None` when the ray misses. A ray starting inside the box returns `Some(0.0)`.
    #[must_use]
    pub fn intersect_ray(&self, origin: Vec3, dir: Vec3) -> Option<f32> {
        let inv = dir.recip();
        let t0 = (self.min - origin) * inv;
        let t1 = (self.max - origin) * inv;
        let tmin = t0.min(t1);
        let tmax = t0.max(t1);
        // NaN components (0 * inf) are dropped by max_element/min_element semantics below.
        let enter = tmin.x.max(tmin.y).max(tmin.z);
        let exit = tmax.x.min(tmax.y).min(tmax.z);
        if exit >= enter.max(0.0) {
            Some(enter.max(0.0))
        } else {
            None
        }
    }
}

/// Indexed triangle-list mesh on the CPU.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MeshData {
    /// Interleaved vertices.
    pub vertices: Vec<Vertex>,
    /// Triangle list indices (three per triangle, counter-clockwise front faces).
    pub indices: Vec<u32>,
    /// Skinning attributes, one per vertex (`None` for rigid meshes).
    pub skin: Option<Vec<SkinVertex>>,
    /// Morph targets (empty for meshes without blend shapes).
    pub morph_targets: Vec<MorphTarget>,
}

impl MeshData {
    /// Whether the triangles enclose a volume: with vertices welded by position (UV and
    /// normal seams split vertices without opening the surface), every edge is shared by an
    /// even number of triangles. Planes, open boxes and cloth are not closed. Inverted-hull
    /// outlines need a closed mesh: the hull of an open one shows through it.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        let Some(aabb) = self.aabb() else {
            return false;
        };
        // Weld on a grid much finer than the mesh (1e-5 of its size), so positions that
        // differ only by rounding (a UV sphere's seam) are the same corner.
        let step = (aabb.max - aabb.min).max_element().max(1e-6) * 1e-5;
        if self
            .indices
            .iter()
            .any(|&i| i as usize >= self.vertices.len())
        {
            return false;
        }
        let mut corners: rustc_hash::FxHashMap<[i64; 3], u32> =
            rustc_hash::FxHashMap::with_capacity_and_hasher(
                self.vertices.len(),
                Default::default(),
            );
        let corner_of: Vec<u32> = self
            .vertices
            .iter()
            .map(|v| {
                let p = Vec3::from_array(v.position);
                let k = ((p - aabb.min) / step).round().as_i64vec3().to_array();
                let next = corners.len() as u32;
                *corners.entry(k).or_insert(next)
            })
            .collect();
        // Every edge of a non-degenerate triangle as a sorted pair; closed when each one
        // occurs an even number of times.
        let mut edges: Vec<u64> = Vec::with_capacity(self.indices.len());
        for tri in self.indices.as_chunks::<3>().0 {
            let ids = tri.map(|i| corner_of[i as usize]);
            if ids[0] == ids[1] || ids[1] == ids[2] || ids[0] == ids[2] {
                continue;
            }
            for (a, b) in [(ids[0], ids[1]), (ids[1], ids[2]), (ids[2], ids[0])] {
                edges.push((u64::from(a.min(b)) << 32) | u64::from(a.max(b)));
            }
        }
        if edges.is_empty() {
            return false;
        }
        {
            use rayon::slice::ParallelSliceMut;
            edges.par_sort_unstable();
        }
        edges
            .chunk_by(|a, b| a == b)
            .all(|run| run.len().is_multiple_of(2))
    }

    /// Creates a rigid mesh from vertices and indices without modifying them.
    #[must_use]
    pub fn new(vertices: Vec<Vertex>, indices: Vec<u32>) -> Self {
        Self {
            vertices,
            indices,
            skin: None,
            morph_targets: Vec::new(),
        }
    }

    /// Returns `true` when the mesh has skinning attributes or morph targets.
    #[must_use]
    pub fn is_deformable(&self) -> bool {
        self.skin.is_some() || !self.morph_targets.is_empty()
    }

    /// Bounds of the vertices influenced by each joint (weight > 0) as
    /// `(joint index, bounds)` sorted by joint, plus the bounds of the vertices without any
    /// influence (they stay in the bind pose). Empty for meshes without skin.
    #[must_use]
    pub fn joint_bounds(&self) -> (Vec<(u16, Aabb)>, Option<Aabb>) {
        let Some(skin) = &self.skin else {
            return (Vec::new(), None);
        };
        let mut boxes: std::collections::BTreeMap<u16, Aabb> = std::collections::BTreeMap::new();
        let mut unbound: Option<Aabb> = None;
        for (v, s) in self.vertices.iter().zip(skin) {
            let p = Vec3::from(v.position);
            let point = Aabb::new(p, p);
            let mut bound = false;
            for (j, w) in s.joints.iter().zip(s.weights) {
                if w > 0.0 && w.is_finite() {
                    bound = true;
                    boxes
                        .entry(*j)
                        .and_modify(|b| *b = b.union(&point))
                        .or_insert(point);
                }
            }
            if !bound {
                unbound = Some(unbound.map_or(point, |b| b.union(&point)));
            }
        }
        (boxes.into_iter().collect(), unbound)
    }

    /// Number of triangles.
    #[must_use]
    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    /// Local-space bounds of all vertices, `None` for an empty mesh.
    #[must_use]
    pub fn aabb(&self) -> Option<Aabb> {
        Aabb::from_points(self.vertices.iter().map(|v| Vec3::from(v.position)))
    }

    /// Checks structural validity: index count multiple of three, indices in range and
    /// finite vertex attributes.
    pub fn validate(&self) -> Result<(), RenderError> {
        if !self.indices.len().is_multiple_of(3) {
            return Err(RenderError::InvalidInput(format!(
                "index count {} is not a multiple of 3",
                self.indices.len()
            )));
        }
        let count = self.vertices.len();
        if let Some(bad) = self.indices.iter().find(|&&i| i as usize >= count) {
            return Err(RenderError::InvalidInput(format!(
                "index {bad} out of range for {count} vertices"
            )));
        }
        let finite = self.vertices.iter().all(|v| {
            v.position.iter().all(|c| c.is_finite())
                && v.normal.iter().all(|c| c.is_finite())
                && v.uv.iter().all(|c| c.is_finite())
                && v.tangent.iter().all(|c| c.is_finite())
        });
        if !finite {
            return Err(RenderError::InvalidInput(
                "vertex attributes contain NaN or infinity".into(),
            ));
        }
        if self
            .vertices
            .iter()
            .any(|v| !v.color.iter().all(|c| c.is_finite()))
        {
            return Err(RenderError::InvalidInput(
                "vertex colors contain NaN or infinity".into(),
            ));
        }
        if let Some(skin) = &self.skin {
            if skin.len() != count {
                return Err(RenderError::InvalidInput(format!(
                    "{} skin vertices for {count} vertices",
                    skin.len()
                )));
            }
            if skin
                .iter()
                .any(|s| s.weights.iter().any(|w| !w.is_finite()))
            {
                return Err(RenderError::InvalidInput(
                    "skin weights contain NaN or infinity".into(),
                ));
            }
        }
        if self.morph_targets.len() > MAX_MORPH_TARGETS {
            return Err(RenderError::InvalidInput(format!(
                "{} morph targets (limit {MAX_MORPH_TARGETS})",
                self.morph_targets.len()
            )));
        }
        for (i, t) in self.morph_targets.iter().enumerate() {
            let normals_ok = t.normals.is_empty() || t.normals.len() == count;
            if t.positions.len() != count || !normals_ok {
                return Err(RenderError::InvalidInput(format!(
                    "morph target {i} does not have one delta per vertex"
                )));
            }
            if t.positions
                .iter()
                .chain(&t.normals)
                .flatten()
                .any(|c| !c.is_finite())
            {
                return Err(RenderError::InvalidInput(format!(
                    "morph target {i} contains NaN or infinity"
                )));
            }
        }
        Ok(())
    }

    /// Triangles whose three indices are in range (invalid ones are skipped by the
    /// generation helpers instead of panicking).
    fn valid_triangles(&self) -> impl Iterator<Item = [usize; 3]> + '_ {
        let count = self.vertices.len();
        self.indices
            .as_chunks::<3>()
            .0
            .iter()
            .map(|t| t.map(|i| i as usize))
            .filter(move |t| t.iter().all(|&i| i < count))
    }

    /// Converts the mesh into a non-indexed one where every triangle owns its vertices and
    /// assigns each triangle its geometric (flat) normal. This is what glTF mandates for
    /// primitives without a `NORMAL` attribute. Triangles with out-of-range indices are dropped.
    ///
    /// Skin attributes and morph-target deltas are unwelded with the vertices; morph normal
    /// deltas are dropped because the flat normals replace the vertex normals.
    pub fn generate_flat_normals(&mut self) {
        let mut vertices = Vec::with_capacity(self.indices.len());
        let mut sources = Vec::with_capacity(self.indices.len());
        for [i0, i1, i2] in self.valid_triangles() {
            let [a, b, c] = [i0, i1, i2].map(|i| self.vertices[i]);
            let pa = Vec3::from(a.position);
            let pb = Vec3::from(b.position);
            let pc = Vec3::from(c.position);
            let n = (pb - pa).cross(pc - pa).normalize_or(Vec3::Y);
            for (mut v, src) in [(a, i0), (b, i1), (c, i2)] {
                v.normal = n.to_array();
                vertices.push(v);
                sources.push(src);
            }
        }
        if let Some(skin) = &mut self.skin {
            *skin = sources
                .iter()
                .map(|&i| skin.get(i).copied().unwrap_or_default())
                .collect();
        }
        for target in &mut self.morph_targets {
            target.positions = sources
                .iter()
                .map(|&i| target.positions.get(i).copied().unwrap_or_default())
                .collect();
            target.normals.clear();
        }
        let count = u32::try_from(vertices.len()).unwrap_or(u32::MAX);
        self.indices = (0..count).collect();
        self.vertices = vertices;
    }

    /// Recomputes smooth (area-weighted) vertex normals from the triangle list.
    /// Vertices not referenced by any non-degenerate triangle receive `+Y`.
    pub fn generate_smooth_normals(&mut self) {
        let mut acc = vec![Vec3::ZERO; self.vertices.len()];
        for [i0, i1, i2] in self.valid_triangles() {
            let p0 = Vec3::from(self.vertices[i0].position);
            let p1 = Vec3::from(self.vertices[i1].position);
            let p2 = Vec3::from(self.vertices[i2].position);
            // Unnormalized cross product == area weighting.
            let n = (p1 - p0).cross(p2 - p0);
            acc[i0] += n;
            acc[i1] += n;
            acc[i2] += n;
        }
        for (v, n) in self.vertices.iter_mut().zip(acc) {
            v.normal = n.normalize_or(Vec3::Y).to_array();
        }
    }

    /// Generates per-vertex tangents by accumulating per-triangle UV derivatives
    /// (Lengyel's method) followed by Gram-Schmidt orthogonalization against the normal.
    ///
    /// Normals must be present and unit length. Vertices whose UV mapping is degenerate get
    /// an arbitrary unit tangent orthogonal to the normal so shading never produces NaNs.
    pub fn generate_tangents(&mut self) {
        let n = self.vertices.len();
        let mut tan = vec![Vec3::ZERO; n];
        let mut bitan = vec![Vec3::ZERO; n];
        for [i0, i1, i2] in self.valid_triangles() {
            let (v0, v1, v2) = (self.vertices[i0], self.vertices[i1], self.vertices[i2]);
            let e1 = Vec3::from(v1.position) - Vec3::from(v0.position);
            let e2 = Vec3::from(v2.position) - Vec3::from(v0.position);
            let d1 = Vec2::from(v1.uv) - Vec2::from(v0.uv);
            let d2 = Vec2::from(v2.uv) - Vec2::from(v0.uv);
            let det = d1.x * d2.y - d2.x * d1.y;
            if det.abs() <= f32::EPSILON * 1e-3 || !det.is_finite() {
                continue;
            }
            let r = 1.0 / det;
            let sdir = (e1 * d2.y - e2 * d1.y) * r;
            let tdir = (e2 * d1.x - e1 * d2.x) * r;
            // Weight by triangle area so slivers do not dominate.
            let area = e1.cross(e2).length();
            let (sdir, tdir) = (
                sdir.normalize_or_zero() * area,
                tdir.normalize_or_zero() * area,
            );
            for i in [i0, i1, i2] {
                tan[i] += sdir;
                bitan[i] += tdir;
            }
        }
        for (i, v) in self.vertices.iter_mut().enumerate() {
            let normal = Vec3::from(v.normal).normalize_or(Vec3::Y);
            let t = tan[i] - normal * normal.dot(tan[i]);
            let t = if t.length_squared() > 1e-12 {
                t.normalize()
            } else {
                any_orthogonal(normal)
            };
            // `bitan` is dP/dv; glTF's bitangent points towards -v (image up).
            let w = if normal.cross(t).dot(-bitan[i]) < 0.0 {
                -1.0
            } else {
                1.0
            };
            v.tangent = [t.x, t.y, t.z, w];
        }
    }

    /// Axis-aligned box of the given full `size`, centered at the origin
    /// (24 vertices, 36 indices, one UV square per face).
    #[must_use]
    pub fn cuboid(size: Vec3) -> Self {
        let h = size * 0.5;
        // (normal, u axis, v axis) per face; v axis points "down" in texture space.
        let faces: [(Vec3, Vec3, Vec3); 6] = [
            (Vec3::X, Vec3::NEG_Z, Vec3::NEG_Y),
            (Vec3::NEG_X, Vec3::Z, Vec3::NEG_Y),
            (Vec3::Y, Vec3::X, Vec3::Z),
            (Vec3::NEG_Y, Vec3::X, Vec3::NEG_Z),
            (Vec3::Z, Vec3::X, Vec3::NEG_Y),
            (Vec3::NEG_Z, Vec3::NEG_X, Vec3::NEG_Y),
        ];
        let mut vertices = Vec::with_capacity(24);
        let mut indices = Vec::with_capacity(36);
        for (normal, u_axis, v_axis) in faces {
            let base = vertices.len() as u32;
            for (u, v) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
                let local = normal + u_axis * (u * 2.0 - 1.0) + v_axis * (v * 2.0 - 1.0);
                vertices.push(Vertex::new(local * h, normal, Vec2::new(u, v)));
            }
            // (0,0)->(1,0)->(1,1) must be counter-clockwise seen from outside:
            // cross(u_axis, v_axis) == -normal for all faces above, so wind accordingly.
            indices.extend_from_slice(&[base, base + 2, base + 1, base, base + 3, base + 2]);
        }
        let mut mesh = Self::new(vertices, indices);
        mesh.generate_tangents();
        mesh
    }

    /// Cube with edge length `size`, centered at the origin.
    #[must_use]
    pub fn cube(size: f32) -> Self {
        Self::cuboid(Vec3::splat(size))
    }

    /// UV sphere centered at the origin. `sectors` (longitude, >= 3) and `stacks`
    /// (latitude, >= 2) are clamped to sane minimums.
    #[must_use]
    pub fn uv_sphere(radius: f32, sectors: u32, stacks: u32) -> Self {
        let sectors = sectors.max(3);
        let stacks = stacks.max(2);
        let mut vertices = Vec::with_capacity(((sectors + 1) * (stacks + 1)) as usize);
        for i in 0..=stacks {
            let v = i as f32 / stacks as f32;
            let theta = v * PI; // 0 at +Y pole
            for j in 0..=sectors {
                let u = j as f32 / sectors as f32;
                let phi = u * TAU;
                let n = Vec3::new(
                    theta.sin() * phi.cos(),
                    theta.cos(),
                    -theta.sin() * phi.sin(),
                );
                vertices.push(Vertex::new(n * radius, n, Vec2::new(u, v)));
            }
        }
        let mut indices = Vec::with_capacity((sectors * (stacks - 1) * 6) as usize);
        let row = sectors + 1;
        for i in 0..stacks {
            for j in 0..sectors {
                let a = i * row + j;
                let b = a + row;
                if i != 0 {
                    indices.extend_from_slice(&[a, b, a + 1]);
                }
                if i != stacks - 1 {
                    indices.extend_from_slice(&[a + 1, b, b + 1]);
                }
            }
        }
        let mut mesh = Self::new(vertices, indices);
        mesh.generate_tangents();
        mesh
    }

    /// Flat plane on the XZ axes facing +Y with the given full `size`.
    /// `subdivisions` extra cuts are made along each axis (0 => a single quad).
    #[must_use]
    pub fn plane(size: Vec2, subdivisions: u32) -> Self {
        let segments = subdivisions.saturating_add(1).min(4096);
        let mut vertices = Vec::with_capacity(((segments + 1) * (segments + 1)) as usize);
        for iz in 0..=segments {
            let v = iz as f32 / segments as f32;
            for ix in 0..=segments {
                let u = ix as f32 / segments as f32;
                let p = Vec3::new((u - 0.5) * size.x, 0.0, (v - 0.5) * size.y);
                vertices.push(Vertex::new(p, Vec3::Y, Vec2::new(u, v)));
            }
        }
        let mut indices = Vec::with_capacity((segments * segments * 6) as usize);
        let row = segments + 1;
        for iz in 0..segments {
            for ix in 0..segments {
                let a = iz * row + ix;
                let b = a + row;
                indices.extend_from_slice(&[a, b, a + 1, a + 1, b, b + 1]);
            }
        }
        let mut mesh = Self::new(vertices, indices);
        mesh.generate_tangents();
        mesh
    }

    /// Capped cylinder along +Y centered at the origin.
    #[must_use]
    pub fn cylinder(radius: f32, height: f32, segments: u32) -> Self {
        let segments = segments.max(3);
        let half = height * 0.5;
        let mut mesh = Self::default();
        // Side.
        for j in 0..=segments {
            let u = j as f32 / segments as f32;
            let phi = u * TAU;
            let n = Vec3::new(phi.cos(), 0.0, -phi.sin());
            mesh.vertices.push(Vertex::new(
                n * radius + Vec3::Y * half,
                n,
                Vec2::new(u, 0.0),
            ));
            mesh.vertices.push(Vertex::new(
                n * radius - Vec3::Y * half,
                n,
                Vec2::new(u, 1.0),
            ));
        }
        for j in 0..segments {
            let a = j * 2;
            mesh.indices
                .extend_from_slice(&[a, a + 1, a + 2, a + 2, a + 1, a + 3]);
        }
        mesh.push_cap(radius, half, segments, true);
        mesh.push_cap(radius, -half, segments, false);
        mesh.generate_tangents();
        mesh
    }

    /// Wedge (a solid ramp) of `size`, centred at the origin: the bottom face at
    /// `-size.y / 2`, a vertical back face at `+size.z / 2`, and a slope climbing from
    /// the bottom's front edge (`-size.z / 2`) to the top of the back face. Flat-shaded,
    /// each face with its own vertices and planar UVs in the face's plane.
    #[must_use]
    pub fn wedge(size: Vec3) -> Self {
        let h = size * 0.5;
        let p = |x: f32, y: f32, z: f32| Vec3::new(x, y, z) * h;
        // Quads and triangles as corner lists (any winding: fixed below).
        let quads: [[Vec3; 4]; 3] = [
            // Bottom.
            [
                p(-1.0, -1.0, -1.0),
                p(1.0, -1.0, -1.0),
                p(1.0, -1.0, 1.0),
                p(-1.0, -1.0, 1.0),
            ],
            // Back (vertical, high end).
            [
                p(-1.0, -1.0, 1.0),
                p(1.0, -1.0, 1.0),
                p(1.0, 1.0, 1.0),
                p(-1.0, 1.0, 1.0),
            ],
            // Slope.
            [
                p(-1.0, -1.0, -1.0),
                p(1.0, -1.0, -1.0),
                p(1.0, 1.0, 1.0),
                p(-1.0, 1.0, 1.0),
            ],
        ];
        let sides: [[Vec3; 3]; 2] = [
            [p(-1.0, -1.0, -1.0), p(-1.0, -1.0, 1.0), p(-1.0, 1.0, 1.0)],
            [p(1.0, -1.0, -1.0), p(1.0, -1.0, 1.0), p(1.0, 1.0, 1.0)],
        ];
        // The outward direction of each face: away from the wedge's centroid.
        let centroid = Vec3::new(0.0, -h.y / 3.0, h.z / 3.0);
        let mut vertices = Vec::with_capacity(18);
        let mut indices = Vec::with_capacity(24);
        let mut face = |corners: &[Vec3]| {
            let n = (corners[1] - corners[0])
                .cross(corners[2] - corners[0])
                .normalize_or_zero();
            let mid = corners.iter().copied().sum::<Vec3>() / corners.len() as f32;
            let outward = n.dot(mid - centroid) >= 0.0;
            let normal = if outward { n } else { -n };
            // A right-handed (tangent, bitangent, normal) frame per face, so the
            // mapping is never mirrored: U along the tangent, V against the bitangent.
            let tangent = if normal.y.abs() > 0.9 {
                (Vec3::X - normal * normal.x).normalize_or_zero()
            } else {
                Vec3::Y.cross(normal).normalize_or_zero()
            };
            let bitangent = normal.cross(tangent);
            let base = vertices.len() as u32;
            for c in corners {
                let uv = Vec2::new(c.dot(tangent), -c.dot(bitangent));
                vertices.push(Vertex::new(*c, normal, uv));
            }
            for i in 1..corners.len() as u32 - 1 {
                if outward {
                    indices.extend_from_slice(&[base, base + i, base + i + 1]);
                } else {
                    indices.extend_from_slice(&[base, base + i + 1, base + i]);
                }
            }
        };
        for q in &quads {
            face(q);
        }
        for t in &sides {
            face(t);
        }
        let mut mesh = Self::new(vertices, indices);
        mesh.generate_tangents();
        mesh
    }

    /// Cone along +Y with its base at `-height/2` and apex at `+height/2`.
    #[must_use]
    pub fn cone(radius: f32, height: f32, segments: u32) -> Self {
        let segments = segments.max(3);
        let half = height * 0.5;
        let slope = radius / height.max(f32::EPSILON);
        let mut mesh = Self::default();
        for j in 0..=segments {
            let u = j as f32 / segments as f32;
            let phi = u * TAU;
            let dir = Vec3::new(phi.cos(), 0.0, -phi.sin());
            let n = (dir + Vec3::Y * slope).normalize();
            // Apex vertex per segment (at the segment's mid angle for a smooth normal).
            let mid_phi = (j as f32 + 0.5) / segments as f32 * TAU;
            let mid_dir = Vec3::new(mid_phi.cos(), 0.0, -mid_phi.sin());
            let apex_n = (mid_dir + Vec3::Y * slope).normalize();
            mesh.vertices.push(Vertex::new(
                Vec3::Y * half,
                apex_n,
                Vec2::new(u + 0.5 / segments as f32, 0.0),
            ));
            mesh.vertices.push(Vertex::new(
                dir * radius - Vec3::Y * half,
                n,
                Vec2::new(u, 1.0),
            ));
        }
        for j in 0..segments {
            let a = j * 2;
            mesh.indices.extend_from_slice(&[a, a + 1, a + 3]);
        }
        mesh.push_cap(radius, -half, segments, false);
        mesh.generate_tangents();
        mesh
    }

    /// Capsule along +Y with total `height` (including both hemispheres; clamped to at least
    /// `2 * radius`). `segments` around the axis, `rings` per hemisphere.
    #[must_use]
    pub fn capsule(radius: f32, height: f32, segments: u32, rings: u32) -> Self {
        let segments = segments.max(3);
        let rings = rings.max(1);
        let half_cyl = (height * 0.5 - radius).max(0.0);
        let total = 2.0 * half_cyl + PI * radius;
        let mut vertices = Vec::new();
        // Latitude rows: top hemisphere (rings+1 rows incl. equator), bottom hemisphere
        // (rings+1 rows incl. equator). The two equator rows form the cylinder.
        let mut rows: Vec<(f32, f32, f32)> = Vec::new(); // (theta, y offset, arc length)
        for i in 0..=rings {
            let theta = i as f32 / rings as f32 * PI * 0.5;
            rows.push((theta, half_cyl, theta * radius));
        }
        for i in 0..=rings {
            let theta = PI * 0.5 + i as f32 / rings as f32 * PI * 0.5;
            rows.push((theta, -half_cyl, theta * radius + 2.0 * half_cyl));
        }
        for &(theta, y_off, arc) in &rows {
            // Arc-length based v so the texture is not stretched over the cylinder part.
            let v = if total > 0.0 { arc / total } else { 0.0 };
            for j in 0..=segments {
                let u = j as f32 / segments as f32;
                let phi = u * TAU;
                let n = Vec3::new(
                    theta.sin() * phi.cos(),
                    theta.cos(),
                    -theta.sin() * phi.sin(),
                );
                let p = n * radius + Vec3::Y * y_off;
                vertices.push(Vertex::new(p, n, Vec2::new(u, v)));
            }
        }
        let row = segments + 1;
        let row_count = rows.len() as u32;
        let mut indices = Vec::new();
        for i in 0..row_count - 1 {
            for j in 0..segments {
                let a = i * row + j;
                let b = a + row;
                if i != 0 {
                    indices.extend_from_slice(&[a, b, a + 1]);
                }
                if i != row_count - 2 {
                    indices.extend_from_slice(&[a + 1, b, b + 1]);
                }
            }
        }
        let mut mesh = Self::new(vertices, indices);
        mesh.generate_tangents();
        mesh
    }

    fn push_cap(&mut self, radius: f32, y: f32, segments: u32, up: bool) {
        let n = if up { Vec3::Y } else { Vec3::NEG_Y };
        let center = self.vertices.len() as u32;
        self.vertices
            .push(Vertex::new(Vec3::new(0.0, y, 0.0), n, Vec2::splat(0.5)));
        for j in 0..=segments {
            let phi = j as f32 / segments as f32 * TAU;
            let (c, s) = (phi.cos(), phi.sin());
            // Seen from outside the cap, -Z is "up" in the image for both caps; the bottom cap
            // is mirrored in X so the texture is not flipped when viewed from below.
            let u = if up { 0.5 + 0.5 * c } else { 0.5 - 0.5 * c };
            let uv = Vec2::new(u, 0.5 - 0.5 * s);
            self.vertices
                .push(Vertex::new(Vec3::new(c * radius, y, -s * radius), n, uv));
        }
        for j in 0..segments {
            let a = center + 1 + j;
            if up {
                self.indices.extend_from_slice(&[center, a, a + 1]);
            } else {
                self.indices.extend_from_slice(&[center, a + 1, a]);
            }
        }
    }
}

/// Some unit vector orthogonal to `n` (which must be unit length).
fn any_orthogonal(n: Vec3) -> Vec3 {
    let helper = if n.x.abs() < 0.9 { Vec3::X } else { Vec3::Y };
    (helper - n * n.dot(helper)).normalize()
}

/// Converts a linear RGB color plus alpha into a `Vec4` (helper for material factors).
#[must_use]
pub fn rgba(r: f32, g: f32, b: f32, a: f32) -> Vec4 {
    Vec4::new(r, g, b, a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slim_vertices_keep_the_position_and_a_close_normal() {
        assert_eq!(SlimVertex::STRIDE, 20);
        let n = Vec3::new(0.3, -0.5, 0.8).normalize();
        let v = Vertex::new(Vec3::new(1.0e6 + 0.125, -3.5, 7.0), n, Vec2::ZERO);
        let slim = SlimVertex::from_vertex(&v);
        assert_eq!(slim.position, v.position);
        let back = Vec3::new(
            f32::from(slim.normal[0]),
            f32::from(slim.normal[1]),
            f32::from(slim.normal[2]),
        ) / 32767.0;
        assert!(back.angle_between(n) < 1e-4, "{back} vs {n}");
        assert_eq!(slim.normal[3], 0);
        // Out-of-range and non-finite normals cannot wrap around.
        let mut odd = v;
        odd.normal = [2.0, f32::NAN, -f32::INFINITY];
        assert_eq!(SlimVertex::from_vertex(&odd).normal, [32767, 0, 0, 0]);
        let all = SlimVertex::from_vertices(&[v, odd]);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0], slim);
    }

    #[test]
    fn closed_meshes_are_detected_across_seams() {
        // Split normals (cube) and UV seams (sphere, cylinder, capsule) do not open them.
        assert!(MeshData::cube(1.0).is_closed());
        assert!(MeshData::cuboid(Vec3::new(3.0, 0.1, 2.0)).is_closed());
        assert!(MeshData::uv_sphere(1.0, 64, 32).is_closed());
        assert!(MeshData::uv_sphere(1000.0, 7, 5).is_closed());
        assert!(MeshData::cylinder(0.5, 2.0, 24).is_closed());
        assert!(MeshData::cone(0.5, 2.0, 24).is_closed());
        assert!(MeshData::capsule(0.5, 2.0, 16, 8).is_closed());
        assert!(MeshData::wedge(Vec3::new(2.0, 1.0, 4.0)).is_closed());
        // Open surfaces: a plane, and a cube missing one face.
        assert!(!MeshData::plane(Vec2::splat(2.0), 4).is_closed());
        let mut open_box = MeshData::cube(1.0);
        open_box.indices.truncate(open_box.indices.len() - 6);
        assert!(!open_box.is_closed());
        // Degenerate input.
        assert!(!MeshData::new(Vec::new(), Vec::new()).is_closed());
        let mut bad = MeshData::cube(1.0);
        bad.indices[0] = 10_000;
        assert!(!bad.is_closed());
    }

    #[test]
    fn a_wedge_rises_from_its_front_bottom_edge_to_its_back_top_edge() {
        let w = MeshData::wedge(Vec3::new(2.0, 1.0, 4.0));
        let b = w.aabb().unwrap();
        assert!(b.min.abs_diff_eq(Vec3::new(-1.0, -0.5, -2.0), 1e-6));
        assert!(b.max.abs_diff_eq(Vec3::new(1.0, 0.5, 2.0), 1e-6));
        // No vertex above the bottom at the front edge; the full height at the back.
        for v in &w.vertices {
            let p = Vec3::from(v.position);
            if (p.z + 2.0).abs() < 1e-6 {
                assert!((p.y + 0.5).abs() < 1e-6, "{p}");
            }
        }
        assert_eq!(w.triangle_count(), 8);
    }

    fn all_meshes() -> Vec<(&'static str, MeshData)> {
        vec![
            ("cube", MeshData::cube(2.0)),
            ("cuboid", MeshData::cuboid(Vec3::new(1.0, 2.0, 3.0))),
            ("sphere", MeshData::uv_sphere(1.5, 24, 12)),
            ("plane", MeshData::plane(Vec2::new(4.0, 2.0), 3)),
            ("cylinder", MeshData::cylinder(0.5, 2.0, 16)),
            ("cone", MeshData::cone(0.5, 1.0, 16)),
            ("capsule", MeshData::capsule(0.5, 2.0, 16, 6)),
            ("wedge", MeshData::wedge(Vec3::new(2.0, 1.0, 4.0))),
        ]
    }

    #[test]
    fn generators_produce_valid_meshes() {
        for (name, mesh) in all_meshes() {
            mesh.validate().unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(mesh.triangle_count() > 0, "{name} has no triangles");
        }
    }

    #[test]
    fn normals_and_tangents_are_unit_and_orthogonal() {
        for (name, mesh) in all_meshes() {
            for v in &mesh.vertices {
                let n = Vec3::from(v.normal);
                let t = Vec3::from_slice(&v.tangent[..3]);
                assert!((n.length() - 1.0).abs() < 1e-4, "{name}: normal {n}");
                assert!((t.length() - 1.0).abs() < 1e-4, "{name}: tangent {t}");
                assert!(n.dot(t).abs() < 1e-4, "{name}: n.t = {}", n.dot(t));
                assert!(v.tangent[3] == 1.0 || v.tangent[3] == -1.0, "{name}");
            }
        }
    }

    #[test]
    fn triangles_wind_counter_clockwise_outward() {
        // For closed convex shapes centered at the origin, every face normal must point
        // away from the center and agree with the vertex normals.
        for (name, mesh) in all_meshes() {
            for tri in mesh.indices.as_chunks::<3>().0 {
                let v: Vec<Vertex> = tri.iter().map(|&i| mesh.vertices[i as usize]).collect();
                let p: Vec<Vec3> = v.iter().map(|v| Vec3::from(v.position)).collect();
                let face_n = (p[1] - p[0]).cross(p[2] - p[0]);
                if face_n.length_squared() < 1e-12 {
                    continue;
                }
                let avg_n: Vec3 = v.iter().map(|v| Vec3::from(v.normal)).sum();
                assert!(
                    face_n.dot(avg_n) > 0.0,
                    "{name}: triangle winding disagrees with vertex normals"
                );
                if name != "plane" {
                    let centroid = (p[0] + p[1] + p[2]) / 3.0;
                    assert!(face_n.dot(centroid) > -1e-5, "{name}: face points inward");
                }
            }
        }
    }

    #[test]
    fn bitangent_points_towards_decreasing_v() {
        for (name, mesh) in all_meshes() {
            for tri in mesh.indices.as_chunks::<3>().0 {
                let v: Vec<Vertex> = tri.iter().map(|&i| mesh.vertices[i as usize]).collect();
                let e1 = Vec3::from(v[1].position) - Vec3::from(v[0].position);
                let e2 = Vec3::from(v[2].position) - Vec3::from(v[0].position);
                let d1 = Vec2::from(v[1].uv) - Vec2::from(v[0].uv);
                let d2 = Vec2::from(v[2].uv) - Vec2::from(v[0].uv);
                let det = d1.x * d2.y - d2.x * d1.y;
                if det.abs() < 1e-8 || e1.cross(e2).length() < 1e-8 {
                    continue;
                }
                let dp_dv = (e2 * d1.x - e1 * d2.x) / det;
                let dp_du = (e1 * d2.y - e2 * d1.y) / det;
                for vert in &v {
                    let n = Vec3::from(vert.normal);
                    let t = Vec3::from_slice(&vert.tangent[..3]);
                    let b = n.cross(t) * vert.tangent[3];
                    assert!(b.dot(-dp_dv) > -1e-3, "{name}: bitangent orientation");
                    assert!(t.dot(dp_du) > -1e-3, "{name}: tangent orientation");
                }
            }
        }
    }

    #[test]
    fn generated_uv_mappings_are_not_mirrored() {
        // A non-mirrored mapping seen from outside yields a right-handed (T, B, N) frame,
        // i.e. a bitangent sign of +1 everywhere.
        for (name, mesh) in all_meshes() {
            assert!(
                mesh.vertices.iter().all(|v| v.tangent[3] == 1.0),
                "{name} has mirrored texture coordinates"
            );
        }
    }

    #[test]
    fn vertex_and_index_counts() {
        let cube = MeshData::cube(1.0);
        assert_eq!(cube.vertices.len(), 24);
        assert_eq!(cube.indices.len(), 36);

        let sphere = MeshData::uv_sphere(1.0, 16, 8);
        assert_eq!(sphere.vertices.len(), 17 * 9);
        assert_eq!(sphere.indices.len(), (16 * (8 - 1) * 6) as usize);

        let plane = MeshData::plane(Vec2::ONE, 0);
        assert_eq!(plane.vertices.len(), 4);
        assert_eq!(plane.indices.len(), 6);
        let plane = MeshData::plane(Vec2::ONE, 3);
        assert_eq!(plane.vertices.len(), 25);
        assert_eq!(plane.indices.len(), 4 * 4 * 6);

        let cyl = MeshData::cylinder(1.0, 1.0, 8);
        assert_eq!(cyl.vertices.len(), 9 * 2 + 2 * 10);
        assert_eq!(cyl.indices.len(), 8 * 6 + 2 * 8 * 3);

        let cone = MeshData::cone(1.0, 1.0, 8);
        assert_eq!(cone.vertices.len(), 9 * 2 + 10);
        assert_eq!(cone.indices.len(), 8 * 3 + 8 * 3);

        // Degenerate parameters are clamped instead of producing empty or invalid meshes.
        let tiny = MeshData::uv_sphere(1.0, 0, 0);
        tiny.validate().unwrap();
        assert!(tiny.triangle_count() > 0);
    }

    #[test]
    fn aabbs_match_dimensions() {
        let eps = 1e-5;
        let cube = MeshData::cuboid(Vec3::new(1.0, 2.0, 3.0)).aabb().unwrap();
        assert!((cube.min - Vec3::new(-0.5, -1.0, -1.5)).abs().max_element() < eps);
        assert!((cube.max - Vec3::new(0.5, 1.0, 1.5)).abs().max_element() < eps);

        let sphere = MeshData::uv_sphere(2.0, 32, 16).aabb().unwrap();
        assert!((sphere.max.y - 2.0).abs() < eps && (sphere.min.y + 2.0).abs() < eps);
        assert!(sphere.max.x <= 2.0 + eps && sphere.max.x > 1.95);

        let plane = MeshData::plane(Vec2::new(4.0, 2.0), 2).aabb().unwrap();
        assert!(
            (plane.size() - Vec3::new(4.0, 0.0, 2.0))
                .abs()
                .max_element()
                < eps
        );

        let capsule = MeshData::capsule(0.5, 3.0, 16, 8).aabb().unwrap();
        assert!((capsule.max.y - 1.5).abs() < eps && (capsule.min.y + 1.5).abs() < eps);
        // Height smaller than the diameter degenerates into a sphere.
        let ball = MeshData::capsule(0.5, 0.2, 16, 8).aabb().unwrap();
        assert!((ball.size().y - 1.0).abs() < eps);

        let cone = MeshData::cone(1.0, 2.0, 32).aabb().unwrap();
        assert!((cone.max.y - 1.0).abs() < eps && (cone.min.y + 1.0).abs() < eps);
        let cyl = MeshData::cylinder(0.25, 1.0, 32).aabb().unwrap();
        assert!((cyl.max.x - 0.25).abs() < eps);

        assert!(MeshData::default().aabb().is_none());
    }

    #[test]
    fn aabb_transform_and_ray() {
        let b = Aabb::new(Vec3::splat(-1.0), Vec3::splat(1.0));
        let m = Mat4::from_translation(Vec3::new(10.0, 0.0, 0.0))
            * Mat4::from_rotation_y(std::f32::consts::FRAC_PI_4)
            * Mat4::from_scale(Vec3::splat(2.0));
        let t = b.transformed(&m);
        let s2 = 2.0 * std::f32::consts::SQRT_2;
        assert!((t.max.x - (10.0 + s2)).abs() < 1e-4);
        assert!((t.max.y - 2.0).abs() < 1e-4);
        for c in b.corners() {
            assert!(t.contains(m.transform_point3(c) * 0.9999 + t.center() * 0.0001));
        }
        assert_eq!(
            b.intersect_ray(Vec3::new(0.0, 0.0, 5.0), Vec3::NEG_Z),
            Some(4.0)
        );
        assert_eq!(b.intersect_ray(Vec3::new(0.0, 3.0, 5.0), Vec3::NEG_Z), None);
        assert_eq!(b.intersect_ray(Vec3::ZERO, Vec3::X), Some(0.0));
        assert_eq!(b.intersect_ray(Vec3::new(0.0, 0.0, 5.0), Vec3::Z), None);
        let u = b.union(&Aabb::new(Vec3::ZERO, Vec3::splat(3.0)));
        assert_eq!(u.max, Vec3::splat(3.0));
        assert_eq!(u.min, Vec3::splat(-1.0));
    }

    #[test]
    fn flat_and_smooth_normals() {
        let mut mesh = MeshData::cube(1.0);
        for v in &mut mesh.vertices {
            v.normal = [0.0; 3];
        }
        mesh.generate_flat_normals();
        assert_eq!(mesh.vertices.len(), 36);
        mesh.validate().unwrap();
        for tri in mesh.indices.as_chunks::<3>().0 {
            let p: Vec<Vec3> = tri
                .iter()
                .map(|&i| Vec3::from(mesh.vertices[i as usize].position))
                .collect();
            let n = Vec3::from(mesh.vertices[tri[0] as usize].normal);
            assert!((n.length() - 1.0).abs() < 1e-5);
            let centroid = (p[0] + p[1] + p[2]) / 3.0;
            assert!(n.dot(centroid) > 0.0, "flat normal must point outwards");
        }

        let mut sphere = MeshData::uv_sphere(1.0, 16, 8);
        let reference: Vec<Vec3> = sphere.vertices.iter().map(|v| v.normal.into()).collect();
        sphere.generate_smooth_normals();
        let used: std::collections::HashSet<u32> = sphere.indices.iter().copied().collect();
        for (i, (v, r)) in sphere.vertices.iter().zip(reference).enumerate() {
            if !used.contains(&(i as u32)) {
                continue;
            }
            let n = Vec3::from(v.normal);
            assert!((n.length() - 1.0).abs() < 1e-4);
            // Seam/pole vertices are not welded so they only see some neighbours; still the
            // smoothed normal must stay in the same hemisphere as the analytic one.
            assert!(n.dot(r) > 0.5, "smooth normal deviates: {n} vs {r}");
        }
    }

    #[test]
    fn degenerate_uvs_still_yield_valid_tangents() {
        let mut mesh = MeshData::new(
            vec![
                Vertex::new(Vec3::ZERO, Vec3::Z, Vec2::ZERO),
                Vertex::new(Vec3::X, Vec3::Z, Vec2::ZERO),
                Vertex::new(Vec3::Y, Vec3::Z, Vec2::ZERO),
            ],
            vec![0, 1, 2],
        );
        mesh.generate_tangents();
        for v in &mesh.vertices {
            let t = Vec3::from_slice(&v.tangent[..3]);
            assert!((t.length() - 1.0).abs() < 1e-5);
            assert!(t.dot(Vec3::Z).abs() < 1e-5);
        }
    }

    #[test]
    fn helpers_skip_out_of_range_indices() {
        let mut empty = MeshData::new(vec![], vec![0, 1, 2]);
        empty.generate_tangents();
        empty.generate_smooth_normals();
        empty.generate_flat_normals();
        assert!(empty.vertices.is_empty() && empty.indices.is_empty());

        let v = |x: f32, y: f32| Vertex::new(Vec3::new(x, y, 0.0), Vec3::Z, Vec2::new(x, y));
        let mut mesh = MeshData::new(
            vec![v(0.0, 0.0), v(1.0, 0.0), v(0.0, 1.0)],
            vec![0, 1, 2, 0, 7, 2, 1, 2],
        );
        mesh.generate_smooth_normals();
        mesh.generate_tangents();
        assert!(
            mesh.vertices
                .iter()
                .all(|v| Vec3::from(v.normal).abs_diff_eq(Vec3::Z, 1e-6))
        );
        mesh.generate_flat_normals();
        assert_eq!(
            mesh.indices,
            vec![0, 1, 2],
            "invalid and partial triangles dropped"
        );
        mesh.validate().unwrap();
    }

    #[test]
    fn validation_rejects_bad_data() {
        let v = Vertex::new(Vec3::ZERO, Vec3::Y, Vec2::ZERO);
        assert!(MeshData::new(vec![v; 3], vec![0, 1]).validate().is_err());
        assert!(MeshData::new(vec![v; 3], vec![0, 1, 3]).validate().is_err());
        let mut nan = v;
        nan.position[0] = f32::NAN;
        assert!(
            MeshData::new(vec![nan; 3], vec![0, 1, 2])
                .validate()
                .is_err()
        );
        assert!(MeshData::new(vec![v; 3], vec![0, 1, 2]).validate().is_ok());
        assert!(MeshData::default().validate().is_ok());
        let mut bad_color = v;
        bad_color.color[3] = f32::INFINITY;
        assert!(
            MeshData::new(vec![bad_color; 3], vec![0, 1, 2])
                .validate()
                .is_err()
        );
    }

    fn triangle() -> MeshData {
        MeshData::new(
            vec![
                Vertex::new(Vec3::ZERO, Vec3::Z, Vec2::ZERO),
                Vertex::new(Vec3::X, Vec3::Z, Vec2::X),
                Vertex::new(Vec3::Y, Vec3::Z, Vec2::Y),
            ],
            vec![0, 1, 2],
        )
    }

    #[test]
    fn skin_and_morph_validation() {
        let mut m = triangle();
        assert!(!m.is_deformable());
        assert_eq!(Vertex::STRIDE, 64);
        assert_eq!(SkinVertex::STRIDE, 24);
        m.skin = Some(vec![SkinVertex::single(0); 2]);
        assert!(m.validate().is_err(), "one skin vertex per vertex");
        m.skin = Some(vec![SkinVertex::single(0); 3]);
        assert!(m.is_deformable());
        m.validate().unwrap();
        m.skin.as_mut().unwrap()[1].weights[2] = f32::NAN;
        assert!(m.validate().is_err());
        m.skin = None;
        m.morph_targets.push(MorphTarget {
            positions: vec![[0.0; 3]; 3],
            normals: vec![],
        });
        m.validate().unwrap();
        m.morph_targets[0].normals = vec![[0.0; 3]; 2];
        assert!(
            m.validate().is_err(),
            "normal deltas must cover every vertex"
        );
        m.morph_targets[0].normals.clear();
        m.morph_targets[0].positions[2][1] = f32::NAN;
        assert!(m.validate().is_err());
        m.morph_targets = vec![
            MorphTarget {
                positions: vec![[0.0; 3]; 3],
                normals: vec![],
            };
            MAX_MORPH_TARGETS + 1
        ];
        assert!(m.validate().is_err());
    }

    #[test]
    fn joint_bounds_cover_influenced_vertices() {
        let mut m = triangle();
        assert_eq!(m.joint_bounds(), (Vec::new(), None));
        m.skin = Some(vec![
            SkinVertex::single(0),
            SkinVertex {
                joints: [0, 2, 0, 0],
                weights: [0.5, 0.5, 0.0, 0.0],
            },
            SkinVertex::default(),
        ]);
        let (boxes, unbound) = m.joint_bounds();
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes[0], (0, Aabb::new(Vec3::ZERO, Vec3::X)));
        assert_eq!(boxes[1], (2, Aabb::new(Vec3::X, Vec3::X)));
        assert_eq!(unbound, Some(Aabb::new(Vec3::Y, Vec3::Y)));
        let t = MorphTarget {
            positions: vec![[0.0, -2.0, 0.5], [1.0, 0.0, 0.0], [0.0; 3]],
            normals: vec![],
        };
        assert_eq!(t.max_displacement(), Vec3::new(1.0, 2.0, 0.5));
    }

    #[test]
    fn flat_normals_unweld_skin_and_morph_targets() {
        let mut m = triangle();
        m.indices = vec![0, 1, 2, 2, 1, 0];
        m.skin = Some(vec![
            SkinVertex::single(0),
            SkinVertex::single(1),
            SkinVertex::single(2),
        ]);
        m.morph_targets.push(MorphTarget {
            positions: vec![[0.0; 3], [1.0; 3], [2.0; 3]],
            normals: vec![[0.0; 3]; 3],
        });
        m.generate_flat_normals();
        assert_eq!(m.vertices.len(), 6);
        let joints: Vec<u16> = m
            .skin
            .as_ref()
            .unwrap()
            .iter()
            .map(|s| s.joints[0])
            .collect();
        assert_eq!(joints, vec![0, 1, 2, 2, 1, 0]);
        assert_eq!(m.morph_targets[0].positions[3], [2.0; 3]);
        assert!(m.morph_targets[0].normals.is_empty());
        m.validate().unwrap();
    }
}
