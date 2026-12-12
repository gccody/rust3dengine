//! Parametric blockout pieces: generating stairs, ramps and walls with an
//! opening from a
//! [`Blockout`] component, and regenerating them when a parameter changes.
//!
//! A piece is a root entity (placement, static rigid body, the component)
//! with generated child parts tagged [`BLOCKOUT_PART_TAG`]. Regeneration
//! reuses the existing part entities where it can (stable ids keep undo
//! steps small and selections valid), keeps the material and collider
//! settings a designer gave the first part, and never touches untagged
//! children. The geometry rules are plain functions ([`part_specs`]) so
//! they can be tested without a world.
//!
//! Parameters only mean something together with their parts, so every
//! edit that changes or adds a [`Blockout`] (inspector, reset, paste, Add
//! Component, RPC component and entity methods) rebuilds the parts in the
//! same undo step ([`sync_pieces`]); a piece that cannot be rebuilt (a
//! member of a linked prefab instance) keeps its previous parameters.

use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::prefab::membership_of;
use ember_runtime::core::{
    BLOCKOUT_PART_TAG, Blockout, BlockoutPivot, BlockoutShape, BodyType, Collider, ColliderShape,
    EntityId, Material, MeshCollider, MeshColliderShape, MeshRenderer, MeshSource, Name, Primitive,
    RigidBody, Tags, Transform, World,
};

use super::{EditorCore, EditorResult, invalid};
use crate::history::Snapshot;

pub use ember_runtime::core::blockout::MAX_STEPS;

/// Steepest ramp (degrees).
pub const MAX_RAMP_DEGREES: f32 = 80.0;

/// The built-in shader of the blockout grid material
/// ([`grid_material`]).
pub const GRID_SHADER: &str = "builtin:grid";

/// The default greybox material: a light grey with the world-aligned
/// metre grid of the `grid` shader preset, so walls, floors, ramps and
/// steps all show the same 1 m squares however they are sized (what
/// ProBuilder's and Unreal's prototype grids do). `grey` is the base
/// brightness.
pub fn grid_material(grey: f32) -> Material {
    let mut m = Material::color(Vec3::splat(grey));
    m.roughness = 0.9;
    m.shader = Some(GRID_SHADER.to_string());
    m
}

/// One generated part: a primitive scaled and placed in the piece's space.
#[derive(Clone, Debug, PartialEq)]
pub struct PartSpec {
    /// Entity name.
    pub name: String,
    /// Local transform (scale = the part's size).
    pub transform: Transform,
    /// The part's mesh: a unit cube, or a unit wedge for ramps.
    pub mesh: Primitive,
}

fn check(name: &str, v: f32, lo: f32, hi: f32) -> Result<(), String> {
    if v.is_finite() && (lo..=hi).contains(&v) {
        Ok(())
    } else {
        Err(format!("{name} must be within {lo}..={hi} (got {v})"))
    }
}

/// Checks a shape's parameters against sane bounds.
pub fn validate(shape: &BlockoutShape) -> Result<(), String> {
    match *shape {
        BlockoutShape::Stairs {
            height,
            length,
            width,
            steps,
        } => {
            if steps > MAX_STEPS {
                return Err(format!(
                    "steps must be within 0..={MAX_STEPS} (0: from the height; got {steps})"
                ));
            }
            check("height", height, 0.01, 100.0)?;
            check("length", length, 0.01, 1000.0)?;
            check("width", width, 0.01, 1000.0)?;
            let run = length / shape.step_count() as f32;
            if run < 0.005 {
                return Err(format!(
                    "{} steps over {length} m leave no room for a tread; use fewer steps or a longer flight",
                    shape.step_count()
                ));
            }
            Ok(())
        }
        BlockoutShape::Ramp {
            height,
            length,
            width,
        } => {
            check("height", height, 0.01, 100.0)?;
            check("length", length, 0.05, 1000.0)?;
            check("width", width, 0.01, 1000.0)?;
            let angle = (height / length).atan().to_degrees();
            if angle > MAX_RAMP_DEGREES + 1e-3 {
                return Err(format!(
                    "a ramp {height} m high over {length} m is {angle:.1}° steep; keep it at most {MAX_RAMP_DEGREES}° (make it longer or use stairs)"
                ));
            }
            Ok(())
        }
        BlockoutShape::Platform {
            width,
            depth,
            height,
        } => {
            check("width", width, 0.01, 1000.0)?;
            check("depth", depth, 0.01, 1000.0)?;
            check("height", height, 0.01, 100.0)
        }
        BlockoutShape::Pillar {
            width,
            depth,
            height,
            ..
        } => {
            check("width", width, 0.01, 100.0)?;
            check("depth", depth, 0.01, 100.0)?;
            check("height", height, 0.01, 1000.0)
        }
        BlockoutShape::Wall {
            length,
            height,
            thickness,
            opening_width,
            opening_height,
            sill,
            offset,
        } => {
            check("length", length, 0.1, 1000.0)?;
            check("height", height, 0.1, 100.0)?;
            check("thickness", thickness, 0.01, 10.0)?;
            check("opening_width", opening_width, 0.0, length)?;
            check("opening_height", opening_height, 0.0, height)?;
            check("sill", sill, 0.0, height)?;
            check("offset", offset, -length, length)?;
            if opening_width > 0.0 && opening_height > 0.0 {
                if sill + opening_height > height + FIT_EPSILON {
                    return Err(format!(
                        "the opening ({sill} + {opening_height} high) must fit in the wall's height {height}"
                    ));
                }
                if offset.abs() + opening_width * 0.5 > length * 0.5 + FIT_EPSILON {
                    return Err(format!(
                        "the opening ({opening_width} wide at offset {offset}) must fit in the wall's length {length}"
                    ));
                }
                if length - opening_width < MIN_WALL_MARGIN - FIT_EPSILON
                    && height - opening_height < MIN_WALL_MARGIN - FIT_EPSILON
                {
                    return Err(format!(
                        "the opening ({opening_width} × {opening_height}) leaves no wall: keep at least {MIN_WALL_MARGIN} m of wall beside or above it"
                    ));
                }
            }
            Ok(())
        }
    }
}

/// The least wall (metres) beside or above/below an opening, so a wall
/// always has at least one part to see and pick.
pub const MIN_WALL_MARGIN: f32 = 0.05;

/// `v` within `lo..=hi`, or `fallback` (also bounded) when `v` is not a
/// number. Unlike `f32::clamp` it never panics, whatever the bounds (an
/// empty range gives `hi`).
fn bounded(v: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    let v = if v.is_finite() { v } else { fallback };
    v.max(lo).min(hi)
}

/// A shape every parameter of which is a finite number within the bounds
/// [`validate`] checks: non-numbers become the kind's defaults, values out
/// of range are pulled in, and a wall's opening is fitted
/// ([`fit_opening`]). Scenes and prefabs are repaired with it on load
/// ([`repair_pieces`]).
pub fn sanitize(shape: BlockoutShape) -> BlockoutShape {
    match shape {
        BlockoutShape::Stairs {
            height,
            length,
            width,
            steps,
        } => {
            let height = bounded(height, 0.01, 100.0, 1.2);
            let length = bounded(length, 0.01, 1000.0, 2.4);
            // Never more steps than leave a 5 mm tread.
            let most = ((length / 0.005).floor() as u32).clamp(1, MAX_STEPS);
            let steps = steps.min(MAX_STEPS);
            let shape = BlockoutShape::Stairs {
                height,
                length,
                width: bounded(width, 0.01, 1000.0, 2.0),
                steps,
            };
            if shape.step_count() > most {
                BlockoutShape::Stairs {
                    height,
                    length,
                    width: bounded(width, 0.01, 1000.0, 2.0),
                    steps: most,
                }
            } else {
                shape
            }
        }
        BlockoutShape::Ramp {
            height,
            length,
            width,
        } => {
            let length = bounded(length, 0.05, 1000.0, 4.0);
            let steepest = length * MAX_RAMP_DEGREES.to_radians().tan();
            BlockoutShape::Ramp {
                height: bounded(height, 0.01, 100.0_f32.min(steepest), 1.0),
                length,
                width: bounded(width, 0.01, 1000.0, 2.0),
            }
        }
        wall @ BlockoutShape::Wall { .. } => fit_opening(wall),
        BlockoutShape::Platform {
            width,
            depth,
            height,
        } => BlockoutShape::Platform {
            width: bounded(width, 0.01, 1000.0, 4.0),
            depth: bounded(depth, 0.01, 1000.0, 4.0),
            height: bounded(height, 0.01, 100.0, 0.5),
        },
        BlockoutShape::Pillar {
            width,
            depth,
            height,
            round,
        } => BlockoutShape::Pillar {
            width: bounded(width, 0.01, 100.0, 0.5),
            depth: bounded(depth, 0.01, 100.0, 0.5),
            height: bounded(height, 0.01, 1000.0, 3.0),
            round,
        },
    }
}

/// Repairs the [`Blockout`] parameters of every piece in `world` that
/// [`validate`] rejects (a hand-edited or damaged scene file), with
/// [`sanitize`]. The parts are left as they are (they are what the game
/// uses); the next edit of the piece rebuilds them. Returns a warning per
/// repaired piece.
pub fn repair_pieces(world: &mut World) -> Vec<String> {
    let mut warnings = Vec::new();
    for id in world.entities() {
        let Some(piece) = world.get::<Blockout>(id).map(|b| *b) else {
            continue;
        };
        if let Err(e) = validate(&piece.shape) {
            let fixed = Blockout {
                shape: sanitize(piece.shape),
                ..piece
            };
            if world.insert(id, fixed).is_ok() {
                warnings.push(format!(
                    "blockout piece `{}` ({id}) had invalid parameters ({e}); they were reset to buildable values",
                    world.name(id)
                ));
            }
        }
    }
    warnings
}

/// A wall with its opening slid (and, only when it is bigger than the
/// wall, shrunk) so it fits inside the wall; other shapes unchanged. What
/// the inspector and the resize handles apply after every change, so a
/// smaller wall never becomes unbuildable: the opening keeps its size and
/// moves down or sideways first (raising the sill of a tall window stops
/// at the top of the wall instead of eating the window), and an opening
/// as big as the wall is lowered to keep [`MIN_WALL_MARGIN`] of wall above
/// it. Non-numbers become the default door wall's values; it never panics.
pub fn fit_opening(shape: BlockoutShape) -> BlockoutShape {
    match shape {
        BlockoutShape::Wall {
            length,
            height,
            thickness,
            opening_width,
            opening_height,
            sill,
            offset,
        } => {
            let length = bounded(length, 0.1, 1000.0, 4.0);
            let height = bounded(height, 0.1, 100.0, 3.0);
            let thickness = bounded(thickness, 0.01, 10.0, 0.2);
            let opening_width = bounded(opening_width, 0.0, length, DOOR_WIDTH);
            let mut opening_height = bounded(opening_height, 0.0, height, DOOR_HEIGHT);
            if opening_width > 0.0
                && opening_height > 0.0
                && length - opening_width < MIN_WALL_MARGIN
                && height - opening_height < MIN_WALL_MARGIN
            {
                opening_height = height - MIN_WALL_MARGIN;
            }
            let sill = bounded(sill, 0.0, height - opening_height, 0.0);
            let room = (length - opening_width) * 0.5;
            BlockoutShape::Wall {
                length,
                height,
                thickness,
                opening_width,
                opening_height,
                sill,
                offset: bounded(offset, -room, room, 0.0),
            }
        }
        other => other,
    }
}

/// The default doorway's width and height (see
/// [`BlockoutShape::DEFAULT_DOOR_WALL`]).
const DOOR_WIDTH: f32 = 1.2;
const DOOR_HEIGHT: f32 = 2.3;

/// Slack for "the opening fits in the wall" (rounding of typed values).
const FIT_EPSILON: f32 = 1e-4;

/// Parts thinner than this are left out (an opening at the wall's end has
/// no wall beside it).
const MIN_PART: f32 = 1e-3;

/// One box of a wall: `name`, spanning `x0..x1` and `y0..y1`, `thickness`
/// deep and centred on z = 0; `None` when it is too thin to exist.
fn wall_box(name: &str, x0: f32, x1: f32, y0: f32, y1: f32, thickness: f32) -> Option<PartSpec> {
    if x1 - x0 < MIN_PART || y1 - y0 < MIN_PART {
        return None;
    }
    let mut t = Transform::from_translation(Vec3::new((x0 + x1) * 0.5, (y0 + y1) * 0.5, 0.0));
    t.scale = Vec3::new(x1 - x0, y1 - y0, thickness);
    Some(PartSpec {
        name: name.into(),
        transform: t,
        mesh: Primitive::Cube,
    })
}

/// The parts a piece consists of, in its local space. Stairs and ramps
/// rise towards +Z from the ground (`y = 0`), starting at the origin with
/// [`BlockoutPivot::LowEdge`] or centred on it with
/// [`BlockoutPivot::Center`]; walls are centred along X and Z and stand on
/// `y = 0`.
pub fn piece_specs(piece: &Blockout) -> Result<Vec<PartSpec>, String> {
    let z0 = pivot_offset(piece);
    let mut specs = part_specs(&piece.shape)?;
    for s in &mut specs {
        s.transform.translation.z += z0;
    }
    Ok(specs)
}

/// Where (local Z) a stair or ramp piece's low edge is relative to its
/// origin: 0 with the low-edge pivot, minus half the length when centred;
/// 0 for walls.
pub fn pivot_offset(piece: &Blockout) -> f32 {
    match (piece.pivot, piece.shape) {
        (BlockoutPivot::Center, BlockoutShape::Stairs { length, .. })
        | (BlockoutPivot::Center, BlockoutShape::Ramp { length, .. }) => -length * 0.5,
        _ => 0.0,
    }
}

/// The parts a shape consists of with the low-edge pivot (see
/// [`piece_specs`]).
pub fn part_specs(shape: &BlockoutShape) -> Result<Vec<PartSpec>, String> {
    validate(shape)?;
    Ok(match *shape {
        BlockoutShape::Stairs { width, .. } => {
            // Solid steps from the ground up, so the flight has no gaps a
            // character could fall into and every tread is a box top.
            let n = shape.step_count();
            let (rise, run) = (shape.step_rise(), shape.step_run());
            (0..n)
                .map(|i| {
                    let h = rise * (i + 1) as f32;
                    let mut t = Transform::from_translation(Vec3::new(
                        0.0,
                        h * 0.5,
                        run * (i as f32 + 0.5),
                    ));
                    t.scale = Vec3::new(width, h, run);
                    PartSpec {
                        name: format!("Step {}", i + 1),
                        transform: t,
                        mesh: Primitive::Cube,
                    }
                })
                .collect()
        }
        BlockoutShape::Ramp {
            height,
            length,
            width,
        } => {
            // One solid wedge: its slope starts on the ground at z = 0 and
            // ends in a vertical face at the far end, so the high edge
            // lines up exactly with the edge of what it leads onto.
            let mut t = Transform::from_translation(Vec3::new(0.0, height * 0.5, length * 0.5));
            t.scale = Vec3::new(width, height, length);
            vec![PartSpec {
                name: "Slope".into(),
                transform: t,
                mesh: Primitive::Wedge,
            }]
        }
        BlockoutShape::Platform {
            width,
            depth,
            height,
        } => {
            let mut t = Transform::from_translation(Vec3::new(0.0, height * 0.5, 0.0));
            t.scale = Vec3::new(width, height, depth);
            vec![PartSpec {
                name: "Deck".into(),
                transform: t,
                mesh: Primitive::Cube,
            }]
        }
        BlockoutShape::Pillar {
            width,
            depth,
            height,
            round,
        } => {
            // One part: a unit cube or cylinder scaled to the size (the
            // grid material stays a metre grid at any size).
            let mut t = Transform::from_translation(Vec3::new(0.0, height * 0.5, 0.0));
            t.scale = Vec3::new(width, height, depth);
            vec![PartSpec {
                name: "Column".into(),
                transform: t,
                mesh: if round {
                    Primitive::Cylinder
                } else {
                    Primitive::Cube
                },
            }]
        }
        BlockoutShape::Wall {
            length,
            height,
            thickness,
            opening_width,
            opening_height,
            sill,
            offset,
        } => {
            let (l, r) = (-length * 0.5, length * 0.5);
            if opening_width < MIN_PART || opening_height < MIN_PART {
                return Ok(wall_box("Wall", l, r, 0.0, height, thickness)
                    .into_iter()
                    .collect());
            }
            // Full-height pieces either side of the opening, the lintel
            // above it and (for a window) the wall below it: plain boxes,
            // so each is a simple collider and the opening is walkable.
            let (o0, o1) = (offset - opening_width * 0.5, offset + opening_width * 0.5);
            let top = (sill + opening_height).min(height);
            [
                wall_box("Wall Left", l, o0, 0.0, height, thickness),
                wall_box("Wall Right", o1, r, 0.0, height, thickness),
                wall_box("Lintel", o0, o1, top, height, thickness),
                wall_box("Sill", o0, o1, 0.0, sill, thickness),
            ]
            .into_iter()
            .flatten()
            .collect()
        }
    })
}

/// Default display name of a new piece.
pub fn piece_name(shape: &BlockoutShape) -> &'static str {
    match shape {
        BlockoutShape::Stairs { .. } => "Stairs",
        BlockoutShape::Ramp { .. } => "Ramp",
        BlockoutShape::Wall { .. } => "Wall",
        BlockoutShape::Platform { .. } => "Platform",
        BlockoutShape::Pillar { .. } => "Pillar",
    }
}

fn is_part(world: &World, id: EntityId) -> bool {
    world
        .get::<Tags>(id)
        .is_some_and(|t| t.contains(BLOCKOUT_PART_TAG))
}

/// The generated parts of a piece, in hierarchy order.
pub fn parts(world: &World, id: EntityId) -> Vec<EntityId> {
    world
        .children_ordered(id)
        .into_iter()
        .filter(|c| is_part(world, *c))
        .collect()
}

/// Rebuilds the parts of the blockout piece `id` from its [`Blockout`]
/// component. Returns the parts. Refuses members of linked prefab
/// instances (their structure belongs to the prefab).
pub fn regenerate(world: &mut World, id: EntityId) -> Result<Vec<EntityId>, String> {
    let piece = world
        .get::<Blockout>(id)
        .map(|b| *b)
        .ok_or_else(|| format!("entity {id} is not a blockout piece"))?;
    let specs = piece_specs(&piece)?;
    let old = parts(world, id);
    if membership_of(world, id).is_some() || old.iter().any(|p| membership_of(world, *p).is_some())
    {
        return Err(format!(
            "`{}` is part of a linked prefab instance; edit the prefab or unpack the instance to change its shape",
            world.name(id)
        ));
    }
    // The first part is the template: its look and collider settings carry
    // over to every part.
    let renderer = old
        .first()
        .and_then(|p| world.get::<MeshRenderer>(*p).map(|m| (*m).clone()))
        .unwrap_or_else(default_renderer);
    let collider = old
        .first()
        .and_then(|p| world.get::<Collider>(*p).map(|c| *c))
        .map(|c| Collider {
            shape: ColliderShape::default(),
            offset: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            ..c
        })
        .unwrap_or_default();
    for extra in old.iter().skip(specs.len()) {
        // Things placed on a part that goes away (a lamp on the top step)
        // stay where they are, now under the piece itself.
        for child in world.children_ordered(*extra) {
            world
                .set_parent_keep_world(child, Some(id))
                .map_err(|e| e.to_string())?;
        }
        world.despawn(*extra).map_err(|e| e.to_string())?;
    }
    let mut out = Vec::with_capacity(specs.len());
    for (i, spec) in specs.into_iter().enumerate() {
        let part = match old.get(i) {
            Some(p) => *p,
            None => {
                let p = world.spawn();
                world
                    .insert(p, Tags(vec![BLOCKOUT_PART_TAG.to_string()]))
                    .map_err(|e| e.to_string())?;
                world.set_parent(p, Some(id)).map_err(|e| e.to_string())?;
                p
            }
        };
        let mut look = renderer.clone();
        look.mesh = MeshSource::Primitive(spec.mesh);
        let ins = |w: &mut World| -> Result<(), ember_runtime::core::WorldError> {
            w.insert(part, Name(spec.name.clone()))?;
            w.insert(part, spec.transform)?;
            w.insert(part, look)?;
            w.insert(part, collider)?;
            // A wedge or a round column collides as its exact convex
            // hull (also when scaled to an oval); boxes use the collider's
            // own (default box) shape.
            if matches!(spec.mesh, Primitive::Wedge | Primitive::Cylinder) {
                w.insert(
                    part,
                    MeshCollider {
                        shape: MeshColliderShape::ConvexHull {
                            mesh: MeshSource::Primitive(spec.mesh),
                        },
                    },
                )?;
            } else if w.has::<MeshCollider>(part) {
                w.remove::<MeshCollider>(part);
            }
            Ok(())
        };
        ins(world).map_err(|e| e.to_string())?;
        out.push(part);
    }
    world.update_global_transforms();
    Ok(out)
}

/// Do the parts of piece `id` match what `shape` generates (count and
/// placement)? Pieces copied, pasted or instantiated together with their
/// parts need no rebuild.
pub fn parts_match(world: &World, id: EntityId, piece: &Blockout) -> bool {
    let Ok(specs) = piece_specs(piece) else {
        return false;
    };
    let parts = parts(world, id);
    parts.len() == specs.len()
        && parts.iter().zip(&specs).all(|(p, spec)| {
            world.get::<Transform>(*p).is_some_and(|t| {
                t.translation.abs_diff_eq(spec.transform.translation, 1e-4)
                    && t.scale.abs_diff_eq(spec.transform.scale, 1e-4)
                    && t.rotation.abs_diff_eq(spec.transform.rotation, 1e-4)
            }) && world
                .get::<MeshRenderer>(*p)
                .is_some_and(|m| m.mesh == MeshSource::Primitive(spec.mesh))
        })
}

/// After an edit from `before` to the current `world` (captured as
/// `after`): rebuilds the parts of every piece whose [`Blockout`] the edit
/// added or changed and whose parts no longer match. Returns how many
/// pieces were rebuilt and the pieces that could not be (with the reason;
/// the world is unchanged for them).
pub(crate) fn sync_pieces(
    world: &mut World,
    before: &Snapshot,
    after: &Snapshot,
) -> (usize, Vec<(EntityId, String)>) {
    let mut rebuilt = 0;
    let mut failed = Vec::new();
    for (id, rec) in &after.records {
        let Some(b) = rec.blockout else {
            continue;
        };
        if before.records.get(id).and_then(|r| r.blockout) == Some(b) || parts_match(world, *id, &b)
        {
            continue;
        }
        match regenerate(world, *id) {
            Ok(_) => rebuilt += 1,
            Err(e) => failed.push((*id, e)),
        }
    }
    (rebuilt, failed)
}

/// Puts back the [`Blockout`] piece `id` had in `before` (removing the
/// component if it had none), after its parts could not be rebuilt.
pub(crate) fn restore_piece(world: &mut World, id: EntityId, before: &Snapshot) {
    put_back(world, id, before.records.get(&id).and_then(|r| r.blockout));
}

fn put_back(world: &mut World, id: EntityId, previous: Option<Blockout>) {
    match previous {
        Some(b) => {
            let _ = world.insert(id, b);
        }
        None => {
            let _ = world.remove::<Blockout>(id);
        }
    }
}

fn default_renderer() -> MeshRenderer {
    MeshRenderer::primitive(Primitive::Cube, grid_material(0.6))
}

impl EditorCore {
    /// Rebuilds the parts of the pieces `ids` (the inspector's live
    /// preview while a long edit is open). A piece that cannot be rebuilt
    /// gets back the parameters it had when the long edit began, so its
    /// parameters always describe its parts. Returns the errors.
    pub fn regenerate_blockouts(&mut self, ids: &[EntityId]) -> Vec<String> {
        let mut errors = Vec::new();
        for &id in ids {
            let world = self.active_world_mut();
            if !world.has::<Blockout>(id) {
                continue;
            }
            if let Err(e) = regenerate(world, id) {
                if let Some((_, before)) = &self.pending {
                    let previous = before.records.get(&id).and_then(|r| r.blockout);
                    put_back(self.active_world_mut(), id, previous);
                }
                errors.push(e);
            }
        }
        errors
    }

    /// Creates a parametric blockout piece (one undo step): a static root at
    /// `transform` (under `parent`, keeping the world placement) with its
    /// generated parts. Stairs and ramps get the low-edge pivot: they start
    /// climbing at `transform`'s position. Returns the root.
    pub fn create_blockout(
        &mut self,
        shape: BlockoutShape,
        parent: Option<EntityId>,
        transform: Transform,
    ) -> EditorResult<EntityId> {
        self.create_blockout_with(Blockout::new(shape), parent, transform, None)
    }

    /// [`EditorCore::create_blockout`] with an explicit pivot.
    pub fn create_blockout_piece(
        &mut self,
        piece: Blockout,
        parent: Option<EntityId>,
        transform: Transform,
    ) -> EditorResult<EntityId> {
        self.create_blockout_with(piece, parent, transform, None)
    }

    /// [`EditorCore::create_blockout_piece`]; with `nest` the piece is
    /// placed there instead of under `parent` and gets a unique name
    /// (`Stairs (2)`).
    pub(crate) fn create_blockout_with(
        &mut self,
        piece: Blockout,
        parent: Option<EntityId>,
        transform: Transform,
        nest: Option<super::placement::Nest>,
    ) -> EditorResult<EntityId> {
        validate(&piece.shape).map_err(invalid)?;
        if !(transform.translation.is_finite()
            && transform.rotation.is_finite()
            && transform.scale.is_finite())
        {
            return Err(invalid("the placement must be finite"));
        }
        if let Some(p) = parent
            && !self.active_world().contains(p)
        {
            return Err(invalid(format!("entity {p} does not exist")));
        }
        let name = piece_name(&piece.shape);
        self.edit(&format!("Create {name}"), |w, _| {
            let root = match nest {
                Some(_) => w.spawn_named(super::unique_instance_name(w, name)),
                None => w.spawn_named(name),
            };
            let fail = |e: ember_runtime::core::WorldError| invalid(e.to_string());
            w.insert(root, transform).map_err(fail)?;
            w.insert(root, piece).map_err(fail)?;
            w.insert(
                root,
                RigidBody {
                    body_type: BodyType::Fixed,
                    ..RigidBody::default()
                },
            )
            .map_err(fail)?;
            regenerate(w, root).map_err(invalid)?;
            if let Some(p) = parent {
                w.set_parent_keep_world(root, Some(p)).map_err(fail)?;
            }
            if let Some(n) = nest {
                super::placement::apply_nest(w, root, n).map_err(fail)?;
            }
            Ok(root)
        })
    }

    /// Changes the shape of a blockout piece (keeping its pivot) and
    /// regenerates its parts, as one undo step.
    pub fn set_blockout(&mut self, id: EntityId, shape: BlockoutShape) -> EditorResult<()> {
        validate(&shape).map_err(invalid)?;
        let world = self.active_world();
        let Some(piece) = world.get::<Blockout>(id).map(|b| *b) else {
            return Err(invalid(format!("entity {id} is not a blockout piece")));
        };
        let label = format!("Edit {}", world.name(id));
        self.edit(&label, |w, _| {
            w.insert(id, Blockout { shape, ..piece })
                .map_err(|e| invalid(e.to_string()))?;
            regenerate(w, id).map_err(invalid)?;
            Ok(())
        })
    }

    /// Changes where a stair or ramp piece's origin is (one undo step)
    /// without moving its geometry: the entity moves by the difference.
    pub fn set_blockout_pivot(&mut self, id: EntityId, pivot: BlockoutPivot) -> EditorResult<()> {
        let world = self.active_world();
        let Some(piece) = world.get::<Blockout>(id).map(|b| *b) else {
            return Err(invalid(format!("entity {id} is not a blockout piece")));
        };
        if piece.pivot == pivot {
            return Ok(());
        }
        let label = format!("Change pivot of {}", world.name(id));
        self.edit(&label, |w, _| {
            let moved = Blockout { pivot, ..piece };
            move_keeping_geometry(w, id, &piece, &moved);
            w.insert(id, moved).map_err(|e| invalid(e.to_string()))?;
            regenerate(w, id).map_err(invalid)?;
            Ok(())
        })
    }
}

/// How far (in the piece's own unrotated, unscaled space) its origin
/// moves when it changes from `before` to `after` with its geometry kept
/// in place: the difference of their [`pivot_offset`]s.
pub fn pivot_shift(before: &Blockout, after: &Blockout) -> Vec3 {
    Vec3::new(0.0, 0.0, pivot_offset(before) - pivot_offset(after))
}

/// `t` moved by a [`pivot_shift`] (applied in its rotated, scaled frame).
pub fn shifted(mut t: Transform, shift: Vec3) -> Transform {
    t.translation += t.rotation * (t.scale * shift);
    t
}

/// Moves piece `id` so its geometry stays in place when it changes from
/// `before` to `after` (a new pivot).
pub(crate) fn move_keeping_geometry(
    world: &mut World,
    id: EntityId,
    before: &Blockout,
    after: &Blockout,
) {
    let shift = pivot_shift(before, after);
    if shift == Vec3::ZERO {
        return;
    }
    if let Some(t) = world.get::<Transform>(id).map(|t| *t) {
        let _ = world.insert(id, shifted(t, shift));
    }
}

/// A side of a blockout piece in its local axes, for extruding a new piece
/// out of it ([`extruded_piece`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtrudeSide {
    /// The +X side (a wall's far end).
    PosX,
    /// The -X side.
    NegX,
    /// The top.
    Top,
    /// The +Z side (the high end of a ramp or stair flight).
    PosZ,
    /// The -Z side (the low end of a ramp or stair flight).
    NegZ,
}

impl ExtrudeSide {
    /// Every side.
    pub const ALL: [ExtrudeSide; 5] = [
        ExtrudeSide::PosX,
        ExtrudeSide::NegX,
        ExtrudeSide::Top,
        ExtrudeSide::PosZ,
        ExtrudeSide::NegZ,
    ];

    /// The name used by the RPC API (`"+x"`, `"-x"`, `"top"`, `"+z"`, `"-z"`).
    pub fn name(self) -> &'static str {
        match self {
            ExtrudeSide::PosX => "+x",
            ExtrudeSide::NegX => "-x",
            ExtrudeSide::Top => "top",
            ExtrudeSide::PosZ => "+z",
            ExtrudeSide::NegZ => "-z",
        }
    }

    /// Parses [`ExtrudeSide::name`].
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|x| x.name() == s.trim())
    }
}

/// The piece's size in its local space: (X, Y, Z). A wall runs along X, so
/// its length is the X extent and its thickness the Z extent; ramps and
/// stairs climb along Z.
pub fn piece_extents(shape: &BlockoutShape) -> Vec3 {
    match *shape {
        BlockoutShape::Stairs {
            height,
            length,
            width,
            ..
        }
        | BlockoutShape::Ramp {
            height,
            length,
            width,
        } => Vec3::new(width, height, length),
        BlockoutShape::Wall {
            length,
            height,
            thickness,
            ..
        } => Vec3::new(length, height, thickness),
        BlockoutShape::Platform {
            width,
            depth,
            height,
        }
        | BlockoutShape::Pillar {
            width,
            depth,
            height,
            ..
        } => Vec3::new(width, height, depth),
    }
}

/// The piece's local bounding box (min, max): centred on X, standing on
/// `y = 0`, along Z from its pivot (stairs and ramps) or centred (walls,
/// platforms).
pub fn piece_box(piece: &Blockout) -> (Vec3, Vec3) {
    let e = piece_extents(&piece.shape);
    let z0 = if piece.shape.climbs() {
        pivot_offset(piece)
    } else {
        -e.z * 0.5
    };
    (
        Vec3::new(-e.x * 0.5, 0.0, z0),
        Vec3::new(e.x * 0.5, e.y, z0 + e.z),
    )
}

/// The piece a ProBuilder-style extrusion of `side` of `piece` by
/// `distance` (local units) adds, and where its origin goes in `piece`'s
/// local space. Platforms and walls grow a piece of their own kind out of
/// any side (a wall continues along its length, rises on top or doubles
/// its thickness; the copy has no opening); the high end of a ramp or a
/// stair flight grows a landing platform level with its top, and their
/// sides a flight beside them. The new piece touches the side it grew
/// from, so dragging its far side out sizes it.
pub fn extruded_piece(
    piece: &Blockout,
    side: ExtrudeSide,
    distance: f32,
) -> Result<(Blockout, Vec3), String> {
    if !(distance.is_finite() && distance > 0.0) {
        return Err(format!(
            "the extrusion distance must be positive (got {distance})"
        ));
    }
    let (lo, hi) = piece_box(piece);
    let e = hi - lo;
    let c = (lo + hi) * 0.5;
    let d = distance;
    let along = |side: ExtrudeSide| match side {
        ExtrudeSide::PosX => Vec3::new(hi.x + d * 0.5, 0.0, c.z),
        ExtrudeSide::NegX => Vec3::new(lo.x - d * 0.5, 0.0, c.z),
        ExtrudeSide::PosZ => Vec3::new(c.x, 0.0, hi.z + d * 0.5),
        ExtrudeSide::NegZ => Vec3::new(c.x, 0.0, lo.z - d * 0.5),
        ExtrudeSide::Top => Vec3::new(c.x, hi.y, c.z),
    };
    let x_side = matches!(side, ExtrudeSide::PosX | ExtrudeSide::NegX);
    let z_side = matches!(side, ExtrudeSide::PosZ | ExtrudeSide::NegZ);
    let shape = match piece.shape {
        BlockoutShape::Platform { .. } => BlockoutShape::Platform {
            width: if x_side { d } else { e.x },
            depth: if z_side { d } else { e.z },
            height: if side == ExtrudeSide::Top { d } else { e.y },
        },
        // A pillar grows another column of its kind (stacked on top, or
        // beside it).
        BlockoutShape::Pillar { round, .. } => BlockoutShape::Pillar {
            width: if x_side { d } else { e.x },
            depth: if z_side { d } else { e.z },
            height: if side == ExtrudeSide::Top { d } else { e.y },
            round,
        },
        BlockoutShape::Wall { .. } => BlockoutShape::Wall {
            length: if x_side { d } else { e.x },
            height: if side == ExtrudeSide::Top { d } else { e.y },
            thickness: if z_side { d } else { e.z },
            opening_width: 0.0,
            opening_height: 0.0,
            sill: 0.0,
            offset: 0.0,
        },
        BlockoutShape::Ramp { .. } | BlockoutShape::Stairs { .. } => match side {
            // A landing level with the top of the high end.
            ExtrudeSide::PosZ => BlockoutShape::Platform {
                width: e.x,
                depth: d,
                height: e.y,
            },
            // Another flight beside this one, from the same start line.
            ExtrudeSide::PosX | ExtrudeSide::NegX => {
                let shape = piece.shape;
                let flight = match shape {
                    BlockoutShape::Ramp { height, length, .. } => BlockoutShape::Ramp {
                        height,
                        length,
                        width: d,
                    },
                    BlockoutShape::Stairs {
                        height,
                        length,
                        steps,
                        ..
                    } => BlockoutShape::Stairs {
                        height,
                        length,
                        width: d,
                        steps,
                    },
                    other => other,
                };
                let x = if side == ExtrudeSide::PosX {
                    hi.x + d * 0.5
                } else {
                    lo.x - d * 0.5
                };
                let new = Blockout {
                    shape: flight,
                    pivot: piece.pivot,
                };
                validate(&new.shape)?;
                return Ok((new, Vec3::new(x, 0.0, 0.0)));
            }
            ExtrudeSide::NegZ | ExtrudeSide::Top => {
                return Err(
                    "a ramp or stair flight extrudes a landing from its high end and another flight from its sides; its low end and top resize"
                        .into(),
                );
            }
        },
    };
    validate(&shape)?;
    Ok((Blockout::new(shape), along(side)))
}

/// Adds the piece [`extruded_piece`] describes next to the piece `id`, as
/// a sibling with the same rotation and scale and a fresh name, its parts
/// built. Returns it. The caller owns the undo step.
pub(crate) fn extrude_in_world(
    world: &mut World,
    id: EntityId,
    side: ExtrudeSide,
    distance: f32,
) -> EditorResult<EntityId> {
    let piece = world
        .get::<Blockout>(id)
        .map(|b| *b)
        .ok_or_else(|| invalid(format!("entity {id} is not a blockout piece")))?;
    let start = world
        .get::<Transform>(id)
        .map(|t| *t)
        .ok_or_else(|| invalid("the piece has no transform"))?;
    let (new, origin) = extruded_piece(&piece, side, distance).map_err(invalid)?;
    let mut t = start;
    t.translation = start.translation + start.rotation * (start.scale * origin);
    if !t.translation.is_finite() {
        return Err(invalid("the extrusion does not fit in the world"));
    }
    let copy = world.duplicate(id).map_err(|e| invalid(e.to_string()))?;
    let name = world.name(id);
    let base = if name.is_empty() {
        "Block".to_string()
    } else {
        name
    };
    let unique = super::unique_copy_name(world, &base);
    world
        .insert(copy, Name(unique))
        .and_then(|_| world.insert(copy, t))
        .and_then(|_| world.insert(copy, new))
        .map_err(|e| invalid(e.to_string()))?;
    if let Err(e) = regenerate(world, copy) {
        let _ = world.despawn(copy);
        return Err(invalid(e));
    }
    Ok(copy)
}

impl EditorCore {
    /// Extrudes `side` of the blockout piece `id` into a new piece
    /// `distance` metres (local units) deep beside it (see
    /// [`extruded_piece`]) and returns it. One undo step.
    pub fn extrude_blockout(
        &mut self,
        id: EntityId,
        side: ExtrudeSide,
        distance: f32,
    ) -> EditorResult<EntityId> {
        if !self.active_world().contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        let name = self.active_world().name(id);
        self.edit(&format!("Extrude {name}"), |w, _| {
            extrude_in_world(w, id, side, distance)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pillars_are_sized_columns_with_a_matching_collider_and_the_grid() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let id = core
            .create_blockout(BlockoutShape::DEFAULT_PILLAR, None, Transform::default())
            .unwrap();
        let w = core.active_world();
        assert_eq!(w.name(id), "Pillar");
        assert_eq!(
            *w.get::<Transform>(id).unwrap(),
            Transform::default(),
            "no scale"
        );
        let part = parts(w, id);
        assert_eq!(part.len(), 1);
        let t = *w.get::<Transform>(part[0]).unwrap();
        assert_eq!(t.scale, Vec3::new(0.5, 3.0, 0.5));
        assert_eq!(
            t.translation,
            Vec3::new(0.0, 1.5, 0.0),
            "stands on its origin"
        );
        let look = (*w.get::<MeshRenderer>(part[0]).unwrap()).clone();
        assert_eq!(look.mesh, MeshSource::Primitive(Primitive::Cube));
        assert_eq!(look.material.shader.as_deref(), Some(GRID_SHADER));
        assert!(w.get::<MeshCollider>(part[0]).is_none(), "a box collider");
        // Round: a cylinder colliding as its hull, the grid kept.
        core.set_blockout(
            id,
            BlockoutShape::Pillar {
                width: 1.0,
                depth: 0.6,
                height: 4.0,
                round: true,
            },
        )
        .unwrap();
        let w = core.active_world();
        let part = parts(w, id);
        assert_eq!(part.len(), 1);
        assert_eq!(
            w.get::<MeshRenderer>(part[0]).unwrap().mesh,
            MeshSource::Primitive(Primitive::Cylinder)
        );
        assert_eq!(
            w.get::<Transform>(part[0]).unwrap().scale,
            Vec3::new(1.0, 4.0, 0.6)
        );
        assert!(matches!(
            w.get::<MeshCollider>(part[0]).unwrap().shape,
            MeshColliderShape::ConvexHull {
                mesh: MeshSource::Primitive(Primitive::Cylinder)
            }
        ));
        assert_eq!(
            w.get::<MeshRenderer>(part[0])
                .unwrap()
                .material
                .shader
                .as_deref(),
            Some(GRID_SHADER)
        );
        // Back to square drops the hull collider.
        core.set_blockout(id, BlockoutShape::DEFAULT_PILLAR)
            .unwrap();
        let w = core.active_world();
        assert!(w.get::<MeshCollider>(parts(w, id)[0]).is_none());
        // Bad sizes are refused and repaired.
        assert!(
            validate(&BlockoutShape::Pillar {
                width: 0.0,
                depth: 1.0,
                height: 1.0,
                round: false
            })
            .is_err()
        );
        assert!(
            validate(&sanitize(BlockoutShape::Pillar {
                width: f32::NAN,
                depth: -1.0,
                height: f32::INFINITY,
                round: true
            }))
            .is_ok()
        );
        // Extruding the top stacks another pillar of the same section.
        let piece = Blockout::new(BlockoutShape::Pillar {
            width: 0.8,
            depth: 0.8,
            height: 3.0,
            round: true,
        });
        let (p, at) = extruded_piece(&piece, ExtrudeSide::Top, 1.0).unwrap();
        assert!(
            matches!(p.shape, BlockoutShape::Pillar { height, round: true, .. } if height == 1.0)
        );
        assert_eq!(at, Vec3::new(0.0, 3.0, 0.0));
    }

    #[test]
    fn extrusions_touch_the_side_they_grow_from() {
        let deck = Blockout::new(BlockoutShape::Platform {
            width: 8.0,
            depth: 9.5,
            height: 3.0,
        });
        // A platform grows a platform out of each side, as thick as it.
        let (p, at) = extruded_piece(&deck, ExtrudeSide::PosX, 2.0).unwrap();
        assert_eq!(
            p.shape,
            BlockoutShape::Platform {
                width: 2.0,
                depth: 9.5,
                height: 3.0
            }
        );
        assert_eq!(at, Vec3::new(5.0, 0.0, 0.0));
        let (p, at) = extruded_piece(&deck, ExtrudeSide::NegZ, 1.0).unwrap();
        assert_eq!(piece_extents(&p.shape), Vec3::new(8.0, 3.0, 1.0));
        assert_eq!(at, Vec3::new(0.0, 0.0, -5.25));
        let (p, at) = extruded_piece(&deck, ExtrudeSide::Top, 0.5).unwrap();
        assert_eq!(piece_extents(&p.shape), Vec3::new(8.0, 0.5, 9.5));
        assert_eq!(at, Vec3::new(0.0, 3.0, 0.0), "stacked on the top");
        // A wall continues along its length, without the opening.
        let wall = Blockout::new(BlockoutShape::Wall {
            length: 4.0,
            height: 3.0,
            thickness: 0.2,
            opening_width: 1.0,
            opening_height: 2.0,
            sill: 0.0,
            offset: 0.0,
        });
        let (p, at) = extruded_piece(&wall, ExtrudeSide::PosX, 3.0).unwrap();
        assert!(matches!(
            p.shape,
            BlockoutShape::Wall { length, opening_width, .. } if length == 3.0 && opening_width == 0.0
        ));
        assert_eq!(at, Vec3::new(3.5, 0.0, 0.0));
        // A ramp's high end grows a landing level with its top.
        let ramp = Blockout::new(BlockoutShape::Ramp {
            height: 2.0,
            length: 6.0,
            width: 3.0,
        });
        let (p, at) = extruded_piece(&ramp, ExtrudeSide::PosZ, 2.0).unwrap();
        assert_eq!(
            p.shape,
            BlockoutShape::Platform {
                width: 3.0,
                depth: 2.0,
                height: 2.0
            }
        );
        assert_eq!(at, Vec3::new(0.0, 0.0, 7.0));
        // Its sides grow another flight from the same start line.
        let (p, at) = extruded_piece(&ramp, ExtrudeSide::NegX, 1.0).unwrap();
        assert!(matches!(p.shape, BlockoutShape::Ramp { width, .. } if width == 1.0));
        assert_eq!(at, Vec3::new(-2.0, 0.0, 0.0));
        // The low end and the top resize instead (with a reason).
        assert!(extruded_piece(&ramp, ExtrudeSide::NegZ, 1.0).is_err());
        assert!(extruded_piece(&ramp, ExtrudeSide::Top, 1.0).is_err());
        assert!(extruded_piece(&deck, ExtrudeSide::Top, f32::NAN).is_err());
        assert!(extruded_piece(&deck, ExtrudeSide::Top, 0.0).is_err());
        for s in ExtrudeSide::ALL {
            assert_eq!(ExtrudeSide::parse(s.name()), Some(s));
        }
    }

    #[test]
    fn extruding_a_turned_platform_adds_a_built_piece_in_one_undo_step() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let t = Transform {
            translation: Vec3::new(1.0, 0.0, 2.0),
            rotation: Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
            ..Default::default()
        };
        let deck = core
            .create_blockout(
                BlockoutShape::Platform {
                    width: 4.0,
                    depth: 2.0,
                    height: 1.0,
                },
                None,
                t,
            )
            .unwrap();
        let before = core.world.len();
        let undo = core.history.undo_len();
        let copy = core.extrude_blockout(deck, ExtrudeSide::PosX, 3.0).unwrap();
        assert_eq!(core.history.undo_len(), undo + 1);
        assert!(core.world.len() > before + 1, "the new piece has parts");
        assert_eq!(core.world.name(copy), "Platform (2)");
        // Local +X of a piece turned 90° about Y is world -Z: the copy's
        // centre is 2 + 1.5 = 3.5 m that way.
        let p = core.world.get::<Transform>(copy).unwrap().translation;
        assert!((p - Vec3::new(1.0, 0.0, -1.5)).length() < 1e-4, "{p}");
        assert!(!parts(&core.world, copy).is_empty());
        core.undo().unwrap();
        assert!(!core.world.contains(copy));
        assert!(core.extrude_blockout(copy, ExtrudeSide::Top, 1.0).is_err());
    }

    /// Stairs of `steps` fixed steps of `rise` × `run`.
    fn stairs(steps: u32, rise: f32, run: f32) -> BlockoutShape {
        BlockoutShape::Stairs {
            height: rise * steps as f32,
            length: run * steps as f32,
            width: 2.0,
            steps,
        }
    }

    #[test]
    fn stairs_are_solid_steps_rising_along_z() {
        let specs = part_specs(&stairs(4, 0.2, 0.3)).unwrap();
        assert_eq!(specs.len(), 4);
        for (i, s) in specs.iter().enumerate() {
            let t = s.transform;
            let top = t.translation.y + t.scale.y * 0.5;
            let bottom = t.translation.y - t.scale.y * 0.5;
            assert!((top - 0.2 * (i + 1) as f32).abs() < 1e-5, "tread {i}");
            assert!(bottom.abs() < 1e-5, "step {i} stands on the ground");
            assert!((t.scale.z - 0.3).abs() < 1e-6);
            assert_eq!(t.scale.x, 2.0);
        }
        // The flight starts at the origin (its low front edge) and the
        // steps touch.
        let first = specs[0].transform;
        let last = specs[3].transform;
        assert!((first.translation.z - first.scale.z * 0.5).abs() < 1e-5);
        assert!((last.translation.z + last.scale.z * 0.5 - 1.2).abs() < 1e-5);
        assert_eq!(specs[2].name, "Step 3");
        assert!(specs.iter().all(|s| s.mesh == Primitive::Cube));
        // Centred: the same flight, half its length back.
        let centred = piece_specs(&Blockout {
            shape: stairs(4, 0.2, 0.3),
            pivot: BlockoutPivot::Center,
        })
        .unwrap();
        let c0 = centred[0].transform;
        assert!((c0.translation.z - c0.scale.z * 0.5 + 0.6).abs() < 1e-5);
    }

    #[test]
    fn a_ramp_is_a_wedge_from_its_low_edge_to_its_height() {
        let shape = BlockoutShape::Ramp {
            height: 2.0,
            length: 4.0,
            width: 2.0,
        };
        let specs = part_specs(&shape).unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].mesh, Primitive::Wedge);
        let m = specs[0].transform.to_affine();
        // The unit wedge's slope runs from (z -0.5, y -0.5) to (z 0.5, y 0.5).
        let low = m.transform_point3(Vec3::new(0.0, -0.5, -0.5));
        let high = m.transform_point3(Vec3::new(0.0, 0.5, 0.5));
        assert!(low.abs_diff_eq(Vec3::ZERO, 1e-5), "{low}");
        assert!(high.abs_diff_eq(Vec3::new(0.0, 2.0, 4.0), 1e-5), "{high}");
        // Nothing below the ground or past either end.
        let lo = m.transform_point3(Vec3::splat(-0.5));
        let hi = m.transform_point3(Vec3::splat(0.5));
        assert!(lo.abs_diff_eq(Vec3::new(-1.0, 0.0, 0.0), 1e-5), "{lo}");
        assert!(hi.abs_diff_eq(Vec3::new(1.0, 2.0, 4.0), 1e-5), "{hi}");
    }

    #[test]
    fn invalid_parameters_are_rejected() {
        assert!(part_specs(&stairs(0, 0.2, 0.3)).is_err());
        assert!(part_specs(&stairs(MAX_STEPS + 1, 0.2, 0.3)).is_err());
        assert!(part_specs(&stairs(3, f32::NAN, 0.3)).is_err());
        assert!(part_specs(&stairs(3, 0.2, -1.0)).is_err());
        let ramp = |h: f32| BlockoutShape::Ramp {
            height: h,
            length: 4.0,
            width: 2.0,
        };
        let msg = part_specs(&ramp(40.0)).unwrap_err();
        assert!(msg.contains("steep"), "{msg}");
        assert!(part_specs(&ramp(0.0)).is_err());
        let msg = part_specs(&ramp(f32::INFINITY)).unwrap_err();
        assert!(msg.contains("height"), "{msg}");
        assert!(part_specs(&BlockoutShape::DEFAULT_RAMP).is_ok());
        // More steps than the flight has room for.
        let crowded = BlockoutShape::Stairs {
            height: 1.0,
            length: 0.1,
            width: 1.0,
            steps: 100,
        };
        assert!(part_specs(&crowded).is_err());
        assert!(validate(&sanitize(crowded)).is_ok());
    }

    fn wall(ow: f32, oh: f32, sill: f32, offset: f32) -> BlockoutShape {
        BlockoutShape::Wall {
            length: 4.0,
            height: 3.0,
            thickness: 0.2,
            opening_width: ow,
            opening_height: oh,
            sill,
            offset,
        }
    }

    /// (min, max) corners of a part's box.
    fn bounds(s: &PartSpec) -> (Vec3, Vec3) {
        let t = s.transform;
        (t.translation - t.scale * 0.5, t.translation + t.scale * 0.5)
    }

    #[test]
    fn a_door_wall_leaves_a_walkable_opening() {
        let specs = part_specs(&BlockoutShape::DEFAULT_DOOR_WALL).unwrap();
        let names: Vec<_> = specs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Wall Left", "Wall Right", "Lintel"], "no sill");
        let (lmin, lmax) = bounds(&specs[0]);
        assert!(lmin.abs_diff_eq(Vec3::new(-2.0, 0.0, -0.1), 1e-5), "{lmin}");
        assert!(lmax.abs_diff_eq(Vec3::new(-0.6, 3.0, 0.1), 1e-5), "{lmax}");
        let (rmin, _) = bounds(&specs[1]);
        assert!((rmin.x - 0.6).abs() < 1e-5);
        let (tmin, tmax) = bounds(&specs[2]);
        assert!(tmin.abs_diff_eq(Vec3::new(-0.6, 2.3, -0.1), 1e-5), "{tmin}");
        assert!(tmax.abs_diff_eq(Vec3::new(0.6, 3.0, 0.1), 1e-5), "{tmax}");
        // The doorway itself is empty.
        let door = Vec3::new(0.0, 1.0, 0.0);
        assert!(specs.iter().all(|s| {
            let (a, b) = bounds(s);
            !(door.cmpge(a).all() && door.cmple(b).all())
        }));
    }

    #[test]
    fn a_window_wall_has_a_sill_and_openings_can_move() {
        let specs = part_specs(&BlockoutShape::DEFAULT_WINDOW_WALL).unwrap();
        assert_eq!(specs.len(), 4);
        let sill = specs.iter().find(|s| s.name == "Sill").unwrap();
        let (a, b) = bounds(sill);
        assert!(a.y.abs() < 1e-5 && (b.y - 1.0).abs() < 1e-5);
        assert!((b.x - a.x - 1.2).abs() < 1e-5);
        // An opening against the wall's end has no wall beside it.
        let end = part_specs(&wall(1.0, 2.0, 0.0, 1.5)).unwrap();
        assert!(end.iter().all(|s| s.name != "Wall Right"), "{end:?}");
        // A full-height opening has no lintel; no opening is one solid box.
        let tall = part_specs(&wall(1.0, 3.0, 0.0, 0.0)).unwrap();
        assert!(tall.iter().all(|s| s.name != "Lintel"));
        let solid = part_specs(&wall(0.0, 2.0, 0.0, 0.0)).unwrap();
        assert_eq!(solid.len(), 1);
        assert_eq!(solid[0].name, "Wall");
        assert!(
            solid[0]
                .transform
                .scale
                .abs_diff_eq(Vec3::new(4.0, 3.0, 0.2), 1e-6)
        );
    }

    #[test]
    fn fitting_moves_the_opening_back_inside() {
        let fitted = fit_opening(BlockoutShape::Wall {
            length: 2.0,
            height: 2.0,
            thickness: 0.2,
            opening_width: 3.0,
            opening_height: 2.5,
            sill: 0.5,
            offset: 1.0,
        });
        assert!(part_specs(&fitted).is_ok(), "{fitted:?}");
        // As wide as the wall, so lowered to keep some wall; the sill
        // slides down to make room (the wall left is below it).
        let BlockoutShape::Wall {
            opening_width,
            opening_height,
            sill,
            offset,
            ..
        } = fitted
        else {
            unreachable!()
        };
        assert_eq!((opening_width, offset), (2.0, 0.0));
        assert!((opening_height - (2.0 - MIN_WALL_MARGIN)).abs() < 1e-5);
        assert!((sill + opening_height - 2.0).abs() < 1e-5, "{fitted:?}");
        // A window raised too far stops at the top of the wall.
        let raised = fit_opening(BlockoutShape::Wall {
            length: 4.0,
            height: 3.0,
            thickness: 0.2,
            opening_width: 1.2,
            opening_height: 1.0,
            sill: 2.6,
            offset: 0.0,
        });
        assert!(
            matches!(raised, BlockoutShape::Wall { opening_height, sill, .. } if opening_height == 1.0 && sill == 2.0),
            "{raised:?}"
        );
        assert_eq!(
            fit_opening(BlockoutShape::DEFAULT_RAMP),
            BlockoutShape::DEFAULT_RAMP
        );
        assert_eq!(
            fit_opening(BlockoutShape::DEFAULT_DOOR_WALL),
            BlockoutShape::DEFAULT_DOOR_WALL
        );
    }

    #[test]
    fn non_numbers_never_panic_and_become_buildable() {
        let nan = f32::NAN;
        let broken = [
            wall(nan, 2.0, 0.0, 0.0),
            wall(1.0, nan, 0.0, 0.0),
            wall(1.0, 2.0, nan, nan),
            BlockoutShape::Wall {
                length: nan,
                height: f32::INFINITY,
                thickness: nan,
                opening_width: nan,
                opening_height: nan,
                sill: nan,
                offset: nan,
            },
            BlockoutShape::Stairs {
                steps: 9999,
                height: nan,
                length: -1.0,
                width: f32::INFINITY,
            },
            BlockoutShape::Ramp {
                height: 500.0,
                length: 0.0,
                width: nan,
            },
        ];
        for shape in broken {
            assert!(validate(&shape).is_err(), "{shape:?}");
            let fitted = sanitize(shape);
            assert!(validate(&fitted).is_ok(), "{shape:?} -> {fitted:?}");
            assert!(!part_specs(&fitted).unwrap().is_empty());
        }
        // A NaN opening height gets the default door's.
        let BlockoutShape::Wall { opening_height, .. } = fit_opening(wall(1.0, nan, 0.0, 0.0))
        else {
            unreachable!()
        };
        assert_eq!(opening_height, DOOR_HEIGHT);
    }

    #[test]
    fn a_wall_always_keeps_some_wall_around_its_opening() {
        let whole = BlockoutShape::Wall {
            length: 1.0,
            height: 2.0,
            thickness: 0.2,
            opening_width: 1.0,
            opening_height: 2.0,
            sill: 0.0,
            offset: 0.0,
        };
        let msg = validate(&whole).unwrap_err();
        assert!(msg.contains("leaves no wall"), "{msg}");
        let fitted = fit_opening(whole);
        assert!(validate(&fitted).is_ok(), "{fitted:?}");
        let parts = part_specs(&fitted).unwrap();
        assert_eq!(parts.len(), 1, "a lintel: {parts:?}");
        assert!(parts[0].transform.scale.y >= MIN_WALL_MARGIN - 1e-5);
        // Full width with wall above, or full height with wall beside, is
        // fine.
        assert!(validate(&wall(4.0, 2.0, 0.0, 0.0)).is_ok());
        assert!(validate(&wall(3.9, 3.0, 0.0, 0.05)).is_ok());
    }

    #[test]
    fn damaged_pieces_are_repaired_on_load() {
        let mut w = World::new();
        let good = w.spawn_named("Stairs");
        w.insert(good, Blockout::default()).unwrap();
        let bad = w.spawn_named("Wall");
        w.insert(bad, Blockout::new(wall(1.0, f32::NAN, 0.0, 0.0)))
            .unwrap();
        let warnings = repair_pieces(&mut w);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("`Wall`"), "{warnings:?}");
        assert!(validate(&w.get::<Blockout>(bad).unwrap().shape).is_ok());
        assert_eq!(*w.get::<Blockout>(good).unwrap(), Blockout::default());
    }

    #[test]
    fn openings_must_fit_in_the_wall() {
        assert!(part_specs(&wall(1.0, 2.5, 1.0, 0.0)).is_err(), "too high");
        assert!(
            part_specs(&wall(1.0, 2.0, 0.0, 1.6)).is_err(),
            "past the end"
        );
        assert!(part_specs(&wall(5.0, 2.0, 0.0, 0.0)).is_err(), "too wide");
        assert!(part_specs(&wall(1.0, 2.0, -0.5, 0.0)).is_err());
        assert!(part_specs(&wall(f32::NAN, 2.0, 0.0, 0.0)).is_err());
        assert!(part_specs(&wall(1.0, 2.0, 0.0, 1.5)).is_ok(), "flush");
        let msg = part_specs(&wall(1.0, 2.5, 1.0, 0.0)).unwrap_err();
        assert!(msg.contains("height"), "{msg}");
    }

    #[test]
    fn regeneration_reuses_parts_and_keeps_extra_children_and_looks() {
        let mut w = World::new();
        let root = w.spawn_named("Stairs");
        w.insert(root, Blockout::new(stairs(3, 0.2, 0.3))).unwrap();
        let first = regenerate(&mut w, root).unwrap();
        assert_eq!(first.len(), 3);
        // A designer recolours a step and parents a lamp to the stairs.
        w.get_mut::<MeshRenderer>(first[0])
            .unwrap()
            .material
            .base_color
            .x = 0.9;
        let lamp = w.spawn_named("Lamp");
        w.set_parent(lamp, Some(root)).unwrap();
        w.insert(root, Blockout::new(stairs(5, 0.1, 0.3))).unwrap();
        let more = regenerate(&mut w, root).unwrap();
        assert_eq!(more.len(), 5);
        assert_eq!(&more[..3], &first[..], "existing parts are reused");
        assert!(w.contains(lamp), "untagged children survive");
        for p in &more {
            assert_eq!(
                w.get::<MeshRenderer>(*p).unwrap().material.base_color.x,
                0.9,
                "the first part's look carries over"
            );
            assert!(w.has::<Collider>(*p));
        }
        w.insert(root, Blockout::new(stairs(2, 0.1, 0.3))).unwrap();
        let fewer = regenerate(&mut w, root).unwrap();
        assert_eq!(fewer, first[..2].to_vec());
        assert!(!w.contains(more[4]), "surplus parts are removed");
        assert_eq!(w.children(root).len(), 3, "two steps and the lamp");
        // Not a piece, or an invalid shape: an error, nothing changes.
        assert!(regenerate(&mut w, lamp).is_err());
        w.insert(root, Blockout::new(stairs(0, 0.1, 0.3))).unwrap();
        assert!(regenerate(&mut w, root).is_err());
        assert_eq!(parts(&w, root).len(), 2);
    }

    #[test]
    fn things_on_a_removed_part_stay_where_they_are() {
        let mut w = World::new();
        let root = w.spawn_named("Stairs");
        w.insert(root, Transform::from_translation(Vec3::new(5.0, 0.0, 0.0)))
            .unwrap();
        w.insert(root, Blockout::new(stairs(8, 0.2, 0.3))).unwrap();
        let steps = regenerate(&mut w, root).unwrap();
        // A lamp on the top step.
        let lamp = w.spawn_named("Lamp");
        w.set_parent(lamp, Some(steps[7])).unwrap();
        w.insert(lamp, Transform::from_translation(Vec3::new(0.0, 1.0, 0.0)))
            .unwrap();
        w.update_global_transforms();
        let before = w.compute_global_transform(lamp).translation();
        w.insert(root, Blockout::new(stairs(4, 0.2, 0.3))).unwrap();
        regenerate(&mut w, root).unwrap();
        assert!(w.contains(lamp), "the lamp survives");
        assert_eq!(w.parent(lamp), Some(root));
        assert!(
            w.compute_global_transform(lamp)
                .translation()
                .abs_diff_eq(before, 1e-4)
        );
    }

    #[test]
    fn changing_the_pivot_keeps_the_geometry_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut t = Transform::from_translation(Vec3::new(3.0, 1.0, -2.0));
        t.rotation = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
        let id = core
            .create_blockout(BlockoutShape::DEFAULT_RAMP, None, t)
            .unwrap();
        let slope = parts(&core.world, id)[0];
        let before = core.world.global_transform(slope).translation();
        let undo = core.history.undo_len();
        core.set_blockout_pivot(id, BlockoutPivot::Center).unwrap();
        assert_eq!(core.history.undo_len(), undo + 1, "one step");
        assert_eq!(
            core.world.get::<Blockout>(id).unwrap().pivot,
            BlockoutPivot::Center
        );
        let after = core.world.global_transform(slope).translation();
        assert!(after.abs_diff_eq(before, 1e-4), "{before} -> {after}");
        // The origin moved to the middle: half the 4 m length along the
        // piece's +Z (world +X after the quarter turn).
        let origin = core.world.global_transform(id).translation();
        assert!(
            origin.abs_diff_eq(Vec3::new(5.0, 1.0, -2.0), 1e-4),
            "{origin}"
        );
        core.undo().unwrap();
        assert!(
            core.world
                .global_transform(id)
                .translation()
                .abs_diff_eq(Vec3::new(3.0, 1.0, -2.0), 1e-4)
        );
        // Walls have no pivot to speak of: nothing moves.
        let wall = core
            .create_blockout(BlockoutShape::DEFAULT_WALL, None, Transform::IDENTITY)
            .unwrap();
        core.set_blockout_pivot(wall, BlockoutPivot::Center)
            .unwrap();
        assert_eq!(core.world.global_transform(wall).translation(), Vec3::ZERO);
        assert!(
            core.set_blockout_pivot(EntityId(9999), BlockoutPivot::Center)
                .is_err()
        );
    }

    #[test]
    fn ramps_collide_as_their_wedge_and_stairs_as_boxes() {
        let mut w = World::new();
        let root = w.spawn_named("Ramp");
        w.insert(root, Blockout::new(BlockoutShape::DEFAULT_RAMP))
            .unwrap();
        let slope = regenerate(&mut w, root).unwrap()[0];
        assert!(matches!(
            w.get::<MeshCollider>(slope).map(|m| m.shape.clone()),
            Some(MeshColliderShape::ConvexHull {
                mesh: MeshSource::Primitive(Primitive::Wedge)
            })
        ));
        assert!(
            w.get::<MeshRenderer>(slope)
                .unwrap()
                .material
                .shader
                .as_deref()
                == Some(GRID_SHADER),
            "the blockout grid material"
        );
        // Becoming stairs: the reused part is a box again.
        w.insert(root, Blockout::new(BlockoutShape::DEFAULT_STAIRS))
            .unwrap();
        let step = regenerate(&mut w, root).unwrap()[0];
        assert_eq!(step, slope);
        assert!(!w.has::<MeshCollider>(step));
        assert_eq!(
            w.get::<MeshRenderer>(step).unwrap().mesh,
            MeshSource::Primitive(Primitive::Cube)
        );
    }
}
