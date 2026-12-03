//! Finds triggers that players can never touch, or only barely.
//!
//! A trigger reports an overlap only where two collision shapes really intersect, and that
//! is not what people see. The tutorial's lava, a 10 cm slab on the floor, reaches only the
//! lowest 7 cm of a 1 m ball (whose bottom rests 3 cm up: the floor's top plus the
//! character controller's skin), so the ball's centre must come within a quarter metre of
//! the slab's edge before anything happens — while, seen from the camera behind it, the
//! ball has covered the slab long before. A 40 cm slab is touched as soon as the ball's
//! side reaches it. Testers read "the ball is on the lava and nothing happens" as a broken
//! trigger, and they were right to: the editor knew the shapes and said nothing. A trigger
//! sunk into the floor, scaled flat to nothing or on no collision layer is worse: it can
//! never fire at all.
//!
//! These checks run on the edited world (no physics world exists outside play mode), on
//! world-space bounding boxes, which are exact for the axis-aligned boxes floors and pads
//! are made of and conservative for everything else. The inspector shows them under the
//! collider with a one-click fix ([`reach_up`]), play mode logs them when it starts, and
//! RPC clients read them through `triggers.check`.

use std::collections::HashSet;

use ember_runtime::core::glam::{Mat4, Quat, Vec3};
use ember_runtime::core::{
    BodyType, Collider, ColliderShape, EntityId, MeshCollider, RigidBody, World,
};
use serde_json::{Value as Json, json};

use super::{EditorCore, EditorResult, invalid};

/// A pad whose top is less than this far above the surface it lies on (m) is reported as
/// shallow: characters and balls touch it with only their lowest few centimetres.
pub const SHALLOW_REACH: f32 = 0.15;

/// How high above the surface [`reach_up`] makes a shallow trigger reach by default (m):
/// higher than the centre of a 1 m ball or a standard character capsule.
pub const DEFAULT_REACH: f32 = 1.0;

/// Below this world-space size on an axis (m) a collider has no volume to overlap.
const NO_SIZE: f32 = 1e-3;

/// What is wrong with a trigger.
#[derive(Clone, Debug, PartialEq)]
pub enum TriggerProblemKind {
    /// Scaled to nothing on an axis: nothing can overlap it.
    NoSize,
    /// On no collision layer, or colliding with none: it never reports an overlap.
    NoLayers,
    /// Entirely inside a solid, static collider (`under`): nothing can get into it.
    Buried {
        /// The solid it is buried in.
        under: EntityId,
    },
    /// A flat pad reaching only `reach` metres above the surface it lies on.
    Shallow {
        /// Height of the trigger's top above the surface, in metres.
        reach: f32,
        /// World-space height of the surface it lies on.
        surface: f32,
    },
}

/// A trigger that cannot (or can hardly) be touched.
#[derive(Clone, Debug, PartialEq)]
pub struct TriggerProblem {
    /// The trigger's entity.
    pub entity: EntityId,
    /// What is wrong.
    pub kind: TriggerProblemKind,
}

impl TriggerProblem {
    /// `true` when the trigger can never fire (not just rarely).
    pub fn never_fires(&self) -> bool {
        !matches!(self.kind, TriggerProblemKind::Shallow { .. })
    }

    /// `true` when [`reach_up`] can fix it.
    pub fn fixable(&self) -> bool {
        matches!(self.kind, TriggerProblemKind::Shallow { .. })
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
            TriggerProblemKind::Shallow { reach, .. } => format!(
                "This trigger reaches only {} cm above the floor: a ball or character standing \
                 next to it touches it with just its lowest few centimetres, and must be well \
                 onto it first. Make it reach higher so everything over it counts.",
                (reach * 100.0).round().max(0.0)
            ),
        }
    }

    /// JSON form for RPC clients.
    pub fn to_json(&self, world: &World) -> Json {
        let kind = match self.kind {
            TriggerProblemKind::NoSize => "no_size",
            TriggerProblemKind::NoLayers => "no_layers",
            TriggerProblemKind::Buried { .. } => "buried",
            TriggerProblemKind::Shallow { .. } => "shallow",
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

/// `true` for colliders nothing moves: no body or a fixed one.
fn is_static(world: &World, id: EntityId) -> bool {
    world
        .get::<RigidBody>(id)
        .is_none_or(|b| b.body_type == BodyType::Fixed)
}

/// The solid, static colliders of the active hierarchy with their bounds.
fn solids(world: &World, inactive: &HashSet<EntityId>) -> Vec<(EntityId, Bounds)> {
    world
        .entities()
        .into_iter()
        .filter(|id| !inactive.contains(id) && is_static(world, *id))
        .filter(|id| world.get::<Collider>(*id).is_some_and(|c| !c.is_sensor))
        .filter_map(|id| collider_bounds(world, id).map(|b| (id, b)))
        .collect()
}

/// Checks the trigger on `id` (`None` when it is fine, not a trigger or inactive).
pub fn check_trigger(world: &World, id: EntityId) -> Option<TriggerProblem> {
    let inactive = world.inactive_entities();
    check_with(world, id, &inactive, &solids(world, &inactive))
}

fn check_with(
    world: &World,
    id: EntityId,
    inactive: &HashSet<EntityId>,
    solids: &[(EntityId, Bounds)],
) -> Option<TriggerProblem> {
    if inactive.contains(&id) {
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
    const EPS: f32 = 1e-4;
    let inside = |s: &Bounds| {
        s.exact
            && s.min.x <= b.min.x + EPS
            && s.min.y <= b.min.y + EPS
            && s.min.z <= b.min.z + EPS
            && s.max.x >= b.max.x - EPS
            && s.max.y >= b.max.y - EPS
            && s.max.z >= b.max.z - EPS
    };
    if let Some((under, _)) = solids.iter().find(|(s, sb)| *s != id && inside(sb)) {
        return problem(TriggerProblemKind::Buried { under: *under });
    }
    // Pads only: wider and deeper than they are tall (a thin laser beam is not one).
    let pad = size.x >= 2.0 * size.y && size.z >= 2.0 * size.y;
    if !pad {
        return None;
    }
    // The surface it lies on: the highest solid top under its centre between a little
    // below its bottom and its top.
    let centre = (b.min + b.max) * 0.5;
    let surface = solids
        .iter()
        .filter(|(s, sb)| {
            *s != id
                && sb.min.x <= centre.x
                && sb.max.x >= centre.x
                && sb.min.z <= centre.z
                && sb.max.z >= centre.z
                && sb.max.y <= b.max.y
                && sb.max.y >= b.min.y - 0.05
        })
        .map(|(_, sb)| sb.max.y)
        .reduce(f32::max);
    // A pad in mid-air (a coin, a checkpoint gate lying flat) is crossed by whatever
    // passes through it; only pads lying on a floor are touched from the side.
    let surface = surface?;
    let reach = b.max.y - surface;
    (reach < SHALLOW_REACH).then_some(TriggerProblem {
        entity: id,
        kind: TriggerProblemKind::Shallow { reach, surface },
    })
}

/// Every trigger of the active hierarchy that cannot (or can hardly) be touched, in
/// ascending id order.
pub fn trigger_problems(world: &World) -> Vec<TriggerProblem> {
    let inactive = world.inactive_entities();
    let solids = solids(world, &inactive);
    world
        .entities()
        .into_iter()
        .filter_map(|id| check_with(world, id, &inactive, &solids))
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
    /// The trigger (or its parents) is turned or scaled so that its up is not world up.
    #[error("the trigger is turned on its side or upside down; stand it upright first")]
    NotUpright,
    /// The height is not a positive, finite number of metres.
    #[error("the height must be a positive number of metres, not {0}")]
    BadHeight(f32),
}

/// Makes the box trigger on `id` reach `height` metres above the surface it lies on (its
/// bottom stays; its top moves), by changing the collider's size and offset — the mesh
/// keeps its look. Returns `false` when it already reaches that high.
pub fn reach_up(world: &mut World, id: EntityId, height: f32) -> Result<bool, ReachUpError> {
    let Some(new) = reached_up(world, id, height)? else {
        return Ok(false);
    };
    if let Some(mut c) = world.get_mut::<Collider>(id) {
        *c = new;
    }
    Ok(true)
}

/// The collider [`reach_up`] gives `id` (`None` when it already reaches that high).
pub fn reached_up(
    world: &World,
    id: EntityId,
    height: f32,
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
    let up = (rotation * col.rotation) * Vec3::Y;
    if up.y < 0.999 || col.rotation.dot(Quat::IDENTITY).abs() < 0.9999 || scale.y <= 1e-4 {
        return Err(ReachUpError::NotUpright);
    }
    let surface = match check_trigger(world, id) {
        Some(TriggerProblem {
            kind: TriggerProblemKind::Shallow { surface, .. },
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

impl EditorCore {
    /// The triggers of the active world that cannot (or can hardly) be touched.
    pub fn trigger_problems(&self) -> Vec<TriggerProblem> {
        trigger_problems(self.active_world())
    }

    /// Makes the box trigger on `id` reach `height` metres above the surface it lies on
    /// ([`reach_up`]), as one undo step. Returns `false` (and records nothing) when it
    /// already reaches that high.
    pub fn trigger_reach_up(&mut self, id: EntityId, height: f32) -> EditorResult<bool> {
        if !self.active_world().contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        // Planned first so a refusal or a no-op leaves no undo step behind.
        let Some(new) =
            reached_up(self.active_world(), id, height).map_err(|e| invalid(e.to_string()))?
        else {
            return Ok(false);
        };
        self.edit("Trigger reach up", |w, _| {
            w.insert(id, new).map_err(|e| invalid(e.to_string()))?;
            Ok(true)
        })
    }

    /// Logs the triggers of the edited scene that can never fire, or can hardly be touched,
    /// so the console says why "nothing happens" before anyone wonders (play start).
    pub(crate) fn warn_about_triggers(&mut self) {
        let lines: Vec<String> = trigger_problems(&self.world)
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
    use ember_runtime::core::Transform;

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

    #[test]
    fn the_tutorial_lava_is_shallow_and_a_thick_slab_is_fine() {
        let mut w = World::new();
        floor(&mut w);
        let lava = slab(&mut w, 0.05, 0.1);
        let p = check_trigger(&w, lava).expect("shallow");
        let TriggerProblemKind::Shallow { reach, surface } = p.kind else {
            panic!("{p:?}");
        };
        assert!((reach - 0.09).abs() < 1e-4, "{reach}");
        assert!((surface - 0.01).abs() < 1e-4, "{surface}");
        assert!(!p.never_fires() && p.fixable());
        assert!(p.message(&w).contains("9 cm"), "{}", p.message(&w));

        let thick = slab(&mut w, 0.2, 0.4);
        assert_eq!(check_trigger(&w, thick), None);
        assert_eq!(
            trigger_problems(&w)
                .iter()
                .map(|p| p.entity)
                .collect::<Vec<_>>(),
            vec![lava]
        );
    }

    #[test]
    fn triggers_that_can_never_fire_are_reported() {
        let mut w = World::new();
        let f = floor(&mut w);
        // Sunk into the floor.
        let buried = slab(&mut w, 0.0, 0.01);
        assert_eq!(
            check_trigger(&w, buried).map(|p| p.kind),
            Some(TriggerProblemKind::Buried { under: f })
        );
        // Flattened to nothing.
        let flat = slab(&mut w, 1.0, 0.0);
        assert_eq!(
            check_trigger(&w, flat).map(|p| p.kind),
            Some(TriggerProblemKind::NoSize)
        );
        // On no layer.
        let none = slab(&mut w, 1.0, 1.0);
        w.get_mut::<Collider>(none).unwrap().mask = 0;
        let p = check_trigger(&w, none).unwrap();
        assert_eq!(p.kind, TriggerProblemKind::NoLayers);
        assert!(p.never_fires() && !p.fixable());
        // Not a trigger, or switched off: nothing to say.
        w.get_mut::<Collider>(none).unwrap().is_sensor = false;
        assert_eq!(check_trigger(&w, none), None);
        w.set_active(buried, false).unwrap();
        assert_eq!(check_trigger(&w, buried), None);
        // A thin pad in mid-air (a flat coin: things pass through it) and a thin beam.
        let pad = slab(&mut w, 3.0, 0.05);
        assert_eq!(check_trigger(&w, pad), None);
        let beam = slab(&mut w, 3.0, 0.05);
        w.get_mut::<Transform>(beam).unwrap().scale = Vec3::new(3.0, 0.05, 0.05);
        assert_eq!(check_trigger(&w, beam), None);
    }

    #[test]
    fn reach_up_stretches_the_trigger_above_the_floor_and_keeps_its_bottom() {
        let mut w = World::new();
        floor(&mut w);
        let lava = slab(&mut w, 0.05, 0.1);
        assert_eq!(reach_up(&mut w, lava, DEFAULT_REACH), Ok(true));
        let c = *w.get::<Collider>(lava).unwrap();
        let ColliderShape::Box { half_extents } = c.shape else {
            panic!()
        };
        // Local units: the slab's scale is 0.1, so 1 m is 10 units.
        let bottom = 0.05 + (c.offset.y - half_extents.y) * 0.1;
        let top = 0.05 + (c.offset.y + half_extents.y) * 0.1;
        assert!((bottom - 0.0).abs() < 1e-4, "{bottom}");
        assert!((top - 1.01).abs() < 1e-4, "{top}");
        assert_eq!(half_extents.x, 0.5);
        assert_eq!(check_trigger(&w, lava), None);
        // Again: already high enough.
        assert_eq!(reach_up(&mut w, lava, DEFAULT_REACH), Ok(false));

        // What it refuses.
        for bad in [f32::NAN, -1.0, 0.0, f32::INFINITY] {
            assert!(matches!(
                reach_up(&mut w, lava, bad),
                Err(ReachUpError::BadHeight(_))
            ));
        }
        let tilted = slab(&mut w, 0.05, 0.1);
        w.get_mut::<Transform>(tilted).unwrap().rotation = Quat::from_rotation_x(1.0);
        assert_eq!(reach_up(&mut w, tilted, 1.0), Err(ReachUpError::NotUpright));
        let ball = slab(&mut w, 0.05, 0.1);
        w.get_mut::<Collider>(ball).unwrap().shape = ColliderShape::Sphere { radius: 0.5 };
        assert_eq!(reach_up(&mut w, ball, 1.0), Err(ReachUpError::NotABox));
        w.get_mut::<Collider>(ball).unwrap().is_sensor = false;
        assert_eq!(
            reach_up(&mut w, ball, 1.0),
            Err(ReachUpError::NotATrigger(ball))
        );
    }
}
