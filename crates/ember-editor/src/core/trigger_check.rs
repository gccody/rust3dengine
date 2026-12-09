//! Finds triggers that can never fire, and says why before anyone presses Play.
//!
//! "The ball is on the lava and nothing happens" has two real causes, both measured on the
//! tutorial's level (a floor whose top is at 1 cm and a lava trigger with the Hazard
//! template, the player walking into it):
//!
//! * **The trigger lies within the character's skin of the floor.** A character
//!   controller keeps a small gap (its `offset`, 2 cm by default) between itself and what
//!   it stands on, so a character walking on the floor floats 2 cm above the floor's top.
//!   A lava slab whose top is level with the floor, sunk into it, or up to 2 cm above it
//!   is never touched by a walking character (measured: 1.9 cm above never, 2.1 cm above
//!   barely). A slab that sticks out further fires: the tutorial's 10 cm slab (9 cm above
//!   the floor) hurts a capsule when its centre is 0.23 m before the slab's edge, a
//!   rolling ball at 0.26 m, and a 40 cm slab at 0.45 m — thin costs about 0.2 m of
//!   travel, a few hundredths of a second. A dynamic ball rests on the floor itself and
//!   touches even a flush slab; characters do not. A thin slab is therefore not the
//!   problem; a flush one is.
//! * **Nothing carries the tag the trigger's script waits for.** The Hazard and
//!   Collectible templates react only to entities tagged `player` (`target_tag`). A
//!   player made from a Physics Sphere carries no tag, so it rolls over the lava and
//!   through the coins without anything happening and without an error.
//!
//! Both are silent at run time, so the editor reports them, together with the triggers
//! that cannot fire for anyone: scaled flat to nothing, on no collision layer, or buried
//! deep inside a solid. The inspector shows the problem in red under the collider (with
//! the one-click [`reach_up`] fix for the skin case), play mode logs every problem when it
//! starts, and RPC clients read them through `triggers.check`. Templates that need the tag
//! add it when they are attached (`EditorCore::attach_script`), and the Hazard and
//! Collectible templates print a hint when an untagged entity touches them.
//!
//! The geometric checks run on the edited world (no physics world exists outside play
//! mode), on world-space bounding boxes, which are exact for the axis-aligned boxes
//! floors and pads are made of and conservative for everything else. A floor made of a
//! mesh collider (a triangle mesh, convex hull or heightfield: an imported level) is
//! measured with vertical rays over the trigger's footprint instead, and the lowest
//! point found counts, so an uneven floor is only blamed where even its lowest point
//! hides the trigger. A floor must cover
//! the trigger's whole footprint (a pit under a narrow bridge is reached from the side,
//! and a floor of several tiles is not judged). A collider belongs
//! to the nearest rigid body among its entity and its ancestors (as in physics), so only
//! colliders of fixed bodies, or of none, count as floors.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Mat4, Quat, Vec3};
use ember_runtime::core::{
    BodyType, CharacterController, Collider, ColliderShape, EntityId, FieldValue, MeshCollider,
    MeshColliderShape, RigidBody, Script, World,
};
use ember_runtime::physics::{MeshGeometry, MeshProvider, collider_geometry, convex_hull_mesh};
use serde_json::{Value as Json, json};

use super::{EditorCore, EditorResult, find_lint, invalid};
use crate::snapping::ray_triangle;

/// How high above the floor [`reach_up`] makes a trigger reach by default (m): well
/// above a character controller's skin, low enough to still match what people see.
pub const DEFAULT_REACH: f32 = 0.25;

/// A trigger counts as buried only when it is inside a solid by more than this on every
/// face (m): contacts push a little into solids, so a trigger the size of a solid block
/// (or flush with one of its faces) is still touched.
pub const CONTACT_MARGIN: f32 = 0.02;

/// A character controller's default skin (`CharacterController::default().offset`).
const DEFAULT_SKIN: f32 = 0.02;

/// Slack on the skin for rounding (m): a trigger whose top is the skin's height above
/// the floor (2 cm by default) is not touched; 1 mm higher it is.
const SKIN_SLACK: f32 = 0.0005;

/// A solid top more than this above a trigger's top is not the floor it lies on (a kill
/// zone far below the level is not "under the floor").
const SUNK_LIMIT: f32 = 0.25;

/// How far a trigger may stick out past the side of the floor it lies on and still count
/// as lying on it (m).
const COVER_SLACK: f32 = 0.01;

/// Below this world-space size on an axis (m) a collider has no volume to overlap.
const NO_SIZE: f32 = 1e-3;

/// A floor's top may be this far below a trigger's bottom and still be the floor it lies
/// on (m).
const FLOOR_BELOW: f32 = 0.05;

/// Vertical rays per side of a trigger's footprint measuring a mesh floor (a grid of
/// `MESH_SAMPLES²`).
const MESH_SAMPLES: usize = 5;

/// Most heightfield cells one footprint is measured against; a trigger covering more
/// (a kill zone under a whole terrain) is not judged against the terrain.
const MAX_FOOTPRINT_CELLS: usize = 1 << 16;

/// What is wrong with a trigger.
#[derive(Clone, Debug, PartialEq)]
pub enum TriggerProblemKind {
    /// Scaled to nothing on an axis: nothing can overlap it.
    NoSize,
    /// On no collision layer, or colliding with none: it never reports an overlap.
    NoLayers,
    /// Deep inside a solid, static collider (`under`): nothing can get into it.
    Buried {
        /// The solid it is buried in.
        under: EntityId,
    },
    /// Its top is within a character controller's skin of the floor it lies on (or
    /// below the floor's top): a character walking on that floor never touches it.
    UnderFeet {
        /// The solid it lies on (or is sunk into).
        floor: EntityId,
        /// Height of the trigger's top above the floor's top (m; negative when sunk).
        reach: f32,
        /// World-space height of the floor's top.
        surface: f32,
        /// The character skin it was compared with (m).
        skin: f32,
    },
    /// Its script reacts only to entities carrying `tag`, and nothing does.
    NoTarget {
        /// The tag nobody carries.
        tag: String,
    },
}

/// A trigger that can never fire (for anyone, or for a walking character).
#[derive(Clone, Debug, PartialEq)]
pub struct TriggerProblem {
    /// The trigger's entity.
    pub entity: EntityId,
    /// What is wrong.
    pub kind: TriggerProblemKind,
}

/// Centimetres for a message.
fn cm(m: f32) -> String {
    format!("{:.0}", (m * 100.0).abs())
}

impl TriggerProblem {
    /// `true` when the trigger never fires: every problem reported is one (a trigger
    /// under the feet never fires for a character walking on the floor).
    pub fn never_fires(&self) -> bool {
        true
    }

    /// `true` when [`reach_up`] can fix it.
    pub fn fixable(&self) -> bool {
        matches!(self.kind, TriggerProblemKind::UnderFeet { .. })
    }

    /// A sentence for the inspector and the console, naming entities from `world`.
    pub fn message(&self, world: &World) -> String {
        match &self.kind {
            TriggerProblemKind::NoSize => {
                "This trigger has no size on one axis (a scale of 0?): nothing can ever touch it."
                    .to_string()
            }
            TriggerProblemKind::NoLayers => "This trigger is on no collision layer or collides \
                 with none (Layers): it never reports anything."
                .to_string(),
            TriggerProblemKind::Buried { under } => format!(
                "This trigger is buried inside `{}`: nothing can get into a solid collider, so \
                 nothing ever touches it. Raise it above the surface.",
                world.name(*under)
            ),
            TriggerProblemKind::UnderFeet {
                floor, reach, skin, ..
            } => {
                let floor = world.name(*floor);
                let place = if reach.abs() < 0.005 {
                    format!("level with the top of `{floor}`")
                } else if *reach < 0.0 {
                    format!("{} cm below the top of `{floor}`", cm(*reach))
                } else {
                    format!("only {} cm above the top of `{floor}`", cm(*reach))
                };
                format!(
                    "This trigger never fires for a character standing on the floor: its top is \
                     {place}, and a character controller keeps {} cm above what it stands on, \
                     so a character walking on `{floor}` never touches it. Make it reach up: the \
                     invisible trigger then sticks out {} cm and the mesh keeps its look.",
                    cm(*skin),
                    cm(DEFAULT_REACH)
                )
            }
            TriggerProblemKind::NoTarget { tag } => format!(
                "Its script reacts only to entities tagged \"{tag}\", and nothing in the scene \
                 or the project's prefabs has that tag, so touching it does nothing. Select the \
                 player and type {tag} into + add tag in the inspector header."
            ),
        }
    }

    /// JSON form for RPC clients.
    pub fn to_json(&self, world: &World) -> Json {
        let kind = match self.kind {
            TriggerProblemKind::NoSize => "no_size",
            TriggerProblemKind::NoLayers => "no_layers",
            TriggerProblemKind::Buried { .. } => "buried",
            TriggerProblemKind::UnderFeet { .. } => "under_feet",
            TriggerProblemKind::NoTarget { .. } => "no_target",
        };
        json!({
            "id": self.entity.0,
            "name": world.name(self.entity),
            "kind": kind,
            "never_fires": self.never_fires(),
            "fixable": self.fixable(),
            "message": self.message(world),
        })
    }
}

/// A collider's world-space bounding box.
#[derive(Clone, Copy, Debug)]
struct Bounds {
    min: Vec3,
    max: Vec3,
    /// `true` when the box is exactly the collider (an axis-aligned box shape).
    exact: bool,
}

/// The local box a shape fits in (half extents).
fn shape_half_extents(shape: &ColliderShape) -> Vec3 {
    match *shape {
        ColliderShape::Box { half_extents } => half_extents,
        ColliderShape::Sphere { radius } => Vec3::splat(radius),
        ColliderShape::Capsule {
            half_height,
            radius,
        } => Vec3::new(radius, half_height + radius, radius),
        ColliderShape::Cylinder {
            half_height,
            radius,
        } => Vec3::new(radius, half_height, radius),
    }
}

/// The world-space bounds of `id`'s collider (`None` without one, for mesh colliders,
/// whose shape is the mesh, and for non-finite transforms).
fn collider_bounds(world: &World, id: EntityId) -> Option<Bounds> {
    if world.has::<MeshCollider>(id) {
        return None;
    }
    let col = world.get::<Collider>(id).map(|c| *c)?;
    let half = shape_half_extents(&col.shape).abs();
    let m = world.live_global_transform(id).matrix()
        * Mat4::from_rotation_translation(col.rotation, col.offset);
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for i in 0..8 {
        let corner = Vec3::new(
            if i & 1 == 0 { -half.x } else { half.x },
            if i & 2 == 0 { -half.y } else { half.y },
            if i & 4 == 0 { -half.z } else { half.z },
        );
        let p = m.transform_point3(corner);
        min = min.min(p);
        max = max.max(p);
    }
    if !min.is_finite() || !max.is_finite() {
        return None;
    }
    // The bounds are the box itself when the box's volume fills them.
    let exact = matches!(col.shape, ColliderShape::Box { .. }) && {
        let world_size = Vec3::new(
            m.x_axis.truncate().length(),
            m.y_axis.truncate().length(),
            m.z_axis.truncate().length(),
        ) * half
            * 2.0;
        let filled = world_size.x * world_size.y * world_size.z;
        let size = max - min;
        let volume = size.x * size.y * size.z;
        volume > 0.0 && (filled / volume) > 0.99
    };
    Some(Bounds { min, max, exact })
}

/// The rigid body a collider on `id` belongs to: the nearest one among `id` and its
/// ancestors, as in physics (`None`: a static collider of its own).
fn owning_body(world: &World, id: EntityId) -> Option<EntityId> {
    let mut cursor = Some(id);
    let mut guard = 0;
    while let Some(c) = cursor {
        if world.has::<RigidBody>(c) {
            return Some(c);
        }
        guard += 1;
        if guard > 1024 {
            return None;
        }
        cursor = world.parent(c);
    }
    None
}

/// `true` for colliders nothing moves: their body is fixed, or they have none.
fn is_static(world: &World, id: EntityId) -> bool {
    owning_body(world, id)
        .and_then(|b| world.get::<RigidBody>(b).map(|r| r.body_type))
        .is_none_or(|t| t == BodyType::Fixed)
}

/// The solid, static colliders of the active hierarchy with their bounds.
fn solids(world: &World, inactive: &ember_core::IdSet) -> Vec<(EntityId, Bounds)> {
    world
        .entities()
        .into_iter()
        .filter(|id| !inactive.contains(id) && is_static(world, *id))
        .filter(|id| world.get::<Collider>(*id).is_some_and(|c| !c.is_sensor))
        .filter_map(|id| collider_bounds(world, id).map(|b| (id, b)))
        .collect()
}

/// The skin of the world's character controllers: the largest `offset` of an active one
/// (the default when there is none yet: the player may be added later).
fn character_skin(world: &World, inactive: &ember_core::IdSet) -> f32 {
    world
        .entities()
        .into_iter()
        .filter(|id| !inactive.contains(id))
        .filter_map(|id| world.get::<CharacterController>(id).map(|c| c.offset))
        .filter(|o| o.is_finite() && *o > 0.0)
        .reduce(f32::max)
        .unwrap_or(DEFAULT_SKIN)
}

/// The geometry of a mesh collider, in its own space. Shapes stored in the scene are
/// shared, not copied: the inspector checks the selected trigger every frame.
enum MeshShape {
    /// A triangle mesh or convex hull (its outline) of a mesh asset, unscaled.
    Mesh(Arc<MeshGeometry>),
    /// A triangle list stored in the scene.
    List {
        vertices: Arc<[Vec3]>,
        triangles: Arc<[[u32; 3]]>,
    },
    /// The convex hull of points stored in the scene (built only when the points come
    /// near a trigger).
    Points(Arc<[Vec3]>),
    /// A heightfield grid (validated: `rows * cols` finite heights, at least 2 × 2).
    Grid {
        rows: u32,
        cols: u32,
        heights: Arc<[f32]>,
        size: Vec3,
    },
}

impl MeshShape {
    /// The geometry of `shape` (`None` when it cannot be loaded or is invalid: the
    /// physics makes no collider of it either).
    fn of(shape: &MeshColliderShape, meshes: Option<&dyn MeshProvider>) -> Option<Self> {
        match shape {
            MeshColliderShape::Heightfield {
                rows,
                cols,
                heights,
                size,
            } => (*rows >= 2
                && *cols >= 2
                && heights.len() == (*rows as usize) * (*cols as usize)
                && heights.iter().all(|h| h.is_finite())
                && size.is_finite()
                && size.x > 0.0
                && size.z > 0.0)
                .then(|| Self::Grid {
                    rows: *rows,
                    cols: *cols,
                    heights: heights.clone(),
                    size: *size,
                }),
            MeshColliderShape::TriangleList {
                vertices,
                triangles,
            } => shape.validate().is_ok().then(|| Self::List {
                vertices: vertices.clone(),
                triangles: triangles.clone(),
            }),
            MeshColliderShape::ConvexPoints { points } => shape
                .validate()
                .is_ok()
                .then(|| Self::Points(points.clone())),
            // Asset meshes come from the provider; without one they are skipped.
            shape => match collider_geometry(shape, meshes)? {
                Ok((geometry, _)) => Some(Self::Mesh(geometry)),
                Err(_) => None,
            },
        }
    }

    /// Calls `f` with every triangle whose box overlaps `min..max` (local space).
    fn triangles_in(&self, min: Vec3, max: Vec3, mut f: impl FnMut([Vec3; 3])) {
        let overlaps = |lo: Vec3, hi: Vec3| lo.cmple(max).all() && hi.cmpge(min).all();
        let mut indexed = |vertices: &[Vec3], triangles: &[[u32; 3]]| {
            for tri in triangles {
                let (Some(&a), Some(&b), Some(&c)) = (
                    vertices.get(tri[0] as usize),
                    vertices.get(tri[1] as usize),
                    vertices.get(tri[2] as usize),
                ) else {
                    continue;
                };
                if overlaps(a.min(b).min(c), a.max(b).max(c)) {
                    f([a, b, c]);
                }
            }
        };
        match self {
            Self::Mesh(g) => indexed(&g.vertices, &g.triangles),
            Self::List {
                vertices,
                triangles,
            } => indexed(vertices, triangles),
            Self::Points(points) => {
                let (lo, hi) = points.iter().fold(
                    (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                    |(lo, hi), p| (lo.min(*p), hi.max(*p)),
                );
                if overlaps(lo, hi)
                    && let Some(hull) = convex_hull_mesh(points)
                {
                    indexed(&hull.vertices, &hull.triangles);
                }
            }
            Self::Grid {
                rows,
                cols,
                heights,
                size,
            } => {
                // Rows run along Z and columns along X, centred on the entity, as in
                // the physics (and the navigation bake's triangulation of the cells).
                let (rows, cols) = (*rows as usize, *cols as usize);
                let step_x = size.x / (cols - 1) as f32;
                let step_z = size.z / (rows - 1) as f32;
                if max.x < -size.x * 0.5
                    || min.x > size.x * 0.5
                    || max.z < -size.z * 0.5
                    || min.z > size.z * 0.5
                {
                    return;
                }
                let cell = |v: f32, half: f32, step: f32, n: usize| {
                    (((v + half) / step).floor().max(0.0) as usize).min(n - 2)
                };
                let (k0, k1) = (
                    cell(min.x, size.x * 0.5, step_x, cols),
                    cell(max.x, size.x * 0.5, step_x, cols),
                );
                let (r0, r1) = (
                    cell(min.z, size.z * 0.5, step_z, rows),
                    cell(max.z, size.z * 0.5, step_z, rows),
                );
                if (k1 + 1 - k0) * (r1 + 1 - r0) > MAX_FOOTPRINT_CELLS {
                    return;
                }
                let at = |r: usize, k: usize| {
                    Vec3::new(
                        k as f32 * step_x - size.x * 0.5,
                        heights[r * cols + k] * size.y,
                        r as f32 * step_z - size.z * 0.5,
                    )
                };
                for r in r0..=r1 {
                    for k in k0..=k1 {
                        let (a, b, c, d) = (at(r, k), at(r + 1, k), at(r + 1, k + 1), at(r, k + 1));
                        for [p, q, t] in [[a, b, c], [a, c, d]] {
                            if overlaps(p.min(q).min(t), p.max(q).max(t)) {
                                f([p, q, t]);
                            }
                        }
                    }
                }
            }
        }
    }
}

/// A solid, static mesh collider, measured with rays (its bounding box says nothing
/// about where its surface is).
struct MeshSolid {
    id: EntityId,
    shape: MeshShape,
    /// World to collider space (scaled as the physics scales it).
    to_local: Mat4,
}

impl MeshSolid {
    /// The lowest height of this solid's top over the footprint of `b`, between a little
    /// below `b`'s bottom and [`SUNK_LIMIT`] above its top. `None` when some part of the
    /// footprint has no surface in that range (the floor does not cover it).
    fn surface_under(&self, b: &Bounds) -> Option<f32> {
        let top = b.max.y + SUNK_LIMIT;
        let bottom = b.min.y - FLOOR_BELOW;
        let column = [
            Vec3::new(b.min.x, bottom, b.min.z),
            Vec3::new(b.max.x, top, b.max.z),
        ];
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for i in 0..8 {
            let corner = Vec3::new(
                column[i & 1].x,
                column[(i >> 1) & 1].y,
                column[(i >> 2) & 1].z,
            );
            let p = self.to_local.transform_point3(corner);
            lo = lo.min(p);
            hi = hi.max(p);
        }
        if !lo.is_finite() || !hi.is_finite() {
            return None;
        }
        let mut near = Vec::new();
        self.shape.triangles_in(lo, hi, |t| near.push(t));
        if near.is_empty() {
            return None;
        }
        // A world ray maps to a collider-space ray with the same parameter (the map is
        // affine), so `t` stays in world metres along the unit, downward ray.
        let down = self.to_local.transform_vector3(Vec3::NEG_Y);
        let along = |lo: f32, hi: f32, i: usize| {
            let (lo, hi) = (lo + COVER_SLACK, hi - COVER_SLACK);
            if hi <= lo {
                (lo + hi) * 0.5
            } else {
                lo + (hi - lo) * i as f32 / (MESH_SAMPLES - 1) as f32
            }
        };
        let mut lowest = f32::INFINITY;
        for i in 0..MESH_SAMPLES {
            for j in 0..MESH_SAMPLES {
                let from = Vec3::new(along(b.min.x, b.max.x, i), top, along(b.min.z, b.max.z, j));
                let o = self.to_local.transform_point3(from);
                let first = near
                    .iter()
                    .filter_map(|[p, q, r]| ray_triangle(o, down, *p, *q, *r).map(|(t, _)| t))
                    .filter(|t| *t <= top - bottom)
                    .reduce(f32::min)?;
                lowest = lowest.min(top - first);
            }
        }
        lowest.is_finite().then_some(lowest)
    }
}

/// The solid, static mesh colliders of the active hierarchy (asset meshes come from
/// `meshes`; without it only shapes stored in the scene are measured).
fn mesh_solids(
    world: &World,
    inactive: &ember_core::IdSet,
    meshes: Option<&dyn MeshProvider>,
) -> Vec<MeshSolid> {
    world
        .entities()
        .into_iter()
        .filter(|id| !inactive.contains(id) && is_static(world, *id))
        .filter_map(|id| {
            let shape = world.get::<MeshCollider>(id).map(|m| m.shape.clone())?;
            // The collider (or its default) provides the pose and the sensor flag.
            let col = world.get::<Collider>(id).map(|c| *c).unwrap_or_default();
            if col.is_sensor {
                return None;
            }
            let (scale, rotation, translation) = world
                .live_global_transform(id)
                .matrix()
                .to_scale_rotation_translation();
            // As the physics places mesh shapes: scaled by the absolute world scale,
            // then the collider's own rotation and (scaled) offset.
            let s = scale.abs();
            if !(s.is_finite() && rotation.is_finite() && translation.is_finite())
                || s.min_element() < 1e-6
            {
                return None;
            }
            let rot = if col.rotation.is_finite() && col.rotation.length() > 0.5 {
                col.rotation.normalize()
            } else {
                Quat::IDENTITY
            };
            let to_world = Mat4::from_translation(translation + rotation * (s * col.offset))
                * Mat4::from_quat(rotation * rot)
                * Mat4::from_scale(s);
            let to_local = to_world.inverse();
            if !to_local.is_finite() {
                return None;
            }
            Some(MeshSolid {
                id,
                shape: MeshShape::of(&shape, meshes)?,
                to_local,
            })
        })
        .collect()
}

/// What the geometric checks need, gathered once per world.
struct Surroundings {
    inactive: ember_core::IdSet,
    solids: Vec<(EntityId, Bounds)>,
    meshes: Vec<MeshSolid>,
    skin: f32,
}

impl Surroundings {
    fn of(world: &World, meshes: Option<&dyn MeshProvider>) -> Self {
        let inactive = world.inactive_entities();
        let solids = solids(world, &inactive);
        let meshes = mesh_solids(world, &inactive, meshes);
        let skin = character_skin(world, &inactive);
        Self {
            inactive,
            solids,
            meshes,
            skin,
        }
    }
}

/// Checks the shape and place of the trigger on `id` (`None` when it is fine, not a
/// trigger or inactive). Floors made of mesh colliders loaded from assets need `meshes`
/// (see [`EditorCore::collider_meshes`]). Tag targets need the project: see
/// [`EditorCore::trigger_problem`].
pub fn check_trigger(
    world: &World,
    id: EntityId,
    meshes: Option<&dyn MeshProvider>,
) -> Option<TriggerProblem> {
    check_with(world, id, &Surroundings::of(world, meshes))
}

fn check_with(world: &World, id: EntityId, scene: &Surroundings) -> Option<TriggerProblem> {
    if scene.inactive.contains(&id) {
        return None;
    }
    let col = world.get::<Collider>(id).map(|c| *c)?;
    if !col.is_sensor {
        return None;
    }
    let problem = |kind| Some(TriggerProblem { entity: id, kind });
    if col.layers == 0 || col.mask == 0 {
        return problem(TriggerProblemKind::NoLayers);
    }
    let b = collider_bounds(world, id)?;
    let size = b.max - b.min;
    if size.min_element() < NO_SIZE {
        return problem(TriggerProblemKind::NoSize);
    }
    let m = CONTACT_MARGIN;
    let inside = |s: &Bounds| {
        s.exact
            && (s.min + Vec3::splat(m)).cmplt(b.min).all()
            && (s.max - Vec3::splat(m)).cmpgt(b.max).all()
    };
    if let Some((under, _)) = scene.solids.iter().find(|(s, sb)| *s != id && inside(sb)) {
        return problem(TriggerProblemKind::Buried { under: *under });
    }
    // The floor it lies on (or is sunk into): the highest solid top under it, between a
    // little below its bottom and a little above its top.
    // The floor must cover the trigger's whole footprint: where it does not (a lava
    // pit under a narrow bridge), characters reach the trigger from the side.
    let covers = |sb: &Bounds| {
        sb.min.x <= b.min.x + COVER_SLACK
            && sb.max.x >= b.max.x - COVER_SLACK
            && sb.min.z <= b.min.z + COVER_SLACK
            && sb.max.z >= b.max.z - COVER_SLACK
    };
    let boxes = scene
        .solids
        .iter()
        .filter(|(s, sb)| {
            *s != id
                && covers(sb)
                && sb.max.y <= b.max.y + SUNK_LIMIT
                && sb.max.y >= b.min.y - FLOOR_BELOW
        })
        .map(|(s, sb)| (*s, sb.max.y));
    let meshes = scene
        .meshes
        .iter()
        .filter(|m| m.id != id)
        .filter_map(|m| m.surface_under(&b).map(|y| (m.id, y)));
    let (floor, surface) = boxes
        .chain(meshes)
        .reduce(|a, c| if c.1 > a.1 { c } else { a })?;
    let reach = b.max.y - surface;
    (reach <= scene.skin + SKIN_SLACK).then_some(TriggerProblem {
        entity: id,
        kind: TriggerProblemKind::UnderFeet {
            floor,
            reach,
            surface,
            skin: scene.skin,
        },
    })
}

/// Every trigger of the active hierarchy whose shape or place keeps it from firing, in
/// ascending id order (tag targets: see [`EditorCore::trigger_problems`]).
pub fn trigger_problems(world: &World, meshes: Option<&dyn MeshProvider>) -> Vec<TriggerProblem> {
    let scene = Surroundings::of(world, meshes);
    world
        .entities()
        .into_iter()
        .filter_map(|id| check_with(world, id, &scene))
        .collect()
}

/// The tag problems of the colliders in `targets` (entity → the tags its script reacts
/// to): the first tag of each that is not in `known`. Inactive entities and entities
/// without a collider are skipped.
pub fn target_problems(
    world: &World,
    targets: &BTreeMap<EntityId, Vec<String>>,
    known: &BTreeSet<String>,
) -> Vec<TriggerProblem> {
    let inactive = world.inactive_entities();
    targets
        .iter()
        .filter(|(id, _)| !inactive.contains(id) && world.has::<Collider>(**id))
        .filter_map(|(id, tags)| {
            let tag = tags.iter().find(|t| !known.contains(*t))?;
            Some(TriggerProblem {
                entity: *id,
                kind: TriggerProblemKind::NoTarget { tag: tag.clone() },
            })
        })
        .collect()
}

/// Why [`reach_up`] cannot change a trigger.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum ReachUpError {
    /// The entity has no trigger collider.
    #[error("{0} has no trigger collider")]
    NotATrigger(EntityId),
    /// Only box triggers are stretched.
    #[error("only box triggers can be made to reach up (this one is a different shape)")]
    NotABox,
    /// The trigger (or its parents) is tilted or scaled so that its up is not world up.
    #[error("the trigger is tilted on its side or upside down; stand it upright first")]
    NotUpright,
    /// The height is not a positive, finite number of metres.
    #[error("the height must be a positive number of metres, not {0}")]
    BadHeight(f32),
}

/// Makes the box trigger on `id` reach `height` metres above the floor it lies on (its
/// bottom stays; its top moves), by changing the collider's size and offset — the mesh
/// keeps its look. Returns `false` when it already reaches that high.
pub fn reach_up(
    world: &mut World,
    id: EntityId,
    height: f32,
    meshes: Option<&dyn MeshProvider>,
) -> Result<bool, ReachUpError> {
    let Some(new) = reached_up(world, id, height, meshes)? else {
        return Ok(false);
    };
    if let Some(mut c) = world.get_mut::<Collider>(id) {
        *c = new;
    }
    Ok(true)
}

/// The collider [`reach_up`] gives `id` (`None` when it already reaches that high).
/// Turning around the vertical axis is fine; a tilted trigger is refused. `meshes` as for
/// [`check_trigger`].
pub fn reached_up(
    world: &World,
    id: EntityId,
    height: f32,
    meshes: Option<&dyn MeshProvider>,
) -> Result<Option<Collider>, ReachUpError> {
    if !height.is_finite() || height <= 0.0 || height > 1e4 {
        return Err(ReachUpError::BadHeight(height));
    }
    let col = world
        .get::<Collider>(id)
        .map(|c| *c)
        .filter(|c| c.is_sensor)
        .ok_or(ReachUpError::NotATrigger(id))?;
    let ColliderShape::Box { half_extents } = col.shape else {
        return Err(ReachUpError::NotABox);
    };
    let (scale, rotation, translation) = world
        .live_global_transform(id)
        .matrix()
        .to_scale_rotation_translation();
    // Up must stay up: the entity and the collider may only turn around Y.
    let upright = |v: Vec3| v.y >= 0.999;
    if !upright(rotation * Vec3::Y) || !upright(col.rotation * Vec3::Y) || scale.y <= 1e-4 {
        return Err(ReachUpError::NotUpright);
    }
    let surface = match check_trigger(world, id, meshes) {
        Some(TriggerProblem {
            kind: TriggerProblemKind::UnderFeet { surface, .. },
            ..
        }) => surface,
        _ => translation.y + (col.offset.y - half_extents.y) * scale.y,
    };
    let bottom = col.offset.y - half_extents.y;
    let top = (surface + height - translation.y) / scale.y;
    if top <= col.offset.y + half_extents.y + 1e-4 {
        return Ok(None);
    }
    let mut new = col;
    new.shape = ColliderShape::Box {
        half_extents: Vec3::new(half_extents.x, (top - bottom) * 0.5, half_extents.z),
    };
    new.offset.y = (top + bottom) * 0.5;
    Ok(Some(new))
}

/// The collider **Fit to mesh** gives `old` when the mesh fits in `fitted` (centred on
/// the entity): `fitted`, except that a box trigger made to reach above its mesh keeps
/// reaching as high (fitting it must not quietly undo [`reach_up`]).
pub fn fitted_keeping_reach(old: &Collider, fitted: ColliderShape) -> Collider {
    let mut new = *old;
    new.shape = fitted;
    new.offset = Vec3::ZERO;
    if let (true, ColliderShape::Box { half_extents: was }, ColliderShape::Box { half_extents }) =
        (old.is_sensor, old.shape, fitted)
    {
        let old_top = old.offset.y + was.y;
        let (bottom, top) = (-half_extents.y, half_extents.y);
        if (old.rotation * Vec3::Y).y >= 0.999 && old_top.is_finite() && old_top > top + 1e-4 {
            new.shape = ColliderShape::Box {
                half_extents: Vec3::new(half_extents.x, (old_top - bottom) * 0.5, half_extents.z),
            };
            new.offset.y = (old_top + bottom) * 0.5;
        }
    }
    new
}

impl EditorCore {
    /// The tags the script on `id` reacts to: its `target_tag` field (the Hazard and
    /// Collectible templates) and, on a trigger, the literal tags of its `has_tag("…")`
    /// calls (a solid body's script often asks other things about what it hits: the
    /// ground under a car).
    fn touch_targets(&self, world: &World, id: EntityId) -> Vec<String> {
        let Some(script) = world
            .get::<Script>(id)
            .filter(|s| !s.disabled && !s.path.is_empty())
            .map(|s| (*s).clone())
        else {
            return Vec::new();
        };
        let mut tags = Vec::new();
        match script.fields.get("target_tag") {
            Some(FieldValue::Str(t)) => tags.push(t.clone()),
            Some(_) => {}
            None => {
                if let Some(t) = self
                    .script_exports(&script.path)
                    .iter()
                    .find(|e| e.name == "target_tag")
                    .and_then(|e| e.default.as_str().map(str::to_string))
                {
                    tags.push(t);
                }
            }
        }
        let trigger = world.get::<Collider>(id).is_some_and(|c| c.is_sensor);
        if trigger && let Ok(source) = self.assets.read_string(&script.path) {
            tags.extend(find_lint::checked_tags(&source));
        }
        tags.retain(|t| !t.is_empty());
        tags.dedup();
        tags
    }

    /// The tag problems of `ids` in `world`: entities, prefabs and scripts can carry the
    /// tags (the project is read only when the world lacks one).
    fn tag_problems(&self, world: &World, ids: &[EntityId]) -> Vec<TriggerProblem> {
        let targets: BTreeMap<EntityId, Vec<String>> = ids
            .iter()
            .filter(|id| world.has::<Collider>(**id))
            .map(|id| (*id, self.touch_targets(world, *id)))
            .filter(|(_, t)| !t.is_empty())
            .collect();
        if targets.is_empty() {
            return Vec::new();
        }
        let mut known = find_lint::world_tags(world);
        if targets.values().flatten().any(|t| !known.contains(t)) {
            let project = self.find_names.project(self.assets.as_ref());
            known.extend(project.prefab_tags.iter().cloned());
            known.extend(project.script_tags.iter().cloned());
        }
        target_problems(world, &targets, &known)
    }

    fn problems_in(&self, world: &World) -> Vec<TriggerProblem> {
        let mut out = trigger_problems(world, Some(self.collider_meshes()));
        let checked: BTreeSet<EntityId> = out.iter().map(|p| p.entity).collect();
        let ids: Vec<EntityId> = world
            .entities()
            .into_iter()
            .filter(|id| !checked.contains(id) && world.has::<Script>(*id))
            .collect();
        out.extend(self.tag_problems(world, &ids));
        out.sort_by_key(|p| p.entity);
        out
    }

    /// The triggers (and touch scripts) of the active world that can never fire, in
    /// ascending id order: shape and place ([`trigger_problems`]) and tags nobody
    /// carries.
    pub fn trigger_problems(&self) -> Vec<TriggerProblem> {
        self.problems_in(self.active_world())
    }

    /// The problem of the trigger (or touch script) on `id` in the active world, if any.
    pub fn trigger_problem(&self, id: EntityId) -> Option<TriggerProblem> {
        let world = self.active_world();
        check_trigger(world, id, Some(self.collider_meshes()))
            .or_else(|| self.tag_problems(world, &[id]).pop())
    }

    /// Makes the box trigger on `id` reach `height` metres above the floor it lies on
    /// ([`reach_up`]), as one undo step. Returns `false` (and records nothing) when it
    /// already reaches that high.
    pub fn trigger_reach_up(&mut self, id: EntityId, height: f32) -> EditorResult<bool> {
        if !self.active_world().contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        // Planned first so a refusal or a no-op leaves no undo step behind.
        let Some(new) = reached_up(
            self.active_world(),
            id,
            height,
            Some(self.collider_meshes()),
        )
        .map_err(|e| invalid(e.to_string()))?
        else {
            return Ok(false);
        };
        self.edit("Trigger reach up", |w, _| {
            w.insert(id, new).map_err(|e| invalid(e.to_string()))?;
            Ok(true)
        })
    }

    /// Logs the triggers of the edited scene that can never fire, so the console says why
    /// "nothing happens" before anyone wonders (play start).
    pub(crate) fn warn_about_triggers(&mut self) {
        let lines: Vec<String> = self
            .problems_in(&self.world)
            .iter()
            .map(|p| {
                format!(
                    "`{}`: {}",
                    self.world.name(p.entity),
                    p.message(&self.world)
                )
            })
            .collect();
        for line in lines {
            self.log.warn("editor", line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::glam::Quat;
    use ember_runtime::core::{Tags, Transform};

    fn floor(w: &mut World) -> EntityId {
        let id = w.spawn_named("Floor");
        w.insert(
            id,
            Transform {
                scale: Vec3::new(20.0, 1.0, 20.0),
                ..Transform::default()
            },
        )
        .unwrap();
        w.insert(
            id,
            RigidBody {
                body_type: BodyType::Fixed,
                ..RigidBody::default()
            },
        )
        .unwrap();
        w.insert(
            id,
            Collider {
                shape: ColliderShape::Box {
                    half_extents: Vec3::new(0.5, 0.01, 0.5),
                },
                ..Collider::default()
            },
        )
        .unwrap();
        id
    }

    fn slab(w: &mut World, y: f32, thickness: f32) -> EntityId {
        let id = w.spawn_named("Lava");
        w.insert(
            id,
            Transform {
                translation: Vec3::new(4.0, y, 0.0),
                scale: Vec3::new(3.0, thickness, 3.0),
                ..Transform::default()
            },
        )
        .unwrap();
        w.insert(
            id,
            Collider {
                is_sensor: true,
                ..Collider::default()
            },
        )
        .unwrap();
        id
    }

    fn under_feet(p: Option<TriggerProblem>) -> f32 {
        match p.map(|p| p.kind) {
            Some(TriggerProblemKind::UnderFeet { reach, .. }) => reach,
            other => panic!("{other:?}"),
        }
    }

    /// A static mesh-collider floor of `shape` (no `Collider`: its default is solid).
    fn mesh_floor(w: &mut World, shape: MeshColliderShape) -> EntityId {
        let id = w.spawn_named("Terrain");
        w.insert(id, MeshCollider { shape }).unwrap();
        id
    }

    /// A 20 × 20 m square of two triangles at height `y`.
    fn quad(y: f32) -> MeshColliderShape {
        MeshColliderShape::TriangleList {
            vertices: vec![
                Vec3::new(-10.0, y, -10.0),
                Vec3::new(10.0, y, -10.0),
                Vec3::new(10.0, y, 10.0),
                Vec3::new(-10.0, y, 10.0),
            ]
            .into(),
            triangles: vec![[0, 2, 1], [0, 3, 2]].into(),
        }
    }

    fn floor_of(p: Option<TriggerProblem>) -> Option<EntityId> {
        match p?.kind {
            TriggerProblemKind::UnderFeet { floor, .. } => Some(floor),
            _ => None,
        }
    }

    #[test]
    fn a_floor_made_of_a_mesh_collider_is_measured_with_rays() {
        let mut w = World::default();
        let terrain = mesh_floor(&mut w, quad(0.01));
        // Flush with the mesh's top, and sunk 1 cm into it: never touched.
        let flush = slab(&mut w, 0.0, 0.02);
        assert!(under_feet(check_trigger(&w, flush, None)).abs() < 1e-4);
        assert_eq!(floor_of(check_trigger(&w, flush, None)), Some(terrain));
        let sunk = slab(&mut w, -0.01, 0.02);
        assert!((under_feet(check_trigger(&w, sunk, None)) + 0.01).abs() < 1e-4);
        // Sticking 9 cm out: fine.
        let thick = slab(&mut w, 0.05, 0.1);
        assert_eq!(check_trigger(&w, thick, None), None);
        // Hanging past the mesh's edge: reached from the side, not judged.
        let edge = slab(&mut w, 0.0, 0.02);
        w.get_mut::<Transform>(edge).unwrap().translation.x = 10.0;
        assert_eq!(check_trigger(&w, edge, None), None);
        // Make it reach up measures from the mesh's top.
        assert_eq!(reach_up(&mut w, flush, DEFAULT_REACH, None), Ok(true));
        assert_eq!(check_trigger(&w, flush, None), None);
        let b = collider_bounds(&w, flush).unwrap();
        assert!(
            (b.max.y - (0.01 + DEFAULT_REACH)).abs() < 1e-4,
            "{}",
            b.max.y
        );
        // The mesh is placed as the physics places it: scaled, rotated, moved.
        let mut w = World::default();
        let raised = mesh_floor(&mut w, quad(0.0));
        w.insert(
            raised,
            Transform {
                translation: Vec3::new(0.0, 1.0, 0.0),
                rotation: Quat::from_rotation_y(0.7),
                scale: Vec3::new(2.0, 5.0, 2.0),
            },
        )
        .unwrap();
        let on_it = slab(&mut w, 0.99, 0.02);
        assert!(under_feet(check_trigger(&w, on_it, None)).abs() < 1e-4);
        // A sensor mesh and a mesh on a moving body are no floor.
        w.insert(
            raised,
            Collider {
                is_sensor: true,
                ..Collider::default()
            },
        )
        .unwrap();
        assert_eq!(check_trigger(&w, on_it, None), None);
        w.insert(raised, Collider::default()).unwrap();
        w.insert(raised, RigidBody::default()).unwrap();
        assert_eq!(check_trigger(&w, on_it, None), None);
        // The hull of points stored in the scene: a 20 m block with its top at 1 cm.
        let mut w = World::default();
        let points: Vec<Vec3> = (0..8)
            .map(|i| {
                Vec3::new(
                    if i & 1 == 0 { -10.0 } else { 10.0 },
                    if i & 2 == 0 { -1.0 } else { 0.01 },
                    if i & 4 == 0 { -10.0 } else { 10.0 },
                )
            })
            .collect();
        let block = mesh_floor(
            &mut w,
            MeshColliderShape::ConvexPoints {
                points: points.into(),
            },
        );
        let flush = slab(&mut w, 0.0, 0.02);
        assert_eq!(floor_of(check_trigger(&w, flush, None)), Some(block));
    }

    #[test]
    fn a_heightfield_floor_counts_its_lowest_point_under_the_trigger() {
        let mut w = World::default();
        let flat = MeshColliderShape::Heightfield {
            rows: 3,
            cols: 3,
            heights: vec![0.01; 9].into(),
            size: Vec3::new(20.0, 1.0, 20.0),
        };
        let terrain = mesh_floor(&mut w, flat);
        let lava = slab(&mut w, 0.0, 0.02);
        assert_eq!(floor_of(check_trigger(&w, lava, None)), Some(terrain));
        // A dip under part of the slab: characters walk down into it and touch it.
        let mut heights = vec![0.01; 9];
        heights[4] = -1.0;
        w.insert(
            terrain,
            MeshCollider {
                shape: MeshColliderShape::Heightfield {
                    rows: 3,
                    cols: 3,
                    heights: heights.into(),
                    size: Vec3::new(20.0, 1.0, 20.0),
                },
            },
        )
        .unwrap();
        assert_eq!(check_trigger(&w, lava, None), None);
        // Invalid grids are skipped (the physics makes no collider of them).
        w.insert(
            terrain,
            MeshCollider {
                shape: MeshColliderShape::Heightfield {
                    rows: 3,
                    cols: 3,
                    heights: vec![f32::NAN; 9].into(),
                    size: Vec3::new(20.0, 1.0, 20.0),
                },
            },
        )
        .unwrap();
        assert_eq!(check_trigger(&w, lava, None), None);
    }

    #[test]
    fn an_asset_mesh_floor_is_loaded_through_the_editors_cache() {
        use ember_runtime::core::{MeshSource, Primitive};
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.new_scene("scenes/empty.scene.ron", "Empty").unwrap();
        let w = &mut core.world;
        let terrain = mesh_floor(
            w,
            MeshColliderShape::TriMesh {
                mesh: MeshSource::Primitive(Primitive::Plane),
            },
        );
        w.insert(
            terrain,
            Transform {
                translation: Vec3::new(0.0, 0.01, 0.0),
                scale: Vec3::new(20.0, 1.0, 20.0),
                ..Transform::default()
            },
        )
        .unwrap();
        let lava = slab(w, 0.0, 0.02);
        // Without the mesh source the plane is unknown; the editor loads it.
        assert_eq!(check_trigger(&core.world, lava, None), None);
        assert_eq!(floor_of(core.trigger_problem(lava)), Some(terrain));
        assert_eq!(
            core.trigger_problems()
                .iter()
                .map(|p| p.entity)
                .collect::<Vec<_>>(),
            vec![lava]
        );
        assert!(core.trigger_reach_up(lava, DEFAULT_REACH).unwrap());
        assert_eq!(core.trigger_problem(lava), None);
    }

    #[test]
    fn the_default_skin_is_the_character_controllers() {
        assert_eq!(DEFAULT_SKIN, CharacterController::default().offset);
    }

    #[test]
    fn slabs_sticking_out_of_the_floor_are_fine_and_flush_ones_never_fire() {
        let mut w = World::new();
        let f = floor(&mut w);
        // The tutorial's lava: 9 cm above the floor's top. Thin, but touched.
        let lava = slab(&mut w, 0.05, 0.1);
        assert_eq!(check_trigger(&w, lava, None), None);
        let thick = slab(&mut w, 0.2, 0.4);
        assert_eq!(check_trigger(&w, thick, None), None);
        // Flush with the floor's top, inside the 2 cm skin, sunk into the floor.
        let flush = slab(&mut w, 0.005, 0.01);
        assert!(under_feet(check_trigger(&w, flush, None)).abs() < 1e-4);
        let skin = slab(&mut w, 0.0, 0.05);
        assert!((under_feet(check_trigger(&w, skin, None)) - 0.015).abs() < 1e-4);
        let sunk = slab(&mut w, -0.01, 0.02);
        assert!((under_feet(check_trigger(&w, sunk, None)) + 0.01).abs() < 1e-4);
        let p = check_trigger(&w, flush, None).unwrap();
        assert!(p.never_fires() && p.fixable());
        let text = p.message(&w);
        assert!(
            text.contains("never fires for a character standing on the floor")
                && text.contains("level with the top of `Floor`")
                && text.contains("2 cm"),
            "{text}"
        );
        assert!(
            check_trigger(&w, sunk, None)
                .unwrap()
                .message(&w)
                .contains("1 cm below")
        );
        assert!(
            check_trigger(&w, skin, None)
                .unwrap()
                .message(&w)
                .contains("only 2 cm above")
        );
        assert_eq!(
            check_trigger(&w, flush, None).map(|p| p.to_json(&w)["kind"].clone()),
            Some(json!("under_feet"))
        );
        // A character with a thicker skin: a 3 cm slab is under its feet too.
        let three = slab(&mut w, 0.0, 0.08);
        assert_eq!(check_trigger(&w, three, None), None);
        let player = w.spawn_named("Player");
        w.insert(
            player,
            CharacterController {
                offset: 0.05,
                ..CharacterController::default()
            },
        )
        .unwrap();
        assert!(under_feet(check_trigger(&w, three, None)) > 0.02);
        w.set_active(player, false).unwrap();
        assert_eq!(
            check_trigger(&w, three, None),
            None,
            "inactive players do not count"
        );
        // Floors are fixed bodies (or none): the same box as a dynamic body is no floor.
        w.get_mut::<RigidBody>(f).unwrap().body_type = BodyType::Dynamic;
        assert_eq!(check_trigger(&w, flush, None), None);
    }

    #[test]
    fn triggers_that_can_never_fire_are_reported() {
        let mut w = World::new();
        floor(&mut w);
        // Deep inside a solid block.
        let block = w.spawn_named("Block");
        w.insert(
            block,
            Transform {
                translation: Vec3::new(0.0, 1.0, 0.0),
                scale: Vec3::splat(2.0),
                ..Transform::default()
            },
        )
        .unwrap();
        w.insert(block, Collider::default()).unwrap();
        let buried = slab(&mut w, 1.0, 0.5);
        w.get_mut::<Transform>(buried).unwrap().translation = Vec3::new(0.0, 1.0, 0.0);
        w.get_mut::<Transform>(buried).unwrap().scale = Vec3::splat(0.5);
        assert_eq!(
            check_trigger(&w, buried, None).map(|p| p.kind),
            Some(TriggerProblemKind::Buried { under: block })
        );
        // Flattened to nothing.
        let flat = slab(&mut w, 5.0, 0.0);
        assert_eq!(
            check_trigger(&w, flat, None).map(|p| p.kind),
            Some(TriggerProblemKind::NoSize)
        );
        // On no layer.
        let none = slab(&mut w, 5.0, 1.0);
        w.get_mut::<Collider>(none).unwrap().mask = 0;
        let p = check_trigger(&w, none, None).unwrap();
        assert_eq!(p.kind, TriggerProblemKind::NoLayers);
        assert!(p.never_fires() && !p.fixable());
        // Not a trigger, or switched off: nothing to say.
        w.get_mut::<Collider>(none).unwrap().is_sensor = false;
        assert_eq!(check_trigger(&w, none, None), None);
        w.set_active(buried, false).unwrap();
        assert_eq!(check_trigger(&w, buried, None), None);
        // A thin pad in mid-air (a flat coin: things pass through it), a thin beam, and a
        // kill zone far below the floor.
        let pad = slab(&mut w, 3.0, 0.05);
        assert_eq!(check_trigger(&w, pad, None), None);
        let beam = slab(&mut w, 3.0, 0.05);
        w.get_mut::<Transform>(beam).unwrap().scale = Vec3::new(3.0, 0.05, 0.05);
        assert_eq!(check_trigger(&w, beam, None), None);
        let kill_zone = slab(&mut w, -10.0, 1.0);
        assert_eq!(check_trigger(&w, kill_zone, None), None);
        // A lava pit under a narrow bridge (the arena's): the bridge covers only a strip
        // of it, and characters walk into the rest.
        let bridge = w.spawn_named("Bridge");
        w.insert(
            bridge,
            Transform {
                translation: Vec3::new(20.0, -0.25, 0.0),
                scale: Vec3::new(12.4, 0.5, 2.6),
                ..Transform::default()
            },
        )
        .unwrap();
        w.insert(bridge, Collider::default()).unwrap();
        let pit = slab(&mut w, -0.6, 1.0);
        w.get_mut::<Transform>(pit).unwrap().translation = Vec3::new(20.0, -0.6, 0.0);
        w.get_mut::<Transform>(pit).unwrap().scale = Vec3::new(11.8, 1.0, 11.8);
        assert_eq!(check_trigger(&w, pit, None), None);
    }

    /// A "hot plate": a trigger copied from the solid block it marks. A ball dropped on
    /// the block touches it, so it is not buried; a character standing on the block
    /// floats above it, so it is under the feet.
    #[test]
    fn a_trigger_the_size_of_its_block_is_not_buried() {
        let mut w = World::new();
        let block = w.spawn_named("Block");
        w.insert(
            block,
            Transform {
                translation: Vec3::new(4.0, 0.5, 0.0),
                scale: Vec3::new(2.0, 1.0, 2.0),
                ..Transform::default()
            },
        )
        .unwrap();
        w.insert(block, Collider::default()).unwrap();
        w.insert(
            block,
            RigidBody {
                body_type: BodyType::Fixed,
                ..RigidBody::default()
            },
        )
        .unwrap();
        let hot = w.spawn_named("Hot Plate");
        w.insert(hot, Transform::default()).unwrap();
        w.insert(
            hot,
            Collider {
                is_sensor: true,
                ..Collider::default()
            },
        )
        .unwrap();
        w.set_parent(hot, Some(block)).unwrap();
        w.update_global_transforms();
        let p = check_trigger(&w, hot, None).unwrap();
        assert!(
            matches!(p.kind, TriggerProblemKind::UnderFeet { floor, .. } if floor == block),
            "{p:?}"
        );
        // 1 cm inside on every face: still within the contact margin.
        w.get_mut::<Transform>(hot).unwrap().scale = Vec3::new(0.99, 0.98, 0.99);
        w.update_global_transforms();
        assert!(!matches!(
            check_trigger(&w, hot, None).map(|p| p.kind),
            Some(TriggerProblemKind::Buried { .. })
        ));
    }

    /// A seat sensor on a dynamic cart: the cart's hull (a child collider) belongs to the
    /// cart's dynamic body and is no floor.
    #[test]
    fn colliders_of_a_moving_parent_body_are_no_floor() {
        let mut w = World::new();
        let cart = w.spawn_named("Cart");
        w.insert(cart, Transform::from_translation(Vec3::new(0.0, 3.0, 0.0)))
            .unwrap();
        w.insert(cart, RigidBody::default()).unwrap();
        let hull = w.spawn_named("Hull");
        w.insert(hull, Transform::default()).unwrap();
        w.insert(
            hull,
            Collider {
                shape: ColliderShape::Box {
                    half_extents: Vec3::splat(1.0),
                },
                ..Collider::default()
            },
        )
        .unwrap();
        w.set_parent(hull, Some(cart)).unwrap();
        let pad = w.spawn_named("Seat sensor");
        w.insert(pad, Transform::from_translation(Vec3::new(0.0, 1.0, 0.0)))
            .unwrap();
        w.insert(
            pad,
            Collider {
                is_sensor: true,
                shape: ColliderShape::Box {
                    half_extents: Vec3::new(0.5, 0.01, 0.5),
                },
                ..Collider::default()
            },
        )
        .unwrap();
        w.set_parent(pad, Some(cart)).unwrap();
        w.update_global_transforms();
        assert_eq!(check_trigger(&w, pad, None), None);
        // The same hull on a fixed cart is a floor.
        w.get_mut::<RigidBody>(cart).unwrap().body_type = BodyType::Fixed;
        assert!(check_trigger(&w, pad, None).is_some());
    }

    #[test]
    fn reach_up_stretches_the_trigger_above_the_floor_and_keeps_its_bottom() {
        let mut w = World::new();
        floor(&mut w);
        let lava = slab(&mut w, 0.005, 0.01);
        assert_eq!(reach_up(&mut w, lava, DEFAULT_REACH, None), Ok(true));
        let c = *w.get::<Collider>(lava).unwrap();
        let ColliderShape::Box { half_extents } = c.shape else {
            panic!()
        };
        // Local units: the slab's scale is 0.01, so 1 cm is one unit.
        let bottom = 0.005 + (c.offset.y - half_extents.y) * 0.01;
        let top = 0.005 + (c.offset.y + half_extents.y) * 0.01;
        assert!((bottom - 0.0).abs() < 1e-4, "{bottom}");
        assert!((top - (0.01 + DEFAULT_REACH)).abs() < 1e-4, "{top}");
        assert_eq!(half_extents.x, 0.5);
        assert_eq!(check_trigger(&w, lava, None), None);
        // Again: already high enough.
        assert_eq!(reach_up(&mut w, lava, DEFAULT_REACH, None), Ok(false));
        // Turned around the vertical axis (the entity or the collider): fine.
        let turned = slab(&mut w, 0.005, 0.01);
        w.get_mut::<Transform>(turned).unwrap().rotation = Quat::from_rotation_y(0.7);
        w.get_mut::<Collider>(turned).unwrap().rotation = Quat::from_rotation_y(0.3);
        w.update_global_transforms();
        assert_eq!(reach_up(&mut w, turned, DEFAULT_REACH, None), Ok(true));
        assert_eq!(check_trigger(&w, turned, None), None);

        // What it refuses.
        for bad in [f32::NAN, -1.0, 0.0, f32::INFINITY] {
            assert!(matches!(
                reach_up(&mut w, lava, bad, None),
                Err(ReachUpError::BadHeight(_))
            ));
        }
        let tilted = slab(&mut w, 0.05, 0.1);
        w.get_mut::<Transform>(tilted).unwrap().rotation = Quat::from_rotation_x(1.0);
        assert_eq!(
            reach_up(&mut w, tilted, 1.0, None),
            Err(ReachUpError::NotUpright)
        );
        let tilted_collider = slab(&mut w, 0.05, 0.1);
        w.get_mut::<Collider>(tilted_collider).unwrap().rotation = Quat::from_rotation_z(0.5);
        assert_eq!(
            reach_up(&mut w, tilted_collider, 1.0, None),
            Err(ReachUpError::NotUpright)
        );
        let ball = slab(&mut w, 0.05, 0.1);
        w.get_mut::<Collider>(ball).unwrap().shape = ColliderShape::Sphere { radius: 0.5 };
        assert_eq!(
            reach_up(&mut w, ball, 1.0, None),
            Err(ReachUpError::NotABox)
        );
        w.get_mut::<Collider>(ball).unwrap().is_sensor = false;
        assert_eq!(
            reach_up(&mut w, ball, 1.0, None),
            Err(ReachUpError::NotATrigger(ball))
        );
    }

    #[test]
    fn fitting_a_reached_up_trigger_to_its_mesh_keeps_the_reach() {
        let mut w = World::new();
        floor(&mut w);
        let lava = slab(&mut w, 0.005, 0.01);
        reach_up(&mut w, lava, DEFAULT_REACH, None).unwrap();
        let reached = *w.get::<Collider>(lava).unwrap();
        let cube = ColliderShape::Box {
            half_extents: Vec3::splat(0.5),
        };
        let fitted = fitted_keeping_reach(&reached, cube);
        let ColliderShape::Box { half_extents } = fitted.shape else {
            panic!()
        };
        assert!((fitted.offset.y - reached.offset.y).abs() < 1e-4);
        assert_eq!(half_extents.x, 0.5);
        *w.get_mut::<Collider>(lava).unwrap() = fitted;
        assert_eq!(check_trigger(&w, lava, None), None);
        // A solid collider, or a trigger no higher than its mesh, fits the mesh.
        let solid = Collider {
            is_sensor: false,
            ..reached
        };
        assert_eq!(fitted_keeping_reach(&solid, cube).shape, cube);
        assert_eq!(
            fitted_keeping_reach(&Collider::default(), cube).offset,
            Vec3::ZERO
        );
    }

    #[test]
    fn tag_targets_nobody_carries_are_reported() {
        let mut w = World::new();
        let lava = slab(&mut w, 0.05, 0.1);
        let ball = w.spawn_named("Ball");
        let targets: BTreeMap<EntityId, Vec<String>> = [
            (lava, vec!["player".to_string()]),
            (ball, vec!["x".to_string()]),
        ]
        .into();
        let known = find_lint::world_tags(&w);
        let p = target_problems(&w, &targets, &known);
        // The ball has no collider: no touch script.
        assert_eq!(p.len(), 1);
        assert_eq!(
            p[0].kind,
            TriggerProblemKind::NoTarget {
                tag: "player".into()
            }
        );
        let text = p[0].message(&w);
        assert!(
            text.contains("tagged \"player\"") && text.contains("+ add tag"),
            "{text}"
        );
        assert_eq!(p[0].to_json(&w)["kind"], "no_target");
        w.insert(ball, Tags(vec!["player".into()])).unwrap();
        assert!(target_problems(&w, &targets, &find_lint::world_tags(&w)).is_empty());
    }
}
