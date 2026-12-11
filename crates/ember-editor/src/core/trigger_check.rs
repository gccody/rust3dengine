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
//! mode), on the colliders' real shapes, placed as the physics places them (see
//! `trigger_geometry`): boxes turned any way, spheres, capsules and cylinders.
//! The floor is the upward-facing parts of every fixed solid under the trigger: the top
//! faces of a box (a ramp's slope), a cylinder's cap, a ball's or capsule's curve, or the
//! upward triangles of a mesh collider (a triangle mesh, convex hull or heightfield: an
//! imported level). Several colliders make one floor (tiles of any sizes side by side,
//! overlapping, or less than a millimetre apart), and where one lies over another (a rug
//! on the floor) only the top one counts. How far a trigger reaches above the floor is
//! the most any point of its top sticks out above the floor directly under it, found
//! exactly per floor triangle or face, so a dip of any width under the trigger counts and
//! an uneven floor is only blamed where even its lowest point under the trigger hides it.
//! The floor must cover the trigger's whole footprint (a pit under a narrow bridge, or a
//! gap between tiles a foot fits in, is a way in from the side). A collider belongs to the
//! nearest rigid body among its entity and its ancestors (as in physics), so only
//! colliders of fixed bodies, or of none, count as floors. "Buried" is reported inside any
//! solid shape (box, ball, capsule or cylinder) by more than the contact margin.
//!
//! What is left of approximation errs on the side of saying nothing and stays below what
//! the checks can tell apart: round floors are measured by inscribed facets within
//! 0.25 mm of the true surface (up to a radius of 26 m; 1 mm at 100 m), against a skin of
//! 2 cm and a slack of 1 cm at the floor's edge. Floor parts more than `SUNK_LIMIT` above
//! or `FLOOR_BELOW` below the trigger are cut away on purpose (they are a ceiling or a way
//! in). Overlapping parts of the floor are cut apart only up to 16384 pieces of one
//! triangle mesh (or 16384 fragments in all) under one trigger; beyond that, as under a kill
//! zone spanning a whole level, a lower layer still counts where it overlaps a higher one.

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

use super::trigger_geometry::{
    Kind, Piece, SEAM_GAP, Shape, Window, covers, piece_reach, top_parts,
};
use super::{EditorCore, EditorResult, find_lint, invalid};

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

/// A capsule or cylinder trigger can be made to reach up when its axis is at least this
/// steep (the `y` of its unit direction): as steep as the steepest axis of a box always is
/// (`1 / √3`), so growing it raises it more than it widens it.
pub const STEEPEST_AXIS: f32 = 0.577;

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
        /// [`reach_up`] can stretch it: a box, a ball, or a capsule or cylinder standing
        /// at least as steeply as [`STEEPEST_AXIS`] (a lying one would grow sideways).
        stretchable: bool,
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
        matches!(
            self.kind,
            TriggerProblemKind::UnderFeet {
                stretchable: true,
                ..
            }
        )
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
                floor,
                reach,
                skin,
                stretchable,
                ..
            } => {
                let floor = world.name(*floor);
                let place = if reach.abs() < 0.005 {
                    format!("level with the top of `{floor}`")
                } else if *reach < 0.0 {
                    format!("{} cm below the top of `{floor}`", cm(*reach))
                } else {
                    format!("only {} cm above the top of `{floor}`", cm(*reach))
                };
                let fix = if *stretchable {
                    format!(
                        "Make it reach up: the invisible trigger then sticks out {} cm and the \
                         mesh keeps its look.",
                        cm(DEFAULT_REACH)
                    )
                } else {
                    "Its length lies flat, so it cannot be stretched upwards: stand it up or \
                     give it a box collider, then make it reach up."
                        .to_string()
                };
                format!(
                    "This trigger never fires for a character standing on the floor: its top is \
                     {place}, and a character controller keeps {} cm above what it stands on, \
                     so a character walking on `{floor}` never touches it. {fix}",
                    cm(*skin),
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

/// The static, solid colliders of the active hierarchy (primitive shapes; mesh colliders
/// are gathered by [`mesh_solids`]), in ascending id order.
fn solids(world: &World, inactive: &ember_core::IdSet) -> Vec<(EntityId, Shape)> {
    world
        .entities()
        .into_iter()
        .filter(|id| !inactive.contains(id) && is_static(world, *id))
        .filter(|id| world.get::<Collider>(*id).is_some_and(|c| !c.is_sensor))
        .filter_map(|id| Shape::of(world, id).map(|s| (id, s)))
        .collect()
}

/// Whether `inner` lies inside the solid `solid` (any shape) by more than `margin`
/// everywhere: inside the solid shrunk by the margin on every side.
fn buried_in(solid: &Shape, inner: &Shape, margin: f32) -> bool {
    solid.shrunk(margin).contains(inner)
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

/// A solid, static mesh collider: its triangles under a trigger are its floor pieces.
struct MeshSolid {
    id: EntityId,
    shape: MeshShape,
    /// Its upward triangles may lie over each other (a triangle mesh: a bridge over its
    /// own ground); convex hulls and heightfields never do.
    self_overlapping: bool,
    /// World to collider space (scaled as the physics scales it).
    to_local: Mat4,
    /// Collider to world space.
    to_world: Mat4,
}

impl MeshSolid {
    /// The upward triangles in `win`, clipped to its heights.
    fn pieces(&self, win: &Window, out: &mut Vec<Piece>) {
        let mut a = Vec3::splat(f32::INFINITY);
        let mut b = Vec3::splat(f32::NEG_INFINITY);
        for i in 0..8 {
            let corner = Vec3::new(
                if i & 1 == 0 { win.min.x } else { win.max.x },
                if i & 2 == 0 { win.lo } else { win.hi },
                if i & 4 == 0 { win.min.z } else { win.max.z },
            );
            let p = self.to_local.transform_point3(corner);
            a = a.min(p);
            b = b.max(p);
        }
        if !a.is_finite() || !b.is_finite() {
            return;
        }
        self.shape.triangles_in(a, b, |[p, q, r]| {
            let tri = [p, q, r].map(|v| self.to_world.transform_point3(v));
            if let Some(piece) = Piece::new(tri.to_vec()).and_then(|t| t.clipped(win.lo, win.hi)) {
                out.push(piece);
            }
        });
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
            let self_overlapping = matches!(
                shape,
                MeshColliderShape::TriMesh { .. } | MeshColliderShape::TriangleList { .. }
            );
            Some(MeshSolid {
                id,
                shape: MeshShape::of(&shape, meshes)?,
                self_overlapping,
                to_local,
                to_world,
            })
        })
        .collect()
}

/// What the geometric checks need, gathered once per world.
struct Surroundings {
    inactive: ember_core::IdSet,
    solids: Vec<(EntityId, Shape)>,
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

    /// The floor under `shape`: the upward parts of every static solid other than
    /// `except` in its footprint (grown by [`SEAM_GAP`]) between the heights `lo..hi`, each
    /// with the index of its collider in `floors`.
    fn floor_pieces(
        &self,
        except: EntityId,
        shape: &Shape,
        lo: f32,
        hi: f32,
    ) -> (Vec<EntityId>, Vec<(usize, Piece)>, Vec<usize>) {
        let win = Window::around(shape, 2.0 * SEAM_GAP, lo, hi);
        let mut floors = Vec::new();
        let mut pieces = Vec::new();
        let mut self_overlapping = Vec::new();
        let mut scratch = Vec::new();
        let take = |id: EntityId,
                    scratch: &mut Vec<Piece>,
                    floors: &mut Vec<EntityId>,
                    pieces: &mut Vec<(usize, Piece)>| {
            if !scratch.is_empty() {
                pieces.extend(scratch.drain(..).map(|p| (floors.len(), p)));
                floors.push(id);
            }
        };
        for (id, solid) in self.solids.iter().filter(|(id, _)| *id != except) {
            solid.floor_pieces(&win, &mut scratch);
            take(*id, &mut scratch, &mut floors, &mut pieces);
        }
        for mesh in self.meshes.iter().filter(|m| m.id != except) {
            mesh.pieces(&win, &mut scratch);
            if mesh.self_overlapping && !scratch.is_empty() {
                self_overlapping.push(floors.len());
            }
            take(mesh.id, &mut scratch, &mut floors, &mut pieces);
        }
        (floors, pieces, self_overlapping)
    }

    /// The top of the floor under `shape` between the heights `lo..hi` ([`top_parts`]),
    /// with the collider of each part.
    fn floor_top(
        &self,
        except: EntityId,
        shape: &Shape,
        lo: f32,
        hi: f32,
    ) -> Vec<(EntityId, Piece)> {
        let (floors, pieces, self_overlapping) = self.floor_pieces(except, shape, lo, hi);
        top_parts(pieces, &self_overlapping)
            .into_iter()
            .map(|(i, p)| (floors[i], p))
            .collect()
    }
}

/// How far `shape` reaches above the floor whose top is `top` (m): the most any part of
/// its top sticks out above the part of the floor under it, and the collider of that part.
/// `None` when no part lies under it.
fn reach_over(shape: &Shape, top: &[(EntityId, Piece)]) -> Option<(EntityId, f32)> {
    let mut scratch = Vec::new();
    top.iter()
        .filter_map(|(id, p)| piece_reach(shape, p, &mut scratch).map(|r| (*id, r)))
        .reduce(|a, b| if b.1 > a.1 { b } else { a })
}

/// The floor `shape` lies on (or is sunk into) and how far it reaches above it. The floor
/// is everything solid and static in the height window (a little below its bottom to
/// [`SUNK_LIMIT`] above its top) under its footprint, so a floor of several tiles counts
/// as one; together they must cover the whole footprint ([`covers`]). The collider
/// returned is the one under the part of the trigger that reaches highest.
fn floor_under(scene: &Surroundings, id: EntityId, shape: &Shape) -> Option<(EntityId, f32)> {
    let (lo, hi) = (shape.bottom() - FLOOR_BELOW, shape.top() + SUNK_LIMIT);
    let (floors, pieces, self_overlapping) = scene.floor_pieces(id, shape, lo, hi);
    if pieces.is_empty() {
        return None;
    }
    let plain: Vec<Piece> = pieces.iter().map(|(_, p)| p.clone()).collect();
    if !covers(&plain, shape, COVER_SLACK) {
        return None;
    }
    let top: Vec<(EntityId, Piece)> = top_parts(pieces, &self_overlapping)
        .into_iter()
        .map(|(i, p)| (floors[i], p))
        .collect();
    reach_over(shape, &top)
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
    let shape = Shape::of(world, id)?;
    if shape.min_size() < NO_SIZE {
        return problem(TriggerProblemKind::NoSize);
    }
    if let Some((under, _)) = scene
        .solids
        .iter()
        .find(|(s, solid)| *s != id && buried_in(solid, &shape, CONTACT_MARGIN))
    {
        return problem(TriggerProblemKind::Buried { under: *under });
    }
    let (floor, reach) = floor_under(scene, id, &shape)?;
    (reach <= scene.skin + SKIN_SLACK).then_some(TriggerProblem {
        entity: id,
        kind: TriggerProblemKind::UnderFeet {
            floor,
            reach,
            surface: shape.top() - reach,
            skin: scene.skin,
            stretchable: growth(&shape).is_some(),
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
    /// A capsule or cylinder lying too flat: growing it would lengthen it sideways.
    #[error(
        "this trigger's length lies flat, so it cannot be stretched upwards (stand it up or \
         give it a box collider)"
    )]
    Lying,
    /// The trigger's transform is not finite, or scaled to nothing along the axis that
    /// would be stretched.
    #[error("the trigger has no usable size or placement (a scale of 0?)")]
    Degenerate,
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

/// How [`reached_up`] grows a trigger.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Growth {
    /// A box, along its axis `k` (closest to world up), towards `sign`.
    Box { k: usize, sign: f32 },
    /// A capsule or cylinder, along its own axis, towards `sign`.
    Axis { sign: f32 },
    /// A ball, which becomes an upright capsule of the same radius.
    Ball,
}

/// How `shape` grows when it is made to reach up (`None`: a capsule or cylinder lying
/// flatter than [`STEEPEST_AXIS`]).
fn growth(shape: &Shape) -> Option<Growth> {
    let sign_of = |v: f32| if v >= 0.0 { 1.0 } else { -1.0 };
    match shape.kind {
        Kind::Box { .. } => {
            let k = (0..3)
                .max_by(|a, b| shape.axes[*a].y.abs().total_cmp(&shape.axes[*b].y.abs()))
                .unwrap_or(1);
            Some(Growth::Box {
                k,
                sign: sign_of(shape.axes[k].y),
            })
        }
        Kind::Capsule { .. } | Kind::Cylinder { .. } => {
            let a = shape.axes[1].y;
            (a.abs() >= STEEPEST_AXIS).then(|| Growth::Axis { sign: sign_of(a) })
        }
        Kind::Sphere { .. } => Some(Growth::Ball),
    }
}

/// `shape` grown by `d` metres as `how` says, its lower end staying where it is.
fn grown(shape: &Shape, how: Growth, d: f32) -> Shape {
    let mut out = *shape;
    match (how, &mut out.kind) {
        (Growth::Box { k, sign }, Kind::Box { half }) => {
            half[k] += d * 0.5;
            out.center += shape.axes[k] * (sign * d * 0.5);
        }
        (
            Growth::Axis { sign },
            Kind::Capsule { half_height, .. } | Kind::Cylinder { half_height, .. },
        ) => {
            *half_height += d * 0.5;
            out.center += shape.axes[1] * (sign * d * 0.5);
        }
        (Growth::Ball, Kind::Sphere { radius }) => {
            out.kind = Kind::Capsule {
                half_height: d * 0.5,
                radius: *radius,
            };
            out.axes = [Vec3::X, Vec3::Y, Vec3::Z];
            out.center += Vec3::Y * (d * 0.5);
        }
        _ => {}
    }
    out
}

/// The collider [`reach_up`] gives `id` (`None` when it already reaches that high). The
/// trigger grows upwards and its lower end stays where it is:
///
/// * a box along its own axis that points most nearly up, towards its upper face, so a
///   turned or tilted trigger keeps its orientation (a slab on a ramp grows away from the
///   ramp) and its width;
/// * a capsule or cylinder along its own axis (its height grows; it must stand at least
///   [`STEEPEST_AXIS`] steeply, or it would grow sideways: [`ReachUpError::Lying`]). A
///   capsule's rounded top moves up with it, so where the floor cut its cap it now has its
///   full width;
/// * a ball becomes an upright capsule of the same radius, its lower half where it was.
///
/// It grows until it sticks out `height` above the floor it lies on at its highest (or, on
/// no floor, until it is `height` tall). `meshes` as for [`check_trigger`].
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
    let (scale, rotation, translation) = world
        .live_global_transform(id)
        .matrix()
        .to_scale_rotation_translation();
    let shape =
        Shape::from_parts(&col, scale, rotation, translation).ok_or(ReachUpError::Degenerate)?;
    let how = growth(&shape).ok_or(ReachUpError::Lying)?;
    let s = scale.abs();
    // The scale the grown length is divided by, as the physics scales the collider.
    let along = match how {
        Growth::Box { k, .. } => s[k],
        Growth::Axis { .. } | Growth::Ball => s.y,
    };
    if !along.is_finite() || along < 1e-6 || s.x.max(s.z) < 1e-6 {
        return Err(ReachUpError::Degenerate);
    }
    let scene = Surroundings::of(world, meshes);
    let on_floor = matches!(
        check_with(world, id, &scene),
        Some(TriggerProblem {
            kind: TriggerProblemKind::UnderFeet { .. },
            ..
        })
    );
    let bottom = shape.bottom();
    // How high the grown trigger reaches; the floor's top is gathered under the largest
    // trigger tried, which covers every smaller one.
    let reach_of = |d: f32, top: &[(EntityId, Piece)]| {
        let g = grown(&shape, how, d);
        if on_floor {
            reach_over(&g, top).map(|(_, r)| r)
        } else {
            Some(g.top() - bottom)
        }
    };
    let top_for = |d: f32| {
        if on_floor {
            let g = grown(&shape, how, d);
            scene.floor_top(id, &g, bottom - FLOOR_BELOW, g.top() + SUNK_LIMIT)
        } else {
            Vec::new()
        }
    };
    let start = reach_of(0.0, &top_for(0.0)).unwrap_or(f32::NEG_INFINITY);
    if start >= height - 1e-4 {
        return Ok(None);
    }
    // Bracket, then bisect: the reach grows with the trigger.
    let mut hi = (height - start.max(-height)).max(1e-3);
    let mut top = top_for(hi);
    let mut tries = 0;
    while reach_of(hi, &top).is_none_or(|r| r < height) {
        hi *= 2.0;
        tries += 1;
        if tries > 30 || hi > 1e5 {
            return Err(ReachUpError::Degenerate);
        }
        top = top_for(hi);
    }
    let mut lo = 0.0f32;
    for _ in 0..48 {
        let mid = 0.5 * (lo + hi);
        if reach_of(mid, &top).is_some_and(|r| r >= height) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    // In the collider's own (unscaled) units, as the physics scales them: sizes along an
    // axis by that axis's scale, the offset by the scale in the entity's frame.
    let extra = if col.rotation.is_finite() && col.rotation.length() > 0.5 {
        col.rotation.normalize()
    } else {
        Quat::IDENTITY
    };
    let mut new = col;
    let local = hi / along;
    let (axis, extra) = match (how, col.shape) {
        (Growth::Box { k, sign }, ColliderShape::Box { half_extents }) => {
            let mut half = half_extents.abs();
            half[k] += local * 0.5;
            new.shape = ColliderShape::Box { half_extents: half };
            let mut axis = Vec3::ZERO;
            axis[k] = sign;
            (axis, extra)
        }
        (
            Growth::Axis { sign },
            ColliderShape::Capsule {
                half_height,
                radius,
            },
        ) => {
            new.shape = ColliderShape::Capsule {
                half_height: half_height.abs() + local * 0.5,
                radius,
            };
            (Vec3::Y * sign, extra)
        }
        (
            Growth::Axis { sign },
            ColliderShape::Cylinder {
                half_height,
                radius,
            },
        ) => {
            new.shape = ColliderShape::Cylinder {
                half_height: half_height.abs() + local * 0.5,
                radius,
            };
            (Vec3::Y * sign, extra)
        }
        (Growth::Ball, ColliderShape::Sphere { .. }) => {
            let Kind::Sphere { radius } = shape.kind else {
                return Err(ReachUpError::Degenerate);
            };
            // Upright in the world: the collider turns the entity's rotation back, and
            // keeps the ball's world radius (capsules scale it by the larger horizontal
            // scale, balls by the largest).
            let upright = if rotation.is_finite() {
                rotation.inverse().normalize()
            } else {
                Quat::IDENTITY
            };
            new.rotation = upright;
            new.shape = ColliderShape::Capsule {
                half_height: local * 0.5,
                radius: radius / s.x.max(s.z),
            };
            (Vec3::Y, upright)
        }
        _ => return Err(ReachUpError::Degenerate),
    };
    new.offset += (extra * axis) * (hi * 0.5) / s.max(Vec3::splat(1e-6));
    Ok(Some(new))
}

/// World up in `id`'s own frame (its world rotation undone), for
/// [`fitted_keeping_reach`].
pub fn up_in_frame_of(world: &World, id: EntityId) -> Vec3 {
    let (_, rotation, _) = world
        .live_global_transform(id)
        .matrix()
        .to_scale_rotation_translation();
    if rotation.is_finite() {
        rotation.inverse() * Vec3::Y
    } else {
        Vec3::Y
    }
}

/// The collider **Fit to mesh** gives `old` when the mesh fits in `fitted` (centred on
/// the entity): `fitted`, except that a trigger made to reach above its mesh keeps
/// reaching as high (fitting it must not quietly undo [`reach_up`]). `up` is world up in
/// the entity's frame ([`up_in_frame_of`]): a box keeps the reach along its axis closest to
/// it; a capsule or cylinder (or a ball that became a capsule) along its own axis, when
/// that is the one closest to it. The fitted shape then runs from its own lower end to
/// the old upper end.
pub fn fitted_keeping_reach(old: &Collider, fitted: ColliderShape, up: Vec3) -> Collider {
    let mut new = *old;
    new.shape = fitted;
    new.offset = Vec3::ZERO;
    if !old.is_sensor {
        return new;
    }
    let extra = if old.rotation.is_finite() && old.rotation.length() > 0.5 {
        old.rotation.normalize()
    } else {
        Quat::IDENTITY
    };
    let up = extra.inverse() * up;
    if !up.is_finite() || up.length_squared() < 1e-6 {
        return new;
    }
    let k = (0..3)
        .max_by(|a, b| up[*a].abs().total_cmp(&up[*b].abs()))
        .unwrap_or(1);
    let sign = if up[k] >= 0.0 { 1.0 } else { -1.0 };
    // How far each shape reaches from its centre along axis k (round shapes only along
    // their own axis, Y).
    let half_along = |shape: ColliderShape| match shape {
        ColliderShape::Box { half_extents } => Some(half_extents.abs()[k]),
        ColliderShape::Capsule {
            half_height,
            radius,
        } if k == 1 => Some(half_height.abs() + radius.abs()),
        ColliderShape::Cylinder { half_height, .. } if k == 1 => Some(half_height.abs()),
        ColliderShape::Sphere { radius } => Some(radius.abs()),
        _ => None,
    };
    let (Some(was), Some(end)) = (half_along(old.shape), half_along(fitted)) else {
        return new;
    };
    // The old shape along that axis, in the collider's frame.
    let centre = (extra.inverse() * old.offset)[k];
    let old_end = centre + sign * was;
    if !old_end.is_finite() || sign * old_end <= end + 1e-4 {
        return new;
    }
    // From the fitted shape's lower end to the old upper end.
    let half = (sign * old_end + end) * 0.5;
    let shape = match (old.shape, fitted) {
        (ColliderShape::Box { .. }, ColliderShape::Box { half_extents }) => {
            let mut h = half_extents;
            h[k] = half;
            ColliderShape::Box { half_extents: h }
        }
        (
            ColliderShape::Capsule { .. } | ColliderShape::Cylinder { .. },
            ColliderShape::Cylinder { radius, .. },
        ) => ColliderShape::Cylinder {
            half_height: half,
            radius,
        },
        (
            ColliderShape::Capsule { .. } | ColliderShape::Cylinder { .. },
            ColliderShape::Capsule { radius, .. } | ColliderShape::Sphere { radius },
        ) if k == 1 => ColliderShape::Capsule {
            half_height: (half - radius.abs()).max(0.0),
            radius,
        },
        _ => return new,
    };
    let mut axis = Vec3::ZERO;
    axis[k] = sign * (sign * old_end - end) * 0.5;
    new.shape = shape;
    new.offset = extra * axis;
    new
}

impl EditorCore {
    /// The tags the scripts on `id` react to (each enabled script's): its `target_tag` field (the Hazard and
    /// Collectible templates) and, on a trigger, the literal tags of its `has_tag("…")`
    /// calls (a solid body's script often asks other things about what it hits: the
    /// ground under a car).
    fn touch_targets(&self, world: &World, id: EntityId) -> Vec<String> {
        let Some(script) = world.get::<Script>(id).map(|s| (*s).clone()) else {
            return Vec::new();
        };
        let trigger = world.get::<Collider>(id).is_some_and(|c| c.is_sensor);
        let mut tags = Vec::new();
        // Every enabled script of the entity's list.
        for slot in script.slots().filter(|s| !s.disabled && !s.path.is_empty()) {
            match slot.fields.get("target_tag") {
                Some(FieldValue::Str(t)) => tags.push(t.clone()),
                Some(_) => {}
                None => {
                    if let Some(t) = self
                        .script_exports(slot.path)
                        .iter()
                        .find(|e| e.name == "target_tag")
                        .and_then(|e| e.default.as_str().map(str::to_string))
                    {
                        tags.push(t);
                    }
                }
            }
            if trigger && let Ok(source) = self.assets.read_string(slot.path) {
                tags.extend(find_lint::checked_tags(&source));
            }
        }
        tags.retain(|t| !t.is_empty());
        let mut seen = BTreeSet::new();
        tags.retain(|t| seen.insert(t.clone()));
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
    fn a_floor_made_of_a_mesh_collider_is_measured_by_its_triangles() {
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
        let top = Shape::of(&w, flush).unwrap().top();
        assert!((top - (0.01 + DEFAULT_REACH)).abs() < 1e-4, "{top}");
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
        // A trigger scaled to nothing along the axis it would grow along.
        let squashed = slab(&mut w, 0.05, 0.0);
        assert_eq!(
            reach_up(&mut w, squashed, 1.0, None),
            Err(ReachUpError::Degenerate)
        );
        // A capsule lying on its side would only grow longer.
        let log = slab(&mut w, 0.05, 0.1);
        *w.get_mut::<Transform>(log).unwrap() = Transform {
            translation: Vec3::new(4.0, 0.05, 0.0),
            rotation: Quat::from_rotation_z(std::f32::consts::FRAC_PI_2),
            ..Transform::default()
        };
        w.get_mut::<Collider>(log).unwrap().shape = ColliderShape::Capsule {
            half_height: 1.0,
            radius: 0.05,
        };
        assert_eq!(reach_up(&mut w, log, 1.0, None), Err(ReachUpError::Lying));
        w.get_mut::<Collider>(log).unwrap().is_sensor = false;
        assert_eq!(
            reach_up(&mut w, log, 1.0, None),
            Err(ReachUpError::NotATrigger(log))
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
        let fitted = fitted_keeping_reach(&reached, cube, Vec3::Y);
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
        assert_eq!(fitted_keeping_reach(&solid, cube, Vec3::Y).shape, cube);
        assert_eq!(
            fitted_keeping_reach(&Collider::default(), cube, Vec3::Y).offset,
            Vec3::ZERO
        );
    }

    /// A fixed, solid entity with a default collider of `shape` placed by `t`.
    fn solid(w: &mut World, name: &str, t: Transform, shape: ColliderShape) -> EntityId {
        let id = w.spawn_named(name);
        w.insert(id, t).unwrap();
        w.insert(
            id,
            Collider {
                shape,
                ..Collider::default()
            },
        )
        .unwrap();
        id
    }

    /// A trigger of `shape` placed by `t`.
    fn trigger(w: &mut World, t: Transform, shape: ColliderShape) -> EntityId {
        let id = w.spawn_named("Trigger");
        w.insert(id, t).unwrap();
        w.insert(
            id,
            Collider {
                shape,
                is_sensor: true,
                ..Collider::default()
            },
        )
        .unwrap();
        id
    }

    /// How far the trigger on `id` reaches above the floor it lies on.
    fn reach_of(w: &World, id: EntityId) -> Option<f32> {
        let shape = Shape::of(w, id)?;
        floor_under(&Surroundings::of(w, None), id, &shape).map(|(_, r)| r)
    }

    /// A slab of lava lying on a 15° ramp: its reach is measured square to the ramp's
    /// surface under it, not against the ramp's bounding box (whose top is a metre above).
    #[test]
    fn a_tilted_slab_on_a_ramp_is_measured_against_the_ramp() {
        let tilt = Quat::from_rotation_z(15f32.to_radians());
        let mut w = World::new();
        let ramp = solid(
            &mut w,
            "Ramp",
            Transform {
                rotation: tilt,
                scale: Vec3::new(10.0, 1.0, 6.0),
                ..Transform::default()
            },
            ColliderShape::default(),
        );
        let on_ramp = |w: &mut World, thickness: f32| {
            trigger(
                w,
                Transform {
                    translation: tilt * Vec3::new(0.0, 0.5 + thickness * 0.5, 0.0),
                    rotation: tilt,
                    scale: Vec3::new(3.0, thickness, 3.0),
                },
                ColliderShape::default(),
            )
        };
        // 1 cm thick: 1.04 cm above the ramp, measured straight up.
        let thin = on_ramp(&mut w, 0.01);
        let p = check_trigger(&w, thin, None);
        assert_eq!(floor_of(p.clone()), Some(ramp));
        let reach = under_feet(p);
        assert!(
            (reach - 0.01 / 15f32.to_radians().cos()).abs() < 1e-3,
            "{reach}"
        );
        // 10 cm thick: touched.
        let thick = on_ramp(&mut w, 0.1);
        assert_eq!(check_trigger(&w, thick, None), None);
        // Make it reach up grows it square to the ramp, keeping its lower face.
        let before = Shape::of(&w, thin).unwrap();
        assert_eq!(reach_up(&mut w, thin, DEFAULT_REACH, None), Ok(true));
        assert_eq!(check_trigger(&w, thin, None), None);
        let after = Shape::of(&w, thin).unwrap();
        let down = tilt * Vec3::NEG_Y;
        assert!((after.support(down) - before.support(down)).abs() < 1e-4);
        assert!((after.bottom() - before.bottom()).abs() < 1e-4);
        let reach = reach_of(&w, thin).unwrap();
        assert!((reach - DEFAULT_REACH).abs() < 1e-3, "{reach}");
        // Its width is untouched.
        let ColliderShape::Box { half_extents } = w.get::<Collider>(thin).unwrap().shape else {
            panic!()
        };
        assert_eq!((half_extents.x, half_extents.z), (0.5, 0.5));
    }

    /// Floors and triggers turned about the vertical axis are judged by their real
    /// outline: a corner of a diamond floor's bounding box is no floor.
    #[test]
    fn turned_floors_cover_only_their_real_outline() {
        let mut w = World::new();
        let f = floor(&mut w);
        w.get_mut::<Transform>(f).unwrap().rotation =
            Quat::from_rotation_y(std::f32::consts::FRAC_PI_4);
        let flush = |w: &mut World, x: f32, z: f32, turn: f32| {
            let id = slab(w, 0.005, 0.01);
            w.get_mut::<Transform>(id).unwrap().translation = Vec3::new(x, 0.005, z);
            w.get_mut::<Transform>(id).unwrap().rotation = Quat::from_rotation_y(turn);
            id
        };
        let middle = flush(&mut w, 0.0, 0.0, 0.0);
        assert_eq!(floor_of(check_trigger(&w, middle, None)), Some(f));
        // In the bounding box's corner, off the diamond: walked into from the side.
        let corner = flush(&mut w, 9.0, 9.0, 0.0);
        assert_eq!(check_trigger(&w, corner, None), None);
        // Near the diamond's tip, turned to fit it; turned square, a corner hangs out.
        let fits = flush(&mut w, 11.5, 0.0, std::f32::consts::FRAC_PI_4);
        assert_eq!(floor_of(check_trigger(&w, fits, None)), Some(f));
        let square = flush(&mut w, 11.5, 0.0, 0.0);
        assert_eq!(check_trigger(&w, square, None), None);
    }

    #[test]
    fn round_triggers_are_measured_by_their_round_tops() {
        let mut w = World::new();
        floor(&mut w);
        let at = |y: f32| Transform::from_translation(Vec3::new(2.0, y, 0.0));
        // A ball sunk into the floor with 1 cm of its cap above it.
        let ball = ColliderShape::Sphere { radius: 0.5 };
        let sunk = trigger(&mut w, at(0.01 + 0.01 - 0.5), ball);
        assert!((under_feet(check_trigger(&w, sunk, None)) - 0.01).abs() < 1e-4);
        // Resting on the floor: touched.
        let resting = trigger(&mut w, at(0.51), ball);
        assert_eq!(check_trigger(&w, resting, None), None);
        // A capsule lying on its side, its top 1 cm above the floor.
        let lying = trigger(
            &mut w,
            Transform {
                translation: Vec3::new(-3.0, 0.02 - 0.3, 0.0),
                rotation: Quat::from_rotation_z(std::f32::consts::FRAC_PI_2),
                ..Transform::default()
            },
            ColliderShape::Capsule {
                half_height: 1.0,
                radius: 0.3,
            },
        );
        assert!((under_feet(check_trigger(&w, lying, None)) - 0.01).abs() < 1e-4);
        // An upright cylinder pad 1 cm tall, and one 20 cm tall.
        let pad = |w: &mut World, h: f32| {
            trigger(
                w,
                at(0.01 + h * 0.5),
                ColliderShape::Cylinder {
                    half_height: h * 0.5,
                    radius: 1.0,
                },
            )
        };
        let low = pad(&mut w, 0.01);
        assert!((under_feet(check_trigger(&w, low, None)) - 0.01).abs() < 1e-4);
        let high = pad(&mut w, 0.2);
        assert_eq!(check_trigger(&w, high, None), None);
        // A ball sunk into the top of a round pillar: the pillar is its floor.
        let mut w = World::new();
        let pillar = solid(
            &mut w,
            "Pillar",
            Transform::from_translation(Vec3::new(0.0, 1.0, 0.0)),
            ColliderShape::Cylinder {
                half_height: 1.0,
                radius: 1.0,
            },
        );
        let coin = trigger(
            &mut w,
            Transform::from_translation(Vec3::new(0.2, 2.01 - 0.3, 0.0)),
            ColliderShape::Sphere { radius: 0.3 },
        );
        assert_eq!(floor_of(check_trigger(&w, coin, None)), Some(pillar));
        // Over the pillar's rim, part of it is reached from the side.
        w.get_mut::<Transform>(coin).unwrap().translation.x = 0.9;
        assert_eq!(check_trigger(&w, coin, None), None);
    }

    #[test]
    fn triggers_are_buried_only_inside_the_real_shape_of_a_turned_solid() {
        let mut w = World::new();
        let block = solid(
            &mut w,
            "Block",
            Transform {
                translation: Vec3::new(0.0, 5.0, 0.0),
                rotation: Quat::from_rotation_y(std::f32::consts::FRAC_PI_4),
                scale: Vec3::splat(2.0),
            },
            ColliderShape::default(),
        );
        let cube = |w: &mut World, x: f32| {
            trigger(
                w,
                Transform {
                    translation: Vec3::new(x, 5.0, 0.0),
                    scale: Vec3::splat(0.5),
                    ..Transform::default()
                },
                ColliderShape::default(),
            )
        };
        let inside = cube(&mut w, 0.0);
        assert_eq!(
            check_trigger(&w, inside, None).map(|p| p.kind),
            Some(TriggerProblemKind::Buried { under: block })
        );
        // Inside the turned block's bounding box, but sticking out of its sides.
        let sticking_out = cube(&mut w, 1.1);
        assert_eq!(check_trigger(&w, sticking_out, None), None);
        // A ball inside a tilted block.
        let tilted = solid(
            &mut w,
            "Tilted",
            Transform {
                translation: Vec3::new(10.0, 5.0, 0.0),
                rotation: Quat::from_rotation_z(0.5) * Quat::from_rotation_x(0.3),
                scale: Vec3::splat(2.0),
            },
            ColliderShape::default(),
        );
        let ball = trigger(
            &mut w,
            Transform::from_translation(Vec3::new(10.0, 5.0, 0.0)),
            ColliderShape::Sphere { radius: 0.9 },
        );
        assert_eq!(
            check_trigger(&w, ball, None).map(|p| p.kind),
            Some(TriggerProblemKind::Buried { under: tilted })
        );
        // Big enough to poke out through the faces: not buried.
        w.get_mut::<Collider>(ball).unwrap().shape = ColliderShape::Sphere { radius: 0.99 };
        assert!(!matches!(
            check_trigger(&w, ball, None).map(|p| p.kind),
            Some(TriggerProblemKind::Buried { .. })
        ));
    }

    /// A narrow trench in a mesh floor, between where a grid of rays would sample: the
    /// trench is a way into the trigger, so it is not judged as lying on the floor.
    #[test]
    fn a_narrow_dip_in_a_mesh_floor_is_never_missed() {
        let strip = |x0: f32, x1: f32, y: f32, base: u32| {
            (
                vec![
                    Vec3::new(x0, y, -10.0),
                    Vec3::new(x1, y, -10.0),
                    Vec3::new(x1, y, 10.0),
                    Vec3::new(x0, y, 10.0),
                ],
                vec![[base, base + 2, base + 1], [base, base + 3, base + 2]],
            )
        };
        let mesh = |parts: &[(f32, f32, f32)]| {
            let mut vertices = Vec::new();
            let mut triangles = Vec::new();
            for (x0, x1, y) in parts {
                let (v, t) = strip(*x0, *x1, *y, vertices.len() as u32);
                vertices.extend(v);
                triangles.extend(t);
            }
            MeshColliderShape::TriangleList {
                vertices: vertices.into(),
                triangles: triangles.into(),
            }
        };
        let mut w = World::default();
        // The same floor in three strips: still one floor.
        let terrain = mesh_floor(
            &mut w,
            mesh(&[(-10.0, 4.3, 0.01), (4.3, 4.35, 0.01), (4.35, 10.0, 0.01)]),
        );
        let lava = slab(&mut w, 0.0, 0.02);
        assert_eq!(floor_of(check_trigger(&w, lava, None)), Some(terrain));
        // A 5 cm trench a metre deep under the slab (which spans x 2.5 to 5.5).
        w.insert(
            terrain,
            MeshCollider {
                shape: mesh(&[(-10.0, 4.3, 0.01), (4.3, 4.35, -1.0), (4.35, 10.0, 0.01)]),
            },
        )
        .unwrap();
        assert_eq!(check_trigger(&w, lava, None), None);
        // A 5 cm dip 3 cm deep: in the window measured, it is the lowest floor point.
        w.insert(
            terrain,
            MeshCollider {
                shape: mesh(&[(-10.0, 4.3, 0.01), (4.3, 4.35, -0.02), (4.35, 10.0, 0.01)]),
            },
        )
        .unwrap();
        let reach = reach_of(&w, lava);
        assert!(reach.is_none_or(|r| r > 0.02), "{reach:?}");
        assert_eq!(check_trigger(&w, lava, None), None);
    }

    /// A trigger on an entity turned on its side: it grows along the axis that points
    /// up, and fitting it to its mesh keeps the reach along that axis.
    #[test]
    fn reach_up_and_fit_follow_the_axis_that_points_up() {
        let mut w = World::new();
        floor(&mut w);
        let lava = slab(&mut w, 0.005, 0.01);
        *w.get_mut::<Transform>(lava).unwrap() = Transform {
            translation: Vec3::new(4.0, 0.005, 0.0),
            rotation: Quat::from_rotation_x(std::f32::consts::FRAC_PI_2),
            scale: Vec3::new(3.0, 3.0, 0.01),
        };
        w.update_global_transforms();
        assert!(under_feet(check_trigger(&w, lava, None)).abs() < 1e-4);
        assert_eq!(reach_up(&mut w, lava, DEFAULT_REACH, None), Ok(true));
        assert_eq!(check_trigger(&w, lava, None), None);
        let shape = Shape::of(&w, lava).unwrap();
        assert!(shape.bottom().abs() < 1e-4, "{}", shape.bottom());
        assert!((shape.top() - (0.01 + DEFAULT_REACH)).abs() < 1e-4);
        let reached = *w.get::<Collider>(lava).unwrap();
        let ColliderShape::Box { half_extents } = reached.shape else {
            panic!()
        };
        assert_eq!((half_extents.x, half_extents.y), (0.5, 0.5));
        // World up is the entity's -Z.
        let up = up_in_frame_of(&w, lava);
        assert!((up - Vec3::NEG_Z).length() < 1e-5, "{up}");
        let cube = ColliderShape::Box {
            half_extents: Vec3::splat(0.5),
        };
        let fitted = fitted_keeping_reach(&reached, cube, up);
        assert!((fitted.offset - reached.offset).length() < 1e-4);
        let ColliderShape::Box { half_extents: kept } = fitted.shape else {
            panic!()
        };
        assert!(
            (kept - half_extents).length() < 1e-4,
            "{kept} {half_extents}"
        );
        *w.get_mut::<Collider>(lava).unwrap() = fitted;
        assert_eq!(check_trigger(&w, lava, None), None);
        // Fitted as if it were upright, the reach would be lost.
        let upright = fitted_keeping_reach(&reached, cube, Vec3::Y);
        assert_eq!(upright.shape, cube);
    }

    /// A fixed box whose top is at `top`, spanning `x0..x1` and `z0..z1`, 2 cm thick.
    fn tile(w: &mut World, name: &str, x0: f32, x1: f32, z0: f32, z1: f32, top: f32) -> EntityId {
        solid(
            w,
            name,
            Transform::from_translation(Vec3::new((x0 + x1) * 0.5, top - 0.01, (z0 + z1) * 0.5)),
            ColliderShape::Box {
                half_extents: Vec3::new((x1 - x0) * 0.5, 0.01, (z1 - z0) * 0.5),
            },
        )
    }

    /// A floor of tiles of different sizes (no single one under the whole trigger) is
    /// judged as one floor; a gap between them is a way in.
    #[test]
    fn a_floor_of_several_tiles_is_judged_as_one() {
        let mut w = World::new();
        let big = tile(&mut w, "Big", -2.0, 2.0, -5.0, 5.0, 0.01);
        tile(&mut w, "North", 2.0, 6.0, -5.0, 0.0, 0.01);
        let south = tile(&mut w, "South", 2.0, 6.0, 0.0, 5.0, 0.01);
        // Flush over the T-junction where the three meet (x 0.5..3.5).
        let lava = slab(&mut w, 0.005, 0.01);
        w.get_mut::<Transform>(lava).unwrap().translation.x = 2.0;
        let p = check_trigger(&w, lava, None);
        assert!(under_feet(p.clone()).abs() < 1e-4, "{p:?}");
        assert!(p.unwrap().fixable());
        // A 5 cm gap along the seam: walked into from below.
        w.get_mut::<Transform>(south).unwrap().translation.x += 0.05;
        w.get_mut::<Transform>(south).unwrap().scale.x = 1.0;
        let north = w
            .entities()
            .into_iter()
            .find(|id| w.name(*id) == "North")
            .unwrap();
        w.get_mut::<Transform>(north).unwrap().translation.x += 0.05;
        assert_eq!(check_trigger(&w, lava, None), None);

        // Two rugs side by side on a floor, a 1 cm slab lying on them over their seam:
        // measured against the rugs (one alone does not cover it), not against the floor
        // 2 cm below, above which it would reach 3 cm, out of the skin.
        let mut w = World::new();
        tile(&mut w, "Floor", -10.0, 10.0, -10.0, 10.0, 0.01);
        let rug = tile(&mut w, "Rug A", 0.0, 4.0, -3.0, 3.0, 0.03);
        tile(&mut w, "Rug B", 4.0, 8.0, -3.0, 3.0, 0.03);
        let lava = slab(&mut w, 0.035, 0.01);
        let p = check_trigger(&w, lava, None);
        let reach = under_feet(p.clone());
        assert!((reach - 0.01).abs() < 1e-4, "{reach}");
        assert_eq!(floor_of(p), Some(rug));
        // The part of the floor under the rugs is hidden; beside them it counts.
        w.get_mut::<Transform>(lava).unwrap().translation.z = 4.0;
        assert_eq!(
            check_trigger(&w, lava, None),
            None,
            "half over the bare floor"
        );
        let _ = big;
    }

    /// A trigger lying on a large round pillar, its corners 3 mm inside the rim between
    /// two of the 32 segments the pillar used to be measured by: it lies on the pillar.
    #[test]
    fn round_floors_are_measured_to_a_fraction_of_a_millimetre() {
        let mut w = World::new();
        let pillar = solid(
            &mut w,
            "Pillar",
            Transform {
                scale: Vec3::new(5.0, 1.0, 5.0),
                ..Transform::default()
            },
            ColliderShape::Cylinder {
                half_height: 1.0,
                radius: 1.0,
            },
        );
        // A square whose corners point half-way between the old segments.
        let half = (5.0 - 0.003) / std::f32::consts::SQRT_2;
        let lava = trigger(
            &mut w,
            Transform {
                translation: Vec3::new(0.0, 1.005, 0.0),
                rotation: Quat::from_rotation_y(5.625f32.to_radians()),
                scale: Vec3::new(2.0 * half, 0.01, 2.0 * half),
            },
            ColliderShape::default(),
        );
        let p = check_trigger(&w, lava, None);
        assert_eq!(floor_of(p.clone()), Some(pillar));
        assert!((under_feet(p) - 0.01).abs() < 1e-4);
        // 2 cm further out it hangs over the rim (more than the cover slack).
        w.get_mut::<Transform>(lava).unwrap().scale *= Vec3::new(1.006, 1.0, 1.006);
        assert_eq!(check_trigger(&w, lava, None), None);
        // A slab on top of a big ball: measured against its curve.
        let mut w = World::new();
        solid(
            &mut w,
            "Dome",
            Transform::default(),
            ColliderShape::Sphere { radius: 10.0 },
        );
        let pad = trigger(
            &mut w,
            Transform {
                translation: Vec3::new(0.0, 10.005, 0.0),
                scale: Vec3::new(0.4, 0.01, 0.4),
                ..Transform::default()
            },
            ColliderShape::default(),
        );
        // The pad's top is 1 cm above the dome's top; the dome falls away by r − √(r² −
        // 0.08) = 4 mm at its corners, so the pad reaches 1.4 cm above the curve there.
        let reach = under_feet(check_trigger(&w, pad, None));
        let expect = 0.01 + 10.0 - (100.0f32 - 0.08).sqrt();
        assert!((reach - expect).abs() < 5e-4, "{reach} vs {expect}");
    }

    #[test]
    fn triggers_are_buried_inside_round_solids_too() {
        let mut w = World::new();
        let ball = solid(
            &mut w,
            "Boulder",
            Transform::from_translation(Vec3::new(0.0, 5.0, 0.0)),
            ColliderShape::Sphere { radius: 2.0 },
        );
        let log = solid(
            &mut w,
            "Log",
            Transform {
                translation: Vec3::new(10.0, 5.0, 0.0),
                rotation: Quat::from_rotation_z(1.2) * Quat::from_rotation_x(0.4),
                ..Transform::default()
            },
            ColliderShape::Capsule {
                half_height: 2.0,
                radius: 0.6,
            },
        );
        let drum = solid(
            &mut w,
            "Drum",
            Transform {
                translation: Vec3::new(20.0, 5.0, 0.0),
                rotation: Quat::from_rotation_x(std::f32::consts::FRAC_PI_2),
                ..Transform::default()
            },
            ColliderShape::Cylinder {
                half_height: 1.0,
                radius: 1.0,
            },
        );
        let cube = |w: &mut World, at: Vec3, size: f32| {
            trigger(
                w,
                Transform {
                    translation: at,
                    scale: Vec3::splat(size),
                    ..Transform::default()
                },
                ColliderShape::default(),
            )
        };
        let buried = |w: &World, id| check_trigger(w, id, None).map(|p| p.kind);
        let in_ball = cube(&mut w, Vec3::new(0.5, 5.0, 0.0), 1.0);
        assert_eq!(
            buried(&w, in_ball),
            Some(TriggerProblemKind::Buried { under: ball })
        );
        // Its corners poke out of the ball (still inside its bounding box).
        let corner = cube(&mut w, Vec3::new(1.0, 5.6, 0.6), 1.0);
        assert_eq!(buried(&w, corner), None);
        let in_log = cube(&mut w, Vec3::new(10.0, 5.0, 0.0), 0.6);
        assert_eq!(
            buried(&w, in_log),
            Some(TriggerProblemKind::Buried { under: log })
        );
        let in_drum = cube(&mut w, Vec3::new(20.0, 5.0, 0.3), 1.0);
        assert_eq!(
            buried(&w, in_drum),
            Some(TriggerProblemKind::Buried { under: drum })
        );
        // Out through the drum's flat end (the drum lies along Z).
        w.get_mut::<Transform>(in_drum).unwrap().translation.z = 0.7;
        assert_eq!(buried(&w, in_drum), None);
        // Within the contact margin of the surface it is still touched (it is sunk into
        // the boulder's top instead).
        let flush = trigger(
            &mut w,
            Transform::from_translation(Vec3::new(0.0, 5.0, 0.0)),
            ColliderShape::Sphere { radius: 1.99 },
        );
        assert!(!matches!(
            buried(&w, flush),
            Some(TriggerProblemKind::Buried { .. })
        ));
    }

    /// Upright pads, tilted capsules and balls reach up by growing their height; a lying
    /// capsule says why it cannot.
    #[test]
    fn round_triggers_reach_up_along_their_axis() {
        let mut w = World::new();
        floor(&mut w);
        // A cylinder pad 1 cm tall, and a capsule tilted 30° with 1 cm of its cap out.
        let pad = trigger(
            &mut w,
            Transform::from_translation(Vec3::new(2.0, 0.015, 0.0)),
            ColliderShape::Cylinder {
                half_height: 0.005,
                radius: 1.0,
            },
        );
        let tilt = Quat::from_rotation_z(30f32.to_radians());
        let capsule = ColliderShape::Capsule {
            half_height: 0.5,
            radius: 0.3,
        };
        let top_of = |w: &World, id| Shape::of(w, id).unwrap().top();
        let leaning = trigger(
            &mut w,
            Transform {
                translation: Vec3::new(-3.0, 0.0, 0.0),
                rotation: tilt,
                ..Transform::default()
            },
            capsule,
        );
        let sink = top_of(&w, leaning) - 0.02;
        w.get_mut::<Transform>(leaning).unwrap().translation.y -= sink;
        // A ball on a turned entity, its cap 1 cm out.
        let ball = trigger(
            &mut w,
            Transform {
                translation: Vec3::new(0.0, 0.02 - 0.4, 3.0),
                rotation: Quat::from_rotation_x(0.7),
                ..Transform::default()
            },
            ColliderShape::Sphere { radius: 0.4 },
        );
        for id in [pad, leaning, ball] {
            let p = check_trigger(&w, id, None).unwrap();
            assert!(p.fixable(), "{p:?}");
            let before = Shape::of(&w, id).unwrap();
            assert_eq!(reach_up(&mut w, id, DEFAULT_REACH, None), Ok(true));
            assert_eq!(check_trigger(&w, id, None), None);
            let after = Shape::of(&w, id).unwrap();
            assert!(
                (after.bottom() - before.bottom()).abs() < 1e-4,
                "{id}: bottom moved"
            );
            let reach = reach_of(&w, id).unwrap();
            assert!((reach - DEFAULT_REACH).abs() < 1e-3, "{id}: {reach}");
            // Its width is kept.
            let width = |s: &Shape| s.support(Vec3::X) + s.support(Vec3::NEG_X);
            assert!((width(&after) - width(&before)).abs() < 0.2, "{id}");
        }
        assert!(matches!(
            w.get::<Collider>(pad).unwrap().shape,
            ColliderShape::Cylinder { radius: 1.0, .. }
        ));
        // The ball became an upright capsule of the same radius.
        let became = Shape::of(&w, ball).unwrap();
        assert!(matches!(became.kind, Kind::Capsule { radius, .. } if (radius - 0.4).abs() < 1e-5));
        assert!((became.axes[1] - Vec3::Y).length() < 1e-5);

        // Fit to mesh keeps the reach of the pad and of the former ball.
        for (id, mesh) in [
            (
                pad,
                ColliderShape::Cylinder {
                    half_height: 0.005,
                    radius: 1.0,
                },
            ),
            (ball, ColliderShape::Sphere { radius: 0.4 }),
        ] {
            let reached = *w.get::<Collider>(id).unwrap();
            let up = up_in_frame_of(&w, id);
            let fitted = fitted_keeping_reach(&reached, mesh, up);
            let top = top_of(&w, id);
            *w.get_mut::<Collider>(id).unwrap() = fitted;
            assert!((top_of(&w, id) - top).abs() < 1e-4, "{id}: {fitted:?}");
            assert_eq!(check_trigger(&w, id, None), None);
        }

        // Lying on its side, a capsule cannot reach up: no button, and a reason.
        let lying = trigger(
            &mut w,
            Transform {
                translation: Vec3::new(-3.0, 0.02 - 0.3, 5.0),
                rotation: Quat::from_rotation_z(std::f32::consts::FRAC_PI_2),
                ..Transform::default()
            },
            capsule,
        );
        let p = check_trigger(&w, lying, None).unwrap();
        assert!(!p.fixable());
        assert!(p.message(&w).contains("stand it up"), "{}", p.message(&w));
        assert_eq!(
            reach_up(&mut w, lying, DEFAULT_REACH, None),
            Err(ReachUpError::Lying)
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
