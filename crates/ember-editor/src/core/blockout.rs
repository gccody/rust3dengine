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
    BLOCKOUT_PART_TAG, Blockout, BlockoutShape, BodyType, Collider, ColliderShape, EntityId,
    Material, MeshRenderer, Name, Primitive, RigidBody, Tags, Transform, World,
};

use super::{EditorCore, EditorResult, invalid};
use crate::history::Snapshot;

/// Most steps a stair piece may have.
pub const MAX_STEPS: u32 = 200;

/// One generated part: a unit cube scaled and placed in the piece's space.
#[derive(Clone, Debug, PartialEq)]
pub struct PartSpec {
    /// Entity name.
    pub name: String,
    /// Local transform (scale = the part's size).
    pub transform: Transform,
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
            steps,
            rise,
            run,
            width,
        } => {
            if !(1..=MAX_STEPS).contains(&steps) {
                return Err(format!(
                    "steps must be within 1..={MAX_STEPS} (got {steps})"
                ));
            }
            check("rise", rise, 0.01, 10.0)?;
            check("run", run, 0.01, 10.0)?;
            check("width", width, 0.01, 1000.0)
        }
        BlockoutShape::Ramp {
            angle_degrees,
            length,
            width,
            thickness,
        } => {
            check("angle_degrees", angle_degrees, 1.0, 80.0)?;
            check("length", length, 0.05, 1000.0)?;
            check("width", width, 0.01, 1000.0)?;
            check("thickness", thickness, 0.01, 10.0)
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
            steps,
            rise,
            run,
            width,
        } => BlockoutShape::Stairs {
            steps: steps.clamp(1, MAX_STEPS),
            rise: bounded(rise, 0.01, 10.0, 0.15),
            run: bounded(run, 0.01, 10.0, 0.3),
            width: bounded(width, 0.01, 1000.0, 2.0),
        },
        BlockoutShape::Ramp {
            angle_degrees,
            length,
            width,
            thickness,
        } => BlockoutShape::Ramp {
            angle_degrees: bounded(angle_degrees, 1.0, 80.0, 14.036_243),
            length: bounded(length, 0.05, 1000.0, 4.0),
            width: bounded(width, 0.01, 1000.0, 2.0),
            thickness: bounded(thickness, 0.01, 10.0, 0.2),
        },
        wall @ BlockoutShape::Wall { .. } => fit_opening(wall),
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
        let Some(shape) = world.get::<Blockout>(id).map(|b| b.shape) else {
            continue;
        };
        if let Err(e) = validate(&shape) {
            let fixed = sanitize(shape);
            if world.insert(id, Blockout { shape: fixed }).is_ok() {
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
const DOOR_HEIGHT: f32 = 2.1;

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
    })
}

/// The parts a shape consists of, in the piece's local space (centred on X
/// and Z, standing on `y = 0`, rising towards +Z).
pub fn part_specs(shape: &BlockoutShape) -> Result<Vec<PartSpec>, String> {
    validate(shape)?;
    Ok(match *shape {
        BlockoutShape::Stairs {
            steps,
            rise,
            run,
            width,
        } => {
            // Solid steps from the ground up, so the flight has no gaps a
            // character could fall into and every tread is a box top.
            let depth = steps as f32 * run;
            (0..steps)
                .map(|i| {
                    let h = rise * (i + 1) as f32;
                    let mut t = Transform::from_translation(Vec3::new(
                        0.0,
                        h * 0.5,
                        -depth * 0.5 + run * (i as f32 + 0.5),
                    ));
                    t.scale = Vec3::new(width, h, run);
                    PartSpec {
                        name: format!("Step {}", i + 1),
                        transform: t,
                    }
                })
                .collect()
        }
        BlockoutShape::Ramp {
            angle_degrees,
            length,
            width,
            thickness,
        } => {
            let a = angle_degrees.to_radians();
            let rise = length * a.tan();
            let slope = length / a.cos();
            // Tilting by -a about X lifts +Z; the top face's centre sits at
            // half the rise so its low edge touches y = 0 at -Z.
            let rotation = Quat::from_rotation_x(-a);
            let normal = rotation * Vec3::Y;
            let mut t = Transform::from_translation(
                Vec3::new(0.0, rise * 0.5, 0.0) - normal * (thickness * 0.5),
            );
            t.rotation = rotation;
            t.scale = Vec3::new(width, thickness, slope);
            vec![PartSpec {
                name: "Slope".into(),
                transform: t,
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
    let shape = world
        .get::<Blockout>(id)
        .map(|b| b.shape)
        .ok_or_else(|| format!("entity {id} is not a blockout piece"))?;
    let specs = part_specs(&shape)?;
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
        let ins = |w: &mut World| -> Result<(), ember_runtime::core::WorldError> {
            w.insert(part, Name(spec.name.clone()))?;
            w.insert(part, spec.transform)?;
            w.insert(part, renderer.clone())?;
            w.insert(part, collider)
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
pub fn parts_match(world: &World, id: EntityId, shape: &BlockoutShape) -> bool {
    let Ok(specs) = part_specs(shape) else {
        return false;
    };
    let parts = parts(world, id);
    parts.len() == specs.len()
        && parts.iter().zip(&specs).all(|(p, spec)| {
            world.get::<Transform>(*p).is_some_and(|t| {
                t.translation.abs_diff_eq(spec.transform.translation, 1e-4)
                    && t.scale.abs_diff_eq(spec.transform.scale, 1e-4)
                    && t.rotation.abs_diff_eq(spec.transform.rotation, 1e-4)
            })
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
        if before.records.get(id).and_then(|r| r.blockout) == Some(b)
            || parts_match(world, *id, &b.shape)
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
    let mut m = Material::color(Vec3::splat(0.6));
    m.roughness = 0.9;
    MeshRenderer::primitive(Primitive::Cube, m)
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
    /// generated parts. Returns the root.
    pub fn create_blockout(
        &mut self,
        shape: BlockoutShape,
        parent: Option<EntityId>,
        transform: Transform,
    ) -> EditorResult<EntityId> {
        self.create_blockout_with(shape, parent, transform, None)
    }

    /// [`EditorCore::create_blockout`]; with `nest` the piece is placed
    /// there instead of under `parent` and gets a unique name
    /// (`Stairs (2)`).
    pub(crate) fn create_blockout_with(
        &mut self,
        shape: BlockoutShape,
        parent: Option<EntityId>,
        transform: Transform,
        nest: Option<super::placement::Nest>,
    ) -> EditorResult<EntityId> {
        validate(&shape).map_err(invalid)?;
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
        let name = piece_name(&shape);
        self.edit(&format!("Create {name}"), |w, _| {
            let root = match nest {
                Some(_) => w.spawn_named(super::unique_instance_name(w, name)),
                None => w.spawn_named(name),
            };
            let fail = |e: ember_runtime::core::WorldError| invalid(e.to_string());
            w.insert(root, transform).map_err(fail)?;
            w.insert(root, Blockout { shape }).map_err(fail)?;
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

    /// Changes the shape of a blockout piece and regenerates its parts, as
    /// one undo step.
    pub fn set_blockout(&mut self, id: EntityId, shape: BlockoutShape) -> EditorResult<()> {
        validate(&shape).map_err(invalid)?;
        let world = self.active_world();
        if !world.has::<Blockout>(id) {
            return Err(invalid(format!("entity {id} is not a blockout piece")));
        }
        let label = format!("Edit {}", world.name(id));
        self.edit(&label, |w, _| {
            w.insert(id, Blockout { shape })
                .map_err(|e| invalid(e.to_string()))?;
            regenerate(w, id).map_err(invalid)?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stairs(steps: u32, rise: f32, run: f32) -> BlockoutShape {
        BlockoutShape::Stairs {
            steps,
            rise,
            run,
            width: 2.0,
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
        // Footprint centred on the origin, steps touching.
        let first = specs[0].transform;
        let last = specs[3].transform;
        assert!((first.translation.z - first.scale.z * 0.5 + 0.6).abs() < 1e-5);
        assert!((last.translation.z + last.scale.z * 0.5 - 0.6).abs() < 1e-5);
        assert_eq!(specs[2].name, "Step 3");
    }

    #[test]
    fn ramp_top_starts_on_the_ground_and_climbs() {
        let shape = BlockoutShape::Ramp {
            angle_degrees: 30.0,
            length: 4.0,
            width: 2.0,
            thickness: 0.2,
        };
        let specs = part_specs(&shape).unwrap();
        assert_eq!(specs.len(), 1);
        let t = specs[0].transform;
        let m = t.to_affine();
        // Corners of the top face (unit cube, y = +0.5).
        let low = m.transform_point3(Vec3::new(0.0, 0.5, -0.5));
        let high = m.transform_point3(Vec3::new(0.0, 0.5, 0.5));
        assert!(low.abs_diff_eq(Vec3::new(0.0, 0.0, -2.0), 1e-4), "{low}");
        let rise = 4.0 * 30f32.to_radians().tan();
        assert!(high.abs_diff_eq(Vec3::new(0.0, rise, 2.0), 1e-4), "{high}");
    }

    #[test]
    fn invalid_parameters_are_rejected() {
        assert!(part_specs(&stairs(0, 0.2, 0.3)).is_err());
        assert!(part_specs(&stairs(MAX_STEPS + 1, 0.2, 0.3)).is_err());
        assert!(part_specs(&stairs(3, f32::NAN, 0.3)).is_err());
        assert!(part_specs(&stairs(3, 0.2, -1.0)).is_err());
        let ramp = |a: f32| BlockoutShape::Ramp {
            angle_degrees: a,
            length: 4.0,
            width: 2.0,
            thickness: 0.2,
        };
        assert!(part_specs(&ramp(90.0)).is_err());
        assert!(part_specs(&ramp(0.0)).is_err());
        let msg = part_specs(&ramp(f32::INFINITY)).unwrap_err();
        assert!(msg.contains("angle_degrees"), "{msg}");
        assert!(part_specs(&BlockoutShape::DEFAULT_RAMP).is_ok());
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
        assert!(tmin.abs_diff_eq(Vec3::new(-0.6, 2.1, -0.1), 1e-5), "{tmin}");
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
                steps: 0,
                rise: nan,
                run: -1.0,
                width: f32::INFINITY,
            },
            BlockoutShape::Ramp {
                angle_degrees: nan,
                length: 0.0,
                width: nan,
                thickness: 99.0,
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
        w.insert(
            bad,
            Blockout {
                shape: wall(1.0, f32::NAN, 0.0, 0.0),
            },
        )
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
        w.insert(
            root,
            Blockout {
                shape: stairs(3, 0.2, 0.3),
            },
        )
        .unwrap();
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
        w.insert(
            root,
            Blockout {
                shape: stairs(5, 0.1, 0.3),
            },
        )
        .unwrap();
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
        w.insert(
            root,
            Blockout {
                shape: stairs(2, 0.1, 0.3),
            },
        )
        .unwrap();
        let fewer = regenerate(&mut w, root).unwrap();
        assert_eq!(fewer, first[..2].to_vec());
        assert!(!w.contains(more[4]), "surplus parts are removed");
        assert_eq!(w.children(root).len(), 3, "two steps and the lamp");
        // Not a piece, or an invalid shape: an error, nothing changes.
        assert!(regenerate(&mut w, lamp).is_err());
        w.insert(
            root,
            Blockout {
                shape: stairs(0, 0.1, 0.3),
            },
        )
        .unwrap();
        assert!(regenerate(&mut w, root).is_err());
        assert_eq!(parts(&w, root).len(), 2);
    }

    #[test]
    fn things_on_a_removed_part_stay_where_they_are() {
        let mut w = World::new();
        let root = w.spawn_named("Stairs");
        w.insert(root, Transform::from_translation(Vec3::new(5.0, 0.0, 0.0)))
            .unwrap();
        w.insert(
            root,
            Blockout {
                shape: stairs(8, 0.2, 0.3),
            },
        )
        .unwrap();
        let steps = regenerate(&mut w, root).unwrap();
        // A lamp on the top step.
        let lamp = w.spawn_named("Lamp");
        w.set_parent(lamp, Some(steps[7])).unwrap();
        w.insert(lamp, Transform::from_translation(Vec3::new(0.0, 1.0, 0.0)))
            .unwrap();
        w.update_global_transforms();
        let before = w.compute_global_transform(lamp).translation();
        w.insert(
            root,
            Blockout {
                shape: stairs(4, 0.2, 0.3),
            },
        )
        .unwrap();
        regenerate(&mut w, root).unwrap();
        assert!(w.contains(lamp), "the lamp survives");
        assert_eq!(w.parent(lamp), Some(root));
        assert!(
            w.compute_global_transform(lamp)
                .translation()
                .abs_diff_eq(before, 1e-4)
        );
    }
}
