//! Parametric blockout pieces: generating stairs and ramps from a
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
    }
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
    })
}

/// Default display name of a new piece.
pub fn piece_name(shape: &BlockoutShape) -> &'static str {
    match shape {
        BlockoutShape::Stairs { .. } => "Stairs",
        BlockoutShape::Ramp { .. } => "Ramp",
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
