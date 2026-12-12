//! Level-design operations of the editor: surface ray casts, vertex
//! snapping, placing objects on surfaces and array duplication.
//!
//! These need the triangles of what is drawn, not the bounding boxes the
//! viewport picks with: a vertex snap must land exactly on a corner and a
//! surface placement must follow a ramp's slope. The geometry comes from
//! the same CPU mesh loader the physics uses for mesh colliders
//! ([`AssetMeshProvider`]), so it works without a GPU — the GUI, headless
//! mode and RPC clients share one implementation. Meshes are cached per
//! source and dropped when a model file changes on disk.
//!
//! The decisions themselves (which vertex, where an object rests, how a
//! group follows) live in [`crate::snapping`].

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::SystemTime;

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Mat4, Quat, Vec2, Vec3};
use ember_runtime::core::{EntityId, MeshRenderer, MeshSource, Name, Transform, World};
use ember_runtime::physics::{MeshGeometry, MeshProvider};
use ember_runtime::physics_meshes::AssetMeshProvider;
use ember_runtime::renderer::CameraDesc;
use serde::Serialize;

use super::{EditorCore, EditorResult, invalid, unique_copy_name};
use crate::camera::{screen_ray, world_to_screen};
use crate::snapping::{
    Aabb, array_offsets, nearest_on_screen, nearest_point, ray_triangle, surface_placement,
    turned_local_rotation,
};

/// Most copies one array duplicate may make (per selected object).
pub const MAX_ARRAY_COPIES: usize = 1000;
/// Most entities (copies and their descendants) one array duplicate may
/// create, so a deep hierarchy cannot multiply into an unbounded scene.
pub const MAX_ARRAY_ENTITIES: usize = 20_000;
/// Largest array offset component, in metres.
pub const MAX_ARRAY_OFFSET: f32 = 100_000.0;
/// Most meshes the snapping geometry cache holds; past it the cache starts
/// over (entries are rebuilt from the asset loader on demand).
const MAX_CACHED_MESHES: usize = 256;
/// How far a ray cast reaches when it hits nothing but the ground plane.
const MAX_GROUND_DISTANCE: f32 = 10_000.0;

/// A mesh in its own space, prepared for ray casts and vertex snapping.
#[derive(Debug)]
struct LocalMesh {
    vertices: Vec<Vec3>,
    triangles: Vec<[u32; 3]>,
    /// Where each primitive's triangles end in `triangles` (exclusive,
    /// ascending): triangle `t` belongs to the first primitive whose end is
    /// above `t`. Empty when the split is unknown.
    part_ends: Vec<u32>,
    /// Distinct vertex positions (a cube has 24 vertices but 8 corners).
    corners: Vec<Vec3>,
    min: Vec3,
    max: Vec3,
}

impl LocalMesh {
    #[cfg(test)]
    fn new(vertices: Vec<Vec3>, triangles: Vec<[u32; 3]>) -> Option<Self> {
        Self::with_parts(vertices, triangles, &[])
    }

    /// A mesh whose triangles come from primitives of `parts` triangles each
    /// (in order; ignored unless they add up to the triangle count).
    fn with_parts(vertices: Vec<Vec3>, triangles: Vec<[u32; 3]>, parts: &[u32]) -> Option<Self> {
        let count = u32::try_from(vertices.len()).ok()?;
        let total: u64 = parts.iter().map(|&p| u64::from(p)).sum();
        let parts = if total == triangles.len() as u64 {
            parts
        } else {
            &[]
        };
        // Drop broken triangles, keeping each primitive's range right.
        let mut part_ends = Vec::with_capacity(parts.len());
        let mut kept = Vec::with_capacity(triangles.len());
        let mut part = 0;
        let mut part_end = parts.first().copied().unwrap_or(0) as usize;
        for (i, t) in triangles.into_iter().enumerate() {
            while !parts.is_empty() && i >= part_end && part < parts.len() {
                part_ends.push(kept.len() as u32);
                part += 1;
                part_end += parts.get(part).copied().unwrap_or(0) as usize;
            }
            if t.iter().all(|i| *i < count) {
                kept.push(t);
            }
        }
        while part_ends.len() < parts.len() {
            part_ends.push(kept.len() as u32);
        }
        let triangles = kept;
        let vertices: Vec<Vec3> = vertices.into_iter().map(sanitize).collect();
        let (min, max) = vertices.iter().fold(
            (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(lo, hi), v| (lo.min(*v), hi.max(*v)),
        );
        if !min.is_finite() || !max.is_finite() {
            return None;
        }
        // Positions equal to 1e-5 m are the same corner. The key is the
        // rounded value's bits (+0.0 folds -0.0 in), which never saturates
        // the way an integer conversion would far from the origin.
        let mut seen = BTreeSet::new();
        let corners = vertices
            .iter()
            .copied()
            .filter(|v| {
                seen.insert(
                    ((v * 1e5).round() + Vec3::ZERO)
                        .to_array()
                        .map(f32::to_bits),
                )
            })
            .collect();
        Some(Self {
            vertices,
            triangles,
            part_ends,
            corners,
            min,
            max,
        })
    }

    /// The primitive (material slot index) triangle `t` belongs to.
    fn part_of(&self, t: usize) -> Option<usize> {
        if self.part_ends.is_empty() {
            return None;
        }
        Some(self.part_ends.partition_point(|&end| end as usize <= t))
            .filter(|&p| p < self.part_ends.len())
    }

    /// Ray parameter where the local-space ray enters the bounding box.
    fn box_entry(&self, o: Vec3, d: Vec3) -> Option<f32> {
        let mut t0 = 0.0f32;
        let mut t1 = f32::INFINITY;
        for a in 0..3 {
            if d[a].abs() < 1e-12 {
                if o[a] < self.min[a] - 1e-4 || o[a] > self.max[a] + 1e-4 {
                    return None;
                }
                continue;
            }
            let inv = 1.0 / d[a];
            let (mut n, mut f) = ((self.min[a] - o[a]) * inv, (self.max[a] - o[a]) * inv);
            if n > f {
                std::mem::swap(&mut n, &mut f);
            }
            t0 = t0.max(n - 1e-4);
            t1 = t1.min(f + 1e-4);
            if t0 > t1 {
                return None;
            }
        }
        Some(t0)
    }
}

fn sanitize(v: Vec3) -> Vec3 {
    if v.is_finite() { v } else { Vec3::ZERO }
}

/// Cached mesh geometry for level-design queries.
pub(crate) struct LevelGeometry {
    provider: AssetMeshProvider,
    assets: Arc<dyn AssetSource>,
    meshes: HashMap<MeshSource, Option<Arc<LocalMesh>>>,
    /// Modification times of the model files the cache read (interior: mesh colliders
    /// read through [`MeshProvider`], which takes `&self`).
    stamps: RefCell<HashMap<String, Option<SystemTime>>>,
}

impl std::fmt::Debug for LevelGeometry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LevelGeometry")
            .field("meshes", &self.meshes.len())
            .finish_non_exhaustive()
    }
}

impl LevelGeometry {
    pub(crate) fn new(assets: Arc<dyn AssetSource>) -> Self {
        Self {
            provider: AssetMeshProvider::new(assets.clone()),
            assets,
            meshes: HashMap::new(),
            stamps: RefCell::new(HashMap::new()),
        }
    }

    /// Remembers when the model file `path` was last changed (first read only), so
    /// [`Self::refresh`] notices when it changes.
    fn stamp(&self, path: &str) {
        let mut stamps = self.stamps.borrow_mut();
        if !stamps.contains_key(path) {
            stamps.insert(path.to_string(), self.assets.modified(path));
        }
    }

    fn local_mesh(&mut self, source: &MeshSource) -> Option<Arc<LocalMesh>> {
        if let Some(m) = self.meshes.get(source) {
            return m.clone();
        }
        if self.meshes.len() >= MAX_CACHED_MESHES {
            self.provider.clear();
            self.meshes.clear();
            self.stamps.get_mut().clear();
        }
        if let MeshSource::Gltf { path, .. } = source {
            self.stamp(path);
        }
        let parts = self.provider.primitive_parts(source).unwrap_or_default();
        let mesh = self.provider.mesh(source).ok().and_then(|g| {
            LocalMesh::with_parts(g.vertices.clone(), g.triangles.clone(), &parts).map(Arc::new)
        });
        self.meshes.insert(source.clone(), mesh.clone());
        mesh
    }

    /// Forgets everything when a model file the cache read has changed.
    pub(crate) fn refresh(&mut self) {
        let changed = self
            .stamps
            .get_mut()
            .iter()
            .any(|(path, stamp)| self.assets.modified(path) != *stamp);
        if changed {
            self.provider.clear();
            self.meshes.clear();
            self.stamps.get_mut().clear();
        }
    }
}

/// Mesh colliders' geometry for the trigger checks, from the same loader and cache
/// (forgotten by [`LevelGeometry::refresh`] when a model file changes).
impl MeshProvider for LevelGeometry {
    fn mesh(&self, source: &MeshSource) -> Result<Arc<MeshGeometry>, String> {
        if let MeshSource::Gltf { path, .. } = source {
            self.stamp(path);
        }
        self.provider.mesh(source)
    }

    fn gltf_mesh(&self, path: &str, mesh: usize) -> Result<Arc<MeshGeometry>, String> {
        self.stamp(path);
        self.provider.gltf_mesh(path, mesh)
    }
}

/// A ray hit on the level.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct SurfaceHit {
    /// The entity whose mesh was hit (`None` for the ground plane).
    pub entity: Option<EntityId>,
    /// World-space hit point.
    pub point: Vec3,
    /// Unit surface normal facing the ray's origin.
    pub normal: Vec3,
    /// Distance from the ray origin.
    pub distance: f32,
    /// The primitive of the entity's mesh that was hit (its material slot
    /// index, see `MeshRenderer::material_slots`), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primitive: Option<usize>,
}

/// What [`EditorCore::snap_vertex`] did.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct VertexSnap {
    /// The selection's vertex that was moved (before the move).
    pub source: Vec3,
    /// The scene vertex it landed on.
    pub target: Vec3,
    /// The translation applied to the selection.
    pub offset: Vec3,
}

/// Visible, active mesh entities not in `exclude`, in ascending id order.
fn mesh_entities(world: &World, exclude: &BTreeSet<EntityId>) -> Vec<(EntityId, MeshSource)> {
    let inactive = world.inactive_entities();
    let mut out: Vec<(EntityId, MeshSource)> = world
        .entities()
        .into_iter()
        .filter(|id| !exclude.contains(id) && !inactive.contains(id))
        .filter_map(|id| {
            let m = world.get::<MeshRenderer>(id)?;
            m.visible.then(|| (id, m.mesh.clone()))
        })
        .collect();
    out.sort_by_key(|(id, _)| *id);
    out
}

/// The ids and all their descendants.
fn with_descendants(world: &World, ids: &[EntityId]) -> BTreeSet<EntityId> {
    let mut set = BTreeSet::new();
    for &id in ids {
        if world.contains(id) {
            set.insert(id);
            set.extend(world.descendants(id));
        }
    }
    set
}

/// The orientation of `id` (`None`: the world itself): the product of the
/// local rotations of it and its ancestors, ignoring scales. Snapping turns
/// objects relative to this instead of a rotation decomposed from the
/// world matrix, which flips for mirrored (negative) scales and skews under
/// non-uniformly scaled parents.
pub fn orientation(world: &World, id: Option<EntityId>) -> Quat {
    let mut rot = Quat::IDENTITY;
    let mut cursor = id;
    let mut steps = 0;
    while let Some(e) = cursor {
        if steps > world.len() {
            break; // A parent cycle: stop rather than loop.
        }
        steps += 1;
        let local = world
            .get::<Transform>(e)
            .map_or(Quat::IDENTITY, |t| t.rotation);
        rot = local * rot;
        cursor = world.parent(e);
    }
    rot.normalize()
}

/// The ids that have no ancestor in `ids` (moving a parent moves its
/// children), in the given order, without duplicates or dead entities.
pub fn top_level(world: &World, ids: &[EntityId]) -> Vec<EntityId> {
    let set: BTreeSet<EntityId> = ids.iter().copied().collect();
    let mut out = Vec::new();
    for &id in ids {
        if !world.contains(id) || out.contains(&id) {
            continue;
        }
        let mut p = world.parent(id);
        let mut nested = false;
        while let Some(pid) = p {
            if set.contains(&pid) {
                nested = true;
                break;
            }
            p = world.parent(pid);
        }
        if !nested {
            out.push(id);
        }
    }
    out
}

fn raycast(
    world: &World,
    geo: &mut LevelGeometry,
    origin: Vec3,
    dir: Vec3,
    exclude: &BTreeSet<EntityId>,
    ground: bool,
) -> Option<SurfaceHit> {
    let d = dir.normalize_or_zero();
    if d == Vec3::ZERO || !origin.is_finite() {
        return None;
    }
    let mut best: Option<SurfaceHit> = None;
    for (id, source) in mesh_entities(world, exclude) {
        let Some(mesh) = geo.local_mesh(&source) else {
            continue;
        };
        let m = world.compute_global_transform(id).matrix();
        if m.determinant().abs() < 1e-12 {
            continue;
        }
        let inv = m.inverse();
        let (lo, ld) = (inv.transform_point3(origin), inv.transform_vector3(d));
        let Some(entry) = mesh.box_entry(lo, ld) else {
            continue;
        };
        if best.is_some_and(|b| entry > b.distance) {
            continue;
        }
        let normal_matrix = inv.transpose();
        for (index, t) in mesh.triangles.iter().enumerate() {
            let [a, b, c] = t.map(|i| mesh.vertices[i as usize]);
            let Some((t, n)) = ray_triangle(lo, ld, a, b, c) else {
                continue;
            };
            if best.is_some_and(|b| t >= b.distance) {
                continue;
            }
            let mut wn = normal_matrix.transform_vector3(n).normalize_or_zero();
            if wn.dot(d) > 0.0 {
                wn = -wn;
            }
            if wn != Vec3::ZERO {
                best = Some(SurfaceHit {
                    entity: Some(id),
                    point: origin + d * t,
                    normal: wn,
                    distance: t,
                    primitive: mesh.part_of(index),
                });
            }
        }
    }
    if ground && d.y < -1e-6 {
        let t = -origin.y / d.y;
        if (0.0..=MAX_GROUND_DISTANCE).contains(&t) && best.is_none_or(|b| t < b.distance) {
            best = Some(SurfaceHit {
                entity: None,
                point: Vec3::new(origin.x + d.x * t, 0.0, origin.z + d.z * t),
                normal: Vec3::Y,
                distance: t,
                primitive: None,
            });
        }
    }
    best
}

/// World-space distinct vertices of one mesh entity.
fn entity_corners(
    world: &World,
    geo: &mut LevelGeometry,
    id: EntityId,
    source: &MeshSource,
) -> Vec<Vec3> {
    let Some(mesh) = geo.local_mesh(source) else {
        return Vec::new();
    };
    let m = world.compute_global_transform(id).matrix();
    mesh.corners
        .iter()
        .map(|v| m.transform_point3(*v))
        .collect()
}

/// World-space distinct vertices of `id`'s own mesh (none when it has no visible one).
pub(super) fn entity_mesh_corners(
    world: &World,
    geo: &mut LevelGeometry,
    id: EntityId,
) -> Vec<Vec3> {
    world
        .get::<MeshRenderer>(id)
        .filter(|m| m.visible)
        .map(|m| m.mesh.clone())
        .map_or_else(Vec::new, |source| entity_corners(world, geo, id, &source))
}

/// World-space distinct vertices of the visible, active meshes in the
/// subtree of `root` in any `world` (also scratch worlds used to measure a
/// prefab before placing it).
pub(super) fn subtree_corners(world: &World, geo: &mut LevelGeometry, root: EntityId) -> Vec<Vec3> {
    let set = with_descendants(world, &[root]);
    let inactive = world.inactive_entities();
    let mut out = Vec::new();
    for id in set {
        if inactive.contains(&id) {
            continue;
        }
        if let Some(source) = world
            .get::<MeshRenderer>(id)
            .filter(|m| m.visible)
            .map(|m| m.mesh.clone())
        {
            out.extend(entity_corners(world, geo, id, &source));
        }
    }
    out
}

/// Screen-space rectangle of a mesh's bounding box (`None` if any corner is
/// behind the camera, which means "maybe under the cursor").
fn screen_rect(
    cam: &CameraDesc,
    viewport: Vec2,
    m: Mat4,
    mesh: &LocalMesh,
) -> Option<(Vec2, Vec2)> {
    let mut lo = Vec2::splat(f32::INFINITY);
    let mut hi = Vec2::splat(f32::NEG_INFINITY);
    for i in 0..8 {
        let c = Vec3::new(
            if i & 1 == 0 { mesh.min.x } else { mesh.max.x },
            if i & 2 == 0 { mesh.min.y } else { mesh.max.y },
            if i & 4 == 0 { mesh.min.z } else { mesh.max.z },
        );
        let s = world_to_screen(cam, m.transform_point3(c), viewport)?;
        lo = lo.min(s);
        hi = hi.max(s);
    }
    Some((lo, hi))
}

impl EditorCore {
    /// Splits the borrow: the active world and the geometry cache.
    /// The geometry of mesh colliders (the trigger checks' mesh floors), cached with the
    /// level geometry.
    pub(crate) fn collider_meshes(&self) -> &dyn MeshProvider {
        &self.level
    }

    fn world_and_geometry(&mut self) -> (&World, &mut LevelGeometry) {
        let world = match &self.play {
            Some(p) => &p.sim.state.world,
            None => &self.world,
        };
        (world, &mut self.level)
    }

    /// Casts a ray against the triangles of every visible, active mesh of
    /// the active world (skipping `exclude` and their descendants) and,
    /// with `ground`, the ground plane `y = 0`. Returns the nearest hit.
    pub fn raycast_surface(
        &mut self,
        origin: Vec3,
        dir: Vec3,
        exclude: &[EntityId],
        ground: bool,
    ) -> Option<SurfaceHit> {
        let (world, geo) = self.world_and_geometry();
        let skip = with_descendants(world, exclude);
        raycast(world, geo, origin, dir, &skip, ground)
    }

    /// World-space distinct vertices of the meshes in the subtrees of
    /// `roots` (visible and active meshes only).
    pub fn subtree_vertices(&mut self, roots: &[EntityId]) -> Vec<Vec3> {
        let (world, geo) = self.world_and_geometry();
        let set = with_descendants(world, roots);
        let inactive = world.inactive_entities();
        let mut out = Vec::new();
        for id in set {
            if inactive.contains(&id) {
                continue;
            }
            let Some(source) = world
                .get::<MeshRenderer>(id)
                .filter(|m| m.visible)
                .map(|m| m.mesh.clone())
            else {
                continue;
            };
            out.extend(entity_corners(world, geo, id, &source));
        }
        out
    }

    /// The scene vertex under the cursor (viewport pixels, camera `cam`):
    /// a vertex of the mesh the cursor points at when one lies within
    /// `max_pixels`, else the nearest vertex of any mesh on screen.
    /// `exclude` (and descendants) are ignored — pass the objects being
    /// moved.
    pub fn vertex_under_cursor(
        &mut self,
        cam: &CameraDesc,
        viewport: Vec2,
        cursor: Vec2,
        exclude: &[EntityId],
        max_pixels: f32,
    ) -> Option<Vec3> {
        let (world, geo) = self.world_and_geometry();
        let skip = with_descendants(world, exclude);
        let (o, d) = screen_ray(cam, cursor, viewport);
        if let Some(SurfaceHit {
            entity: Some(id), ..
        }) = raycast(world, geo, o, d, &skip, false)
            && let Some(source) = world.get::<MeshRenderer>(id).map(|m| m.mesh.clone())
        {
            let corners = entity_corners(world, geo, id, &source);
            if let Some((p, _)) = nearest_on_screen(corners, cam, viewport, cursor, max_pixels) {
                return Some(p);
            }
        }
        let mut best: Option<(Vec3, f32)> = None;
        for (id, source) in mesh_entities(world, &skip) {
            let Some(mesh) = geo.local_mesh(&source) else {
                continue;
            };
            let m = world.compute_global_transform(id).matrix();
            if let Some((lo, hi)) = screen_rect(cam, viewport, m, &mesh)
                && (cursor.x < lo.x - max_pixels
                    || cursor.y < lo.y - max_pixels
                    || cursor.x > hi.x + max_pixels
                    || cursor.y > hi.y + max_pixels)
            {
                continue;
            }
            let corners = mesh.corners.iter().map(|v| m.transform_point3(*v));
            if let Some((p, dist)) = nearest_on_screen(corners, cam, viewport, cursor, max_pixels)
                && best.is_none_or(|(_, bd)| dist < bd)
            {
                best = Some((p, dist));
            }
        }
        best.map(|(p, _)| p)
    }

    /// The local bounding box of `id`'s own mesh (its mesh space, before
    /// the transform), or `None` without a mesh.
    pub fn own_mesh_bounds(&mut self, id: EntityId) -> Option<(Vec3, Vec3)> {
        let (world, geo) = self.world_and_geometry();
        let source = world.get::<MeshRenderer>(id).map(|m| m.mesh.clone())?;
        let mesh = geo.local_mesh(&source)?;
        (mesh.min.is_finite() && mesh.max.is_finite()).then_some((mesh.min, mesh.max))
    }

    /// World bounds of the visible, active meshes in the subtrees of
    /// `roots` (what a move drags), or `None` when they draw nothing.
    pub fn subtree_bounds(&mut self, roots: &[EntityId]) -> Option<Aabb> {
        Aabb::from_points(self.subtree_vertices(roots))
    }

    /// World bounds of every visible, active mesh except `exclude` (and
    /// their descendants) whose bounds come within `reach` of `near`: the
    /// neighbours a moved object snaps to ([`crate::snapping::snap_bounds`]).
    /// One box per mesh, nearest first, at most `max` of them; each with
    /// the object a click would select (for readouts).
    pub fn neighbour_bounds(
        &mut self,
        exclude: &[EntityId],
        near: Aabb,
        reach: f32,
        max: usize,
    ) -> Vec<(EntityId, Aabb)> {
        let mut out = self.mesh_boxes(exclude, near, reach);
        let world = self.active_world();
        for (_, id, _) in &mut out {
            *id = super::viewport::pick_target(world, *id, &[]);
        }
        out.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        out.truncate(max);
        out.into_iter().map(|(_, id, b)| (id, b)).collect()
    }

    /// World bounds of every visible, active mesh entity except `exclude`
    /// (and their descendants) that touches the box `near`, each with the
    /// mesh entity itself (what a surface ray cast reports as hit), in
    /// ascending id order.
    pub fn mesh_boxes_near(&mut self, exclude: &[EntityId], near: Aabb) -> Vec<(EntityId, Aabb)> {
        let mut out = self.mesh_boxes(exclude, near, 0.0);
        out.sort_by_key(|(_, id, _)| *id);
        out.into_iter().map(|(_, id, b)| (id, b)).collect()
    }

    /// (distance to `near`, mesh entity, world bounds) of the visible,
    /// active meshes but `exclude` within `reach` of `near`.
    fn mesh_boxes(
        &mut self,
        exclude: &[EntityId],
        near: Aabb,
        reach: f32,
    ) -> Vec<(f32, EntityId, Aabb)> {
        let (world, geo) = self.world_and_geometry();
        let skip = with_descendants(world, exclude);
        let mut out: Vec<(f32, EntityId, Aabb)> = Vec::new();
        for (id, source) in mesh_entities(world, &skip) {
            let Some(mesh) = geo.local_mesh(&source) else {
                continue;
            };
            let m = world.compute_global_transform(id).matrix();
            let corners = (0..8).map(|i| {
                m.transform_point3(Vec3::new(
                    if i & 1 == 0 { mesh.min.x } else { mesh.max.x },
                    if i & 2 == 0 { mesh.min.y } else { mesh.max.y },
                    if i & 4 == 0 { mesh.min.z } else { mesh.max.z },
                ))
            });
            let Some(b) = Aabb::from_points(corners) else {
                continue;
            };
            let d = b.distance(near);
            if d <= reach {
                out.push((d, id, b));
            }
        }
        out
    }

    /// The scene vertex nearest to `point` within `max_distance`, ignoring
    /// `exclude` and their descendants.
    pub fn nearest_scene_vertex(
        &mut self,
        point: Vec3,
        exclude: &[EntityId],
        max_distance: f32,
    ) -> Option<Vec3> {
        let (world, geo) = self.world_and_geometry();
        let skip = with_descendants(world, exclude);
        let mut all = Vec::new();
        for (id, source) in mesh_entities(world, &skip) {
            all.extend(entity_corners(world, geo, id, &source));
        }
        nearest_point(all, point, max_distance)
    }

    /// The points that stand for a selection when snapping: its mesh
    /// vertices, or the objects' origins when it has no mesh.
    fn snap_points(&mut self, roots: &[EntityId]) -> Vec<Vec3> {
        let pts = self.subtree_vertices(roots);
        if !pts.is_empty() {
            return pts;
        }
        let world = self.active_world();
        roots
            .iter()
            .map(|r| world.compute_global_transform(*r).translation())
            .collect()
    }

    /// Moves the objects `ids` so that one of their vertices lands exactly
    /// on a scene vertex, as one undo step. The moved vertex is the
    /// selection's vertex nearest to `source` (nearest to `target` when
    /// omitted); it lands on the scene vertex nearest to `target` within
    /// `max_distance` (vertices of the moved objects never count).
    pub fn snap_vertex(
        &mut self,
        ids: &[EntityId],
        target: Vec3,
        source: Option<Vec3>,
        max_distance: f32,
    ) -> EditorResult<VertexSnap> {
        if !target.is_finite() || source.is_some_and(|s| !s.is_finite()) {
            return Err(invalid("snap points must be finite"));
        }
        if !(max_distance.is_finite() && max_distance > 0.0) {
            return Err(invalid("max_distance must be a positive number"));
        }
        let roots = self.checked_roots(ids)?;
        let target_vertex = self
            .nearest_scene_vertex(target, &roots, max_distance)
            .ok_or_else(|| invalid(format!("no scene vertex within {max_distance} of {target}")))?;
        let points = self.snap_points(&roots);
        let source_vertex = nearest_point(points, source.unwrap_or(target), f32::INFINITY)
            .ok_or_else(|| invalid("the selection has nothing to snap"))?;
        let offset = target_vertex - source_vertex;
        let label = format!("Vertex snap {}", self.selection_label(&roots));
        self.edit(&label, |w, _| {
            move_rigid(w, &roots, Vec3::ZERO, offset, Quat::IDENTITY);
            Ok(())
        })?;
        Ok(VertexSnap {
            source: source_vertex,
            target: target_vertex,
            offset,
        })
    }

    /// Places the objects `ids` on the surface the ray hits (meshes of
    /// other objects, else the ground plane), resting their lowest point on
    /// it and, with `align`, turning them so their up axis follows the
    /// surface normal. The objects move rigidly around the first one's
    /// origin. One undo step. Returns the hit.
    pub fn place_on_surface(
        &mut self,
        ids: &[EntityId],
        origin: Vec3,
        dir: Vec3,
        align: bool,
    ) -> EditorResult<SurfaceHit> {
        if !origin.is_finite() || !dir.is_finite() || dir.length_squared() < 1e-12 {
            return Err(invalid(
                "origin and direction must be finite (direction non-zero)",
            ));
        }
        let roots = self.checked_roots(ids)?;
        let hit = self
            .raycast_surface(origin, dir, &roots, true)
            .ok_or_else(|| invalid("the ray hits no surface"))?;
        let world = self.active_world();
        let pivot = world.compute_global_transform(roots[0]).translation();
        let pivot_rot = orientation(world, Some(roots[0]));
        let points: Vec<Vec3> = self
            .subtree_vertices(&roots)
            .into_iter()
            .map(|p| p - pivot)
            .collect();
        let (pos, rot) = surface_placement(hit.point, hit.normal, pivot_rot, align, &points);
        let turn = (rot * pivot_rot.inverse()).normalize();
        let label = format!("Place {} on surface", self.selection_label(&roots));
        self.edit(&label, |w, _| {
            move_rigid(w, &roots, pivot, pos, turn);
            Ok(())
        })?;
        Ok(hit)
    }

    /// Duplicates the objects `ids` `count` times, each copy shifted by
    /// `offset` (world space) from the previous one, as one undo step:
    /// "duplicate with offset" is `count = 1`. Copies get numbered names.
    /// Returns the copies, grouped by copy (all objects of the first copy,
    /// then the second...).
    pub fn duplicate_array(
        &mut self,
        ids: &[EntityId],
        count: usize,
        offset: Vec3,
    ) -> EditorResult<Vec<EntityId>> {
        if !(1..=MAX_ARRAY_COPIES).contains(&count) {
            return Err(invalid(format!("count must be 1..={MAX_ARRAY_COPIES}")));
        }
        if !offset.is_finite() || offset.abs().max_element() > MAX_ARRAY_OFFSET {
            return Err(invalid(format!(
                "offset must be finite and within ±{MAX_ARRAY_OFFSET}"
            )));
        }
        let roots = self.checked_roots(ids)?;
        let total = roots.len() * count;
        if total > MAX_ARRAY_COPIES {
            return Err(invalid(format!(
                "{total} copies requested; at most {MAX_ARRAY_COPIES} per array duplicate"
            )));
        }
        let world = self.active_world();
        let per_copy: usize = roots.iter().map(|r| 1 + world.descendants(*r).len()).sum();
        let entities = per_copy.saturating_mul(count);
        if entities > MAX_ARRAY_ENTITIES {
            return Err(invalid(format!(
                "the array would create {entities} entities (with children); at most {MAX_ARRAY_ENTITIES}"
            )));
        }
        let label = if count == 1 {
            format!("Duplicate {} with offset", self.selection_label(&roots))
        } else {
            format!("Array duplicate {} ×{count}", self.selection_label(&roots))
        };
        self.edit(&label, |w, _| {
            let mut out = Vec::with_capacity(total);
            for shift in array_offsets(count, offset) {
                for &id in &roots {
                    let copy = w.duplicate(id).map_err(|e| invalid(e.to_string()))?;
                    let name = w.name(id);
                    if !name.is_empty() {
                        let new_name = unique_copy_name(w, &name);
                        w.insert(copy, Name(new_name))
                            .map_err(|e| invalid(e.to_string()))?;
                    }
                    // The copy has the original's parent, whose transform is
                    // unchanged: its local translation moves by the shift.
                    shift_local(w, copy, shift);
                    out.push(copy);
                }
            }
            w.update_global_transforms();
            Ok(out)
        })
    }

    /// Validated top-level objects of `ids` in the active world.
    pub(crate) fn checked_roots(&self, ids: &[EntityId]) -> EditorResult<Vec<EntityId>> {
        let world = self.active_world();
        if let Some(missing) = ids.iter().find(|id| !world.contains(**id)) {
            return Err(invalid(format!("entity {missing} does not exist")));
        }
        let roots = top_level(world, ids);
        if roots.is_empty() {
            return Err(invalid("no entities given"));
        }
        Ok(roots)
    }

    pub(crate) fn selection_label(&self, roots: &[EntityId]) -> String {
        match roots {
            [one] => self.active_world().name(*one),
            _ => format!("{} objects", roots.len()),
        }
    }
}

/// Moves `id` by `shift` (world space) without touching its rotation or
/// scale. The caller updates global transforms.
fn shift_local(w: &mut World, id: EntityId, shift: Vec3) {
    let Some(mut t) = w.get::<Transform>(id).map(|t| *t) else {
        return;
    };
    let global = w.compute_global_transform(id).translation();
    let target = global + shift;
    t.translation = match w.parent(id) {
        Some(p) => w
            .compute_global_transform(p)
            .0
            .inverse()
            .transform_point3(target),
        None => target,
    };
    if t.translation.is_finite() {
        let _ = w.insert(id, t);
    }
}

/// Moves `roots` rigidly: their pivot `pivot_start` goes to `pivot_end`
/// while the group turns by `turn` (world space). Scales are kept, and the
/// rotation is turned on the local rotation (see
/// [`turned_local_rotation`]) so mirrored objects and children of
/// non-uniformly scaled parents keep their orientation; without a turn
/// only translations change.
pub(crate) fn move_rigid(
    w: &mut World,
    roots: &[EntityId],
    pivot_start: Vec3,
    pivot_end: Vec3,
    turn: Quat,
) {
    let plans: Vec<(EntityId, Transform)> = roots
        .iter()
        .filter_map(|&id| {
            let mut t = w.get::<Transform>(id).map(|t| *t).unwrap_or_default();
            let pos = w.compute_global_transform(id).translation();
            let target = pivot_end + turn * (pos - pivot_start);
            let parent = w.parent(id).map(|p| w.compute_global_transform(p).0);
            let parent_rot = orientation(w, w.parent(id));
            t.translation = match parent {
                Some(p) => p.inverse().transform_point3(target),
                None => target,
            };
            t.rotation = turned_local_rotation(t.rotation, parent_rot, turn);
            (t.translation.is_finite() && t.rotation.is_finite()).then_some((id, t))
        })
        .collect();
    for (id, t) in plans {
        let _ = w.insert(id, t);
    }
    w.update_global_transforms();
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::Primitive;
    use ember_runtime::core::assets::FsAssetSource;

    #[test]
    fn corners_are_deduplicated_far_from_the_origin() {
        // Two distinct corners 1 m apart, 30 km out (past where an i32 of
        // value * 1e5 saturates), each listed twice.
        let a = Vec3::new(30_000.0, 0.0, 0.0);
        let b = Vec3::new(30_001.0, 0.0, 0.0);
        let c = Vec3::new(30_000.0, 1.0, -0.0);
        let mesh = LocalMesh::new(vec![a, b, c, a, b], vec![[0, 1, 2], [3, 4, 2]]).unwrap();
        assert_eq!(mesh.corners.len(), 3);
        let signed = LocalMesh::new(
            vec![Vec3::ZERO, Vec3::new(-0.0, 0.0, 0.0), Vec3::X],
            vec![[0, 1, 2]],
        )
        .unwrap();
        assert_eq!(signed.corners.len(), 2, "-0 and +0 are one corner");
    }

    #[test]
    fn the_mesh_cache_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(dir.path()));
        let mut geo = LevelGeometry::new(assets);
        for i in 0..MAX_CACHED_MESHES * 2 + 3 {
            let source = MeshSource::Gltf {
                path: format!("models/missing_{i}.glb"),
                node: 0,
            };
            assert!(geo.local_mesh(&source).is_none());
            assert!(geo.meshes.len() <= MAX_CACHED_MESHES);
        }
        assert!(
            geo.local_mesh(&MeshSource::Primitive(Primitive::Cube))
                .is_some()
        );
    }
}
