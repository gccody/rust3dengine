//! Collision shape construction: primitive shapes from [`ColliderShape`],
//! and triangle meshes, convex hulls and heightfields from
//! [`MeshColliderShape`].
//!
//! `ember-physics` must not depend on the renderer, yet mesh colliders refer
//! to glTF assets. The runtime therefore supplies vertex data through the
//! [`MeshProvider`] trait (it implements it with its CPU glTF parser), and
//! this module only validates and converts plain triangle lists.
//!
//! All geometry is untrusted (it comes from asset files or scene data):
//! every check that parry would answer with a panic (NaN vertices,
//! out-of-range indices, mismatched heightfield sizes) happens here first
//! and becomes an error message instead.

use std::collections::HashMap;
use std::sync::Arc;

use ember_core::glam::Vec3;
use ember_core::physics::{MAX_HEIGHTFIELD_SAMPLES, MAX_HEIGHTFIELD_SIDE};
use ember_core::{ColliderShape, MeshSource};
use rapier3d::geometry::{Array2, HeightFieldFlags, SharedShape, TriMeshFlags};

use crate::convert::to_rp;

/// Most vertices accepted in one mesh collider.
pub const MAX_MESH_VERTICES: usize = 1 << 21;

/// Most triangles accepted in one triangle-mesh collider.
pub const MAX_MESH_TRIANGLES: usize = 1 << 21;

/// Smallest dimension a primitive shape is clamped to, so a zero scale
/// never produces a degenerate shape.
const MIN_EXTENT: f32 = 1e-4;

/// Triangle geometry of a mesh asset in its local space.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MeshGeometry {
    /// Vertex positions.
    pub vertices: Vec<Vec3>,
    /// Counter-clockwise triangles as indices into `vertices`.
    pub triangles: Vec<[u32; 3]>,
}

/// Supplies mesh geometry for mesh colliders.
///
/// Implemented by the runtime on top of its asset loading. The physics
/// caches the shapes it builds (see [`MAX_CACHED_MESH_ELEMENTS`]), so a
/// provider is asked again only when a shape has to be rebuilt.
pub trait MeshProvider {
    /// The geometry of `source` (one glTF node with all its primitives, or a
    /// primitive mesh), or a human-readable reason it is unavailable.
    fn mesh(&self, source: &MeshSource) -> Result<Arc<MeshGeometry>, String>;

    /// Forgets any geometry the provider cached (e.g. after mesh assets
    /// changed on disk). The default does nothing.
    fn clear(&self) {}
}

/// Mesh shapes are built at the entity's scale rounded to steps of this
/// ratio (1%), so an animated scale rebuilds (and caches) a shape only every
/// 1% instead of every frame.
pub const MESH_SCALE_STEP: f32 = 1.01;

/// Budget of the mesh shape cache in elements (triangles of triangle
/// meshes, points of convex hulls). Shapes no collider uses any more are
/// evicted, least recently used first, when the budget is exceeded; shapes in
/// use are never evicted, so live colliders are unaffected.
pub const MAX_CACHED_MESH_ELEMENTS: usize = 256 * 1024;

/// The 1%-step bucket of each scale component (see [`MESH_SCALE_STEP`]).
pub(crate) fn scale_bucket(scale: Vec3) -> [i32; 3] {
    let s = sanitize_scale(scale);
    let step = MESH_SCALE_STEP.ln();
    [s.x, s.y, s.z].map(|v| (v.ln() / step).round() as i32)
}

/// The scale a bucket stands for.
pub(crate) fn bucket_scale(bucket: [i32; 3]) -> Vec3 {
    let [x, y, z] = bucket.map(|b| MESH_SCALE_STEP.powi(b));
    Vec3::new(x, y, z)
}

/// Cache key of a mesh-derived shape: the mesh, the kind of shape and the
/// scale bucket.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MeshShapeKey {
    pub(crate) convex: bool,
    pub(crate) source: MeshSource,
    pub(crate) bucket: [i32; 3],
}

impl MeshShapeKey {
    pub(crate) fn new(convex: bool, source: &MeshSource, bucket: [i32; 3]) -> Self {
        Self {
            convex,
            source: source.clone(),
            bucket,
        }
    }
}

#[derive(Debug)]
struct CacheEntry {
    shape: SharedShape,
    elements: usize,
    last_used: u64,
}

/// Built mesh shapes shared by every collider using the same mesh, kind and
/// scale bucket, bounded by [`MAX_CACHED_MESH_ELEMENTS`].
#[derive(Debug, Default)]
pub(crate) struct ShapeCache {
    entries: HashMap<MeshShapeKey, CacheEntry>,
    elements: usize,
    clock: u64,
}

impl ShapeCache {
    /// A cached shape (marks it as recently used).
    pub(crate) fn get(&mut self, key: &MeshShapeKey) -> Option<SharedShape> {
        self.clock += 1;
        let clock = self.clock;
        self.entries.get_mut(key).map(|e| {
            e.last_used = clock;
            e.shape.clone()
        })
    }

    /// Adds a shape of `elements` triangles or points, then evicts unused
    /// shapes while the cache is over budget.
    pub(crate) fn insert(&mut self, key: MeshShapeKey, shape: SharedShape, elements: usize) {
        self.clock += 1;
        if let Some(old) = self.entries.insert(
            key,
            CacheEntry {
                shape,
                elements,
                last_used: self.clock,
            },
        ) {
            self.elements -= old.elements;
        }
        self.elements += elements;
        self.trim(MAX_CACHED_MESH_ELEMENTS);
    }

    /// Evicts shapes no collider holds, least recently used first, until at
    /// most `budget` elements remain (or only shapes in use are left).
    pub(crate) fn trim(&mut self, budget: usize) {
        while self.elements > budget {
            // Only the cache holds an unused shape.
            let victim = self
                .entries
                .iter()
                .filter(|(_, e)| Arc::strong_count(&e.shape.0) == 1)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone());
            let Some(key) = victim else {
                return;
            };
            if let Some(e) = self.entries.remove(&key) {
                self.elements -= e.elements;
            }
        }
    }

    /// Number of cached shapes.
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Elements (triangles or points) of all cached shapes.
    pub(crate) fn elements(&self) -> usize {
        self.elements
    }

    /// Forgets every cached shape.
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.elements = 0;
    }
}

/// A primitive collider shape scaled by the entity's world scale.
///
/// Spheres take the largest scale component and capsules/cylinders the
/// largest horizontal one, since those shapes cannot be stretched.
pub(crate) fn primitive_shape(shape: &ColliderShape, scale: Vec3) -> SharedShape {
    let s = sanitize_scale(scale);
    let radial = s.x.max(s.z);
    let finite = |v: f32| if v.is_finite() { v.abs() } else { 0.0 };
    match *shape {
        ColliderShape::Box { half_extents } => {
            let h = Vec3::new(
                finite(half_extents.x),
                finite(half_extents.y),
                finite(half_extents.z),
            ) * s;
            let h = h.max(Vec3::splat(MIN_EXTENT));
            SharedShape::cuboid(h.x, h.y, h.z)
        }
        ColliderShape::Sphere { radius } => {
            SharedShape::ball((finite(radius) * s.max_element()).max(MIN_EXTENT))
        }
        ColliderShape::Capsule {
            half_height,
            radius,
        } => SharedShape::capsule_y(
            finite(half_height) * s.y,
            (finite(radius) * radial).max(MIN_EXTENT),
        ),
        ColliderShape::Cylinder {
            half_height,
            radius,
        } => SharedShape::cylinder(
            (finite(half_height) * s.y).max(MIN_EXTENT),
            (finite(radius) * radial).max(MIN_EXTENT),
        ),
    }
}

/// Absolute, finite scale with every component at least [`MIN_EXTENT`].
fn sanitize_scale(scale: Vec3) -> Vec3 {
    let s = if scale.is_finite() {
        scale.abs()
    } else {
        Vec3::ONE
    };
    s.max(Vec3::splat(MIN_EXTENT))
}

/// Checks vertex data shared by triangle meshes and convex hulls.
fn validate_vertices(g: &MeshGeometry) -> Result<(), String> {
    if g.vertices.is_empty() {
        return Err("the mesh has no vertices".into());
    }
    if g.vertices.len() > MAX_MESH_VERTICES {
        return Err(format!(
            "the mesh has {} vertices (at most {MAX_MESH_VERTICES} are supported)",
            g.vertices.len()
        ));
    }
    if !g.vertices.iter().all(|v| v.is_finite()) {
        return Err("the mesh has NaN or infinite vertex positions".into());
    }
    Ok(())
}

/// Builds a triangle-mesh shape. Degenerate (zero-area) triangles are
/// dropped; a mesh with no usable triangle is an error.
pub(crate) fn trimesh_shape(g: &MeshGeometry, scale: Vec3) -> Result<SharedShape, String> {
    validate_vertices(g)?;
    if g.triangles.is_empty() {
        return Err("the mesh has no triangles".into());
    }
    if g.triangles.len() > MAX_MESH_TRIANGLES {
        return Err(format!(
            "the mesh has {} triangles (at most {MAX_MESH_TRIANGLES} are supported)",
            g.triangles.len()
        ));
    }
    let count = g.vertices.len();
    if let Some(bad) = g.triangles.iter().flatten().find(|&&i| i as usize >= count) {
        return Err(format!(
            "triangle index {bad} is out of range ({count} vertices)"
        ));
    }
    let s = sanitize_scale(scale);
    let vertices: Vec<Vec3> = g.vertices.iter().map(|v| *v * s).collect();
    let extent = bounds_extent(&vertices);
    // Area threshold relative to the mesh size, so tiny but valid meshes
    // keep their triangles.
    let min_area2 = (extent * extent * 1e-12).max(f32::MIN_POSITIVE);
    let triangles: Vec<[u32; 3]> = g
        .triangles
        .iter()
        .copied()
        .filter(|t| {
            let [a, b, c] = t.map(|i| vertices[i as usize]);
            (b - a).cross(c - a).length_squared() > min_area2
        })
        .collect();
    if triangles.is_empty() {
        return Err("every triangle of the mesh is degenerate (zero area)".into());
    }
    let points = vertices.into_iter().map(to_rp).collect();
    SharedShape::trimesh_with_flags(points, triangles, TriMeshFlags::FIX_INTERNAL_EDGES)
        .map_err(|e| format!("invalid triangle mesh: {e}"))
}

/// Builds the convex hull of a mesh's vertices.
pub(crate) fn convex_shape(g: &MeshGeometry, scale: Vec3) -> Result<SharedShape, String> {
    validate_vertices(g)?;
    let s = sanitize_scale(scale);
    let scaled: Vec<Vec3> = g.vertices.iter().map(|v| *v * s).collect();
    let degenerate = || {
        "the convex hull is degenerate (the vertices are flat or fewer than four distinct points)"
            .to_string()
    };
    let points: Vec<_> = scaled.iter().map(|v| to_rp(*v)).collect();
    let hull = SharedShape::convex_hull(&points).ok_or_else(degenerate)?;
    // parry accepts flat hulls; they have no volume, hence no mass.
    let extent = bounds_extent(&scaled);
    let volume = hull.mass_properties(1.0).mass();
    if !(volume.is_finite() && volume > extent * extent * extent * 1e-9) {
        return Err(degenerate());
    }
    Ok(hull)
}

/// Builds a heightfield centred on the origin. `heights` are row-major with
/// rows along Z and columns along X; `size` is (X extent, height scale,
/// Z extent) before `scale`.
pub(crate) fn heightfield_shape(
    rows: u32,
    cols: u32,
    heights: &[f32],
    size: Vec3,
    scale: Vec3,
) -> Result<SharedShape, String> {
    if rows < 2 || cols < 2 {
        return Err(format!(
            "a heightfield needs at least 2 rows and 2 columns, got {rows}x{cols}"
        ));
    }
    if rows > MAX_HEIGHTFIELD_SIDE || cols > MAX_HEIGHTFIELD_SIDE {
        return Err(format!(
            "a heightfield side is limited to {MAX_HEIGHTFIELD_SIDE} samples, got {rows}x{cols}"
        ));
    }
    let (rows, cols) = (rows as usize, cols as usize);
    let samples = rows * cols;
    if samples > MAX_HEIGHTFIELD_SAMPLES {
        return Err(format!(
            "a heightfield is limited to {MAX_HEIGHTFIELD_SAMPLES} samples, got {samples}"
        ));
    }
    if heights.len() != samples {
        return Err(format!(
            "a {rows}x{cols} heightfield needs {samples} heights, got {}",
            heights.len()
        ));
    }
    if !heights.iter().all(|h| h.is_finite()) {
        return Err("the heightfield has NaN or infinite heights".into());
    }
    if !(size.is_finite() && size.x > 0.0 && size.z > 0.0) {
        return Err(format!(
            "the heightfield size must be finite with positive X and Z extents, got {size}"
        ));
    }
    let s = sanitize_scale(scale);
    // parry stores heights column-major (index `row + col * rows`).
    let mut column_major = vec![0.0; samples];
    for row in 0..rows {
        for col in 0..cols {
            column_major[row + col * rows] = heights[row * cols + col];
        }
    }
    Ok(SharedShape::heightfield_with_flags(
        Array2::new(rows, cols, column_major),
        to_rp(size * s),
        HeightFieldFlags::FIX_INTERNAL_EDGES,
    ))
}

/// Largest side of the bounding box of `points`.
fn bounds_extent(points: &[Vec3]) -> f32 {
    let (min, max) = points.iter().fold(
        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
        |(lo, hi), p| (lo.min(*p), hi.max(*p)),
    );
    (max - min).max_element().max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad() -> MeshGeometry {
        MeshGeometry {
            vertices: vec![
                Vec3::new(-1.0, 0.0, -1.0),
                Vec3::new(1.0, 0.0, -1.0),
                Vec3::new(1.0, 0.0, 1.0),
                Vec3::new(-1.0, 0.0, 1.0),
            ],
            triangles: vec![[0, 2, 1], [0, 3, 2]],
        }
    }

    fn tetra() -> MeshGeometry {
        MeshGeometry {
            vertices: vec![Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::Z],
            triangles: vec![[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]],
        }
    }

    #[test]
    fn primitive_shapes_survive_bad_numbers() {
        for shape in [
            ColliderShape::Box {
                half_extents: Vec3::new(f32::NAN, -1.0, 0.0),
            },
            ColliderShape::Sphere {
                radius: f32::INFINITY,
            },
            ColliderShape::Capsule {
                half_height: f32::NAN,
                radius: -2.0,
            },
            ColliderShape::Cylinder {
                half_height: 0.0,
                radius: 0.0,
            },
        ] {
            let s = primitive_shape(&shape, Vec3::new(f32::NAN, 0.0, -3.0));
            let aabb = s.compute_local_aabb();
            assert!(aabb.mins.is_finite() && aabb.maxs.is_finite(), "{shape:?}");
        }
    }

    #[test]
    fn trimesh_validation() {
        assert!(trimesh_shape(&quad(), Vec3::ONE).is_ok());
        let empty = MeshGeometry::default();
        assert!(
            trimesh_shape(&empty, Vec3::ONE)
                .unwrap_err()
                .contains("no vertices")
        );
        let mut no_tris = quad();
        no_tris.triangles.clear();
        assert!(
            trimesh_shape(&no_tris, Vec3::ONE)
                .unwrap_err()
                .contains("no triangles")
        );
        let mut nan = quad();
        nan.vertices[1].x = f32::NAN;
        assert!(trimesh_shape(&nan, Vec3::ONE).unwrap_err().contains("NaN"));
        let mut out_of_range = quad();
        out_of_range.triangles.push([0, 1, 9]);
        assert!(
            trimesh_shape(&out_of_range, Vec3::ONE)
                .unwrap_err()
                .contains("out of range")
        );
        let degenerate = MeshGeometry {
            vertices: vec![Vec3::ZERO, Vec3::X, Vec3::X * 2.0],
            triangles: vec![[0, 1, 2], [0, 0, 1]],
        };
        assert!(
            trimesh_shape(&degenerate, Vec3::ONE)
                .unwrap_err()
                .contains("degenerate")
        );
        // Degenerate triangles next to good ones are simply dropped.
        let mut mixed = quad();
        mixed.triangles.push([0, 0, 1]);
        assert!(trimesh_shape(&mixed, Vec3::ONE).is_ok());
    }

    #[test]
    fn convex_hull_validation() {
        let hull = convex_shape(&tetra(), Vec3::splat(2.0)).unwrap();
        let aabb = hull.compute_local_aabb();
        assert!((aabb.maxs.x - 2.0).abs() < 1e-5);
        // Flat point sets have no volume.
        assert!(
            convex_shape(&quad(), Vec3::ONE)
                .unwrap_err()
                .contains("degenerate")
        );
        let mut nan = tetra();
        nan.vertices[0] = Vec3::splat(f32::INFINITY);
        assert!(convex_shape(&nan, Vec3::ONE).is_err());
    }

    #[test]
    fn heightfield_validation() {
        let ok = heightfield_shape(
            2,
            3,
            &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0],
            Vec3::splat(4.0),
            Vec3::ONE,
        );
        let aabb = ok.unwrap().compute_local_aabb();
        assert!((aabb.maxs.x - 2.0).abs() < 1e-5 && (aabb.maxs.y - 20.0).abs() < 1e-4);
        assert!(heightfield_shape(1, 3, &[0.0; 3], Vec3::ONE, Vec3::ONE).is_err());
        assert!(heightfield_shape(2, 2, &[0.0; 3], Vec3::ONE, Vec3::ONE).is_err());
        assert!(heightfield_shape(2, 2, &[0.0, f32::NAN, 0.0, 0.0], Vec3::ONE, Vec3::ONE).is_err());
        assert!(heightfield_shape(2, 2, &[0.0; 4], Vec3::new(0.0, 1.0, 1.0), Vec3::ONE).is_err());
        assert!(heightfield_shape(5000, 2, &[], Vec3::ONE, Vec3::ONE).is_err());
        assert!(heightfield_shape(4096, 4096, &[], Vec3::ONE, Vec3::ONE).is_err());
    }

    #[test]
    fn shape_keys_distinguish_kind_mesh_and_scale_bucket() {
        let a = MeshSource::Gltf {
            path: "a.glb".into(),
            node: 0,
        };
        let one = scale_bucket(Vec3::ONE);
        assert_eq!(one, [0, 0, 0]);
        assert_eq!(scale_bucket(-Vec3::ONE), one, "mirrored scale");
        assert_eq!(scale_bucket(Vec3::splat(1.004)), one, "within 1%");
        assert_ne!(scale_bucket(Vec3::splat(1.006)), one);
        assert!(bucket_scale(scale_bucket(Vec3::splat(2.0))).abs_diff_eq(Vec3::splat(2.0), 0.02));
        let k = MeshShapeKey::new(false, &a, one);
        assert_ne!(k, MeshShapeKey::new(true, &a, one));
        assert_ne!(
            k,
            MeshShapeKey::new(false, &a, scale_bucket(Vec3::splat(2.0)))
        );
        assert_ne!(k, MeshShapeKey::new(false, &MeshSource::default(), one));
    }

    #[test]
    fn cache_evicts_unused_shapes_over_budget() {
        let mut cache = ShapeCache::default();
        let key = |i: i32| MeshShapeKey::new(false, &MeshSource::default(), [i, 0, 0]);
        let held = SharedShape::ball(1.0);
        cache.insert(key(0), held.clone(), MAX_CACHED_MESH_ELEMENTS / 2);
        for i in 1..10 {
            cache.insert(key(i), SharedShape::ball(1.0), MAX_CACHED_MESH_ELEMENTS / 4);
            assert!(cache.elements() <= MAX_CACHED_MESH_ELEMENTS);
        }
        // The shape still in use survived; the oldest unused ones went.
        assert!(cache.get(&key(0)).is_some());
        assert!(cache.get(&key(1)).is_none());
        assert!(cache.get(&key(9)).is_some());
        assert_eq!(cache.len(), 3);
        // Shapes in use are never evicted, even over budget.
        drop(held);
        let mut all = ShapeCache::default();
        let kept: Vec<SharedShape> = (0..5).map(|_| SharedShape::ball(1.0)).collect();
        for (i, s) in kept.iter().enumerate() {
            all.insert(key(i as i32), s.clone(), MAX_CACHED_MESH_ELEMENTS);
        }
        assert_eq!(all.len(), 5);
        drop(kept);
        all.trim(0);
        assert_eq!(all.len(), 0);
        assert_eq!(all.elements(), 0);
    }
}
