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

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::SystemTime;

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Mat4, Quat, Vec2, Vec3};
use ember_runtime::core::{EntityId, MeshRenderer, MeshSource, Name, Transform, World};
use ember_runtime::physics::MeshProvider;
use ember_runtime::physics_meshes::AssetMeshProvider;
use ember_runtime::renderer::CameraDesc;
use serde::Serialize;

use super::{EditorCore, EditorResult, invalid, unique_copy_name};
use crate::camera::{screen_ray, world_to_screen};
use crate::snapping::{
    array_offsets, nearest_on_screen, nearest_point, ray_triangle, rigid_follow, surface_placement,
};

/// Most copies one array duplicate may make (per selected object).
pub const MAX_ARRAY_COPIES: usize = 1000;
/// Largest array offset component, in metres.
pub const MAX_ARRAY_OFFSET: f32 = 100_000.0;
/// How far a ray cast reaches when it hits nothing but the ground plane.
const MAX_GROUND_DISTANCE: f32 = 10_000.0;

/// A mesh in its own space, prepared for ray casts and vertex snapping.
#[derive(Debug)]
struct LocalMesh {
    vertices: Vec<Vec3>,
    triangles: Vec<[u32; 3]>,
    /// Distinct vertex positions (a cube has 24 vertices but 8 corners).
    corners: Vec<Vec3>,
    min: Vec3,
    max: Vec3,
}

impl LocalMesh {
    fn new(vertices: Vec<Vec3>, triangles: Vec<[u32; 3]>) -> Option<Self> {
        let count = u32::try_from(vertices.len()).ok()?;
        let triangles: Vec<[u32; 3]> = triangles
            .into_iter()
            .filter(|t| t.iter().all(|i| *i < count))
            .collect();
        let vertices: Vec<Vec3> = vertices.into_iter().map(sanitize).collect();
        let (min, max) = vertices.iter().fold(
            (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(lo, hi), v| (lo.min(*v), hi.max(*v)),
        );
        if !min.is_finite() || !max.is_finite() {
            return None;
        }
        // Positions equal to 1e-5 m are the same corner.
        let mut seen = BTreeSet::new();
        let corners = vertices
            .iter()
            .copied()
            .filter(|v| seen.insert((v * 1e5).round().as_ivec3().to_array()))
            .collect();
        Some(Self {
            vertices,
            triangles,
            corners,
            min,
            max,
        })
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
    /// Modification times of the model files the cache read.
    stamps: HashMap<String, Option<SystemTime>>,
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
            stamps: HashMap::new(),
        }
    }

    fn mesh(&mut self, source: &MeshSource) -> Option<Arc<LocalMesh>> {
        if let Some(m) = self.meshes.get(source) {
            return m.clone();
        }
        if let MeshSource::Gltf { path, .. } = source
            && !self.stamps.contains_key(path)
        {
            self.stamps.insert(path.clone(), self.assets.modified(path));
        }
        let mesh =
            self.provider.mesh(source).ok().and_then(|g| {
                LocalMesh::new(g.vertices.clone(), g.triangles.clone()).map(Arc::new)
            });
        self.meshes.insert(source.clone(), mesh.clone());
        mesh
    }

    /// Forgets everything when a model file the cache read has changed.
    pub(crate) fn refresh(&mut self) {
        let changed = self
            .stamps
            .iter()
            .any(|(path, stamp)| self.assets.modified(path) != *stamp);
        if changed {
            self.provider.clear();
            self.meshes.clear();
            self.stamps.clear();
        }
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
        let Some(mesh) = geo.mesh(&source) else {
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
        for t in &mesh.triangles {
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
    let Some(mesh) = geo.mesh(source) else {
        return Vec::new();
    };
    let m = world.compute_global_transform(id).matrix();
    mesh.corners
        .iter()
        .map(|v| m.transform_point3(*v))
        .collect()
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
            let Some(mesh) = geo.mesh(&source) else {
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
        let pivot = self
            .active_world()
            .compute_global_transform(roots[0])
            .to_transform();
        let points: Vec<Vec3> = self
            .subtree_vertices(&roots)
            .into_iter()
            .map(|p| p - pivot.translation)
            .collect();
        let (pos, rot) = surface_placement(hit.point, hit.normal, pivot.rotation, align, &points);
        let turn = (rot * pivot.rotation.inverse()).normalize();
        let label = format!("Place {} on surface", self.selection_label(&roots));
        self.edit(&label, |w, _| {
            move_rigid(w, &roots, pivot.translation, pos, turn);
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
                    move_rigid(w, &[copy], Vec3::ZERO, shift, Quat::IDENTITY);
                    out.push(copy);
                }
            }
            Ok(out)
        })
    }

    /// Validated top-level objects of `ids` in the active world.
    fn checked_roots(&self, ids: &[EntityId]) -> EditorResult<Vec<EntityId>> {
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

    fn selection_label(&self, roots: &[EntityId]) -> String {
        match roots {
            [one] => self.active_world().name(*one),
            _ => format!("{} objects", roots.len()),
        }
    }
}

/// Moves `roots` rigidly: their pivot `pivot_start` goes to `pivot_end`
/// while the group turns by `turn` (world space). Scales are kept.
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
            let local = w.get::<Transform>(id).map(|t| *t).unwrap_or_default();
            let g = w.compute_global_transform(id).to_transform();
            let (pos, rot) = rigid_follow(g.translation, g.rotation, pivot_start, pivot_end, turn);
            let parent = w.parent(id).map(|p| w.compute_global_transform(p).0);
            let mut t = local;
            match parent {
                Some(p) => {
                    t.translation = p.inverse().transform_point3(pos);
                    let parent_rot = Transform::from_affine(&p).rotation;
                    t.rotation = (parent_rot.inverse() * rot).normalize();
                }
                None => {
                    t.translation = pos;
                    t.rotation = rot;
                }
            }
            (t.translation.is_finite() && t.rotation.is_finite()).then_some((id, t))
        })
        .collect();
    for (id, t) in plans {
        let _ = w.insert(id, t);
    }
    w.update_global_transforms();
}
