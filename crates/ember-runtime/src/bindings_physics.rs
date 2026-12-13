//! Spark bindings for collision layers, scene queries, joints, character
//! controllers, mesh colliders, mass and axis locks, and render
//! interpolation.
//!
//! Kept apart from `bindings.rs` because they form one feature area built on
//! the [`ember_physics`] API; the helpers for argument decoding are shared.
//! Every binding validates its arguments (finite numbers, alive entities,
//! masks that fit 32 bits, bounded array sizes) and reports problems as
//! script errors instead of passing bad data to the simulation.

use ember_core::glam::{Quat, Vec3};
use ember_core::physics::{
    MAX_HEIGHTFIELD_SAMPLES, MAX_HEIGHTFIELD_SIDE, MAX_INLINE_POINTS, MAX_INLINE_TRIANGLES,
    MAX_INLINE_VERTICES, render_transform,
};
use ember_core::{
    BodyType, CharacterController, Collider, EntityId, Joint, JointKind, JointMotor, MeshCollider,
    MeshColliderShape, MeshRenderer, RigidBody,
};
use ember_physics::{QueryOptions, QueryShape, RayHit};
use spark::{HostRegistry, Type, Value};

use crate::bindings::{
    R, alive, boolean, ent_value, entity, finite_f32, finite_quat, finite3, float, int, quat,
    string, unit, vec3,
};
use crate::state::GameState;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

/// Registers every binding of this module.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.hook(
        "on_contact",
        &[Type::Entity, Type::Vec3, Type::Vec3, Type::Float]
    ));
    reg!(r.hook("on_joint_break", &[Type::Entity]));
    register_layers(r)?;
    register_queries(r)?;
    register_body_settings(r)?;
    register_joints(r)?;
    register_character(r)?;
    register_mesh_colliders(r)?;
    Ok(())
}

// ---------------------------------------------------------------- helpers

/// A layer mask argument: an int in `0..=0xFFFF_FFFF`.
fn mask(args: &[Value], i: usize) -> Result<u32, String> {
    let m = int(args, i)?;
    u32::try_from(m).map_err(|_| {
        format!("layer mask must be between 0 and 4294967295 (use physics.mask(\"all\")), got {m}")
    })
}

/// A finite, strictly positive size.
fn positive(v: f64, what: &str) -> Result<f32, String> {
    let f = finite_f32(v, what)?;
    if f > 0.0 {
        Ok(f)
    } else {
        Err(format!("{what} must be positive, got {v}"))
    }
}

/// A finite, non-negative value.
fn non_negative(v: f64, what: &str) -> Result<f32, String> {
    let f = finite_f32(v, what)?;
    if f >= 0.0 {
        Ok(f)
    } else {
        Err(format!("{what} must not be negative, got {v}"))
    }
}

/// A cast direction: finite and non-zero.
fn direction(args: &[Value], i: usize) -> Result<Vec3, String> {
    let d = finite3(vec3(args, i)?, "direction")?;
    if d.length_squared() < 1e-12 {
        return Err("direction must not be zero".into());
    }
    Ok(d)
}

/// The collider a collision property reads: the entity's own, or the first
/// of its parts' (a blockout platform's "Deck"; see [`ember_core::parts`]).
fn collider(s: &GameState, id: EntityId) -> Result<Collider, String> {
    alive(s, id)?;
    ember_core::parts::collider_parts(&s.world, id)
        .first()
        .and_then(|&p| s.world.get::<Collider>(p).map(|c| *c))
        .ok_or_else(|| no_collider(s, id))
}

/// The error of a collision property on an entity without colliders, naming it.
pub(crate) fn no_collider(s: &GameState, id: EntityId) -> String {
    format!(
        "entity {id} (\"{}\") has no collider, and none of its parts has one (add a Collider component)",
        s.world.name(id)
    )
}

/// Applies `f` to the entity's collider, or to every one of its parts'
/// colliders when it is built of parts.
pub(crate) fn edit_collider(s: &mut GameState, id: EntityId, f: impl Fn(&mut Collider)) -> R {
    alive(s, id)?;
    let parts = ember_core::parts::collider_parts(&s.world, id);
    if parts.is_empty() {
        return Err(no_collider(s, id));
    }
    for p in parts {
        if let Some(mut c) = s.world.get_mut::<Collider>(p) {
            f(&mut c);
        }
    }
    unit()
}

fn edit_body(s: &mut GameState, id: EntityId, f: impl FnOnce(&mut RigidBody)) -> R {
    alive(s, id)?;
    let mut rb = s
        .world
        .get::<RigidBody>(id)
        .map(|b| *b)
        .ok_or_else(|| format!("entity {id} has no rigid body"))?;
    f(&mut rb);
    s.world.insert(id, rb).map_err(|e| e.to_string())?;
    unit()
}

fn joint(s: &GameState, id: EntityId) -> Result<Joint, String> {
    alive(s, id)?;
    s.world
        .get::<Joint>(id)
        .map(|j| *j)
        .ok_or_else(|| format!("entity {id} has no joint"))
}

fn edit_joint(
    s: &mut GameState,
    id: EntityId,
    f: impl FnOnce(&mut Joint) -> Result<(), String>,
) -> R {
    let mut j = joint(s, id)?;
    f(&mut j)?;
    s.world.insert(id, j).map_err(|e| e.to_string())?;
    unit()
}

fn edit_character(s: &mut GameState, id: EntityId, f: impl FnOnce(&mut CharacterController)) -> R {
    alive(s, id)?;
    let mut c = s
        .world
        .get::<CharacterController>(id)
        .map(|c| *c)
        .ok_or_else(|| format!("entity {id} has no character controller"))?;
    f(&mut c);
    s.world.insert(id, c).map_err(|e| e.to_string())?;
    unit()
}

/// Stores a single-hit query result and reports whether it hit.
fn hit_result(s: &mut GameState, hit: Option<RayHit>) -> R {
    s.set_hit(hit);
    Ok(Value::Bool(hit.is_some()))
}

/// The `i`-th hit of the last query.
fn hit_at(s: &GameState, args: &[Value]) -> Result<RayHit, String> {
    let i = int(args, 0)?;
    usize::try_from(i)
        .ok()
        .and_then(|i| s.last_hits.get(i))
        .copied()
        .ok_or_else(|| {
            format!(
                "hit index {i} is out of range (the last query has {} hits)",
                s.last_hits.len()
            )
        })
}

fn entities(ids: Vec<EntityId>) -> Value {
    Value::array(ids.into_iter().map(ent_value).collect())
}

// ------------------------------------------------------------------ layers

fn register_layers(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "physics",
        "layer",
        &[Type::Str],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let bit = s
                .collision_layers()
                .bit(string(a, 0)?)
                .map_err(|e| e.to_string())?;
            Ok(Value::Int(i64::from(bit)))
        }
    ));
    reg!(r.function(
        "physics",
        "mask",
        &[Type::Str],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let m = s
                .collision_layers()
                .mask(string(a, 0)?)
                .map_err(|e| e.to_string())?;
            Ok(Value::Int(i64::from(m)))
        }
    ));
    let e = Type::Entity;
    reg!(r.property(
        e.clone(),
        "collision_layers",
        Type::Int,
        |s: &mut GameState, a: &[Value]| Ok(Value::Int(i64::from(
            collider(s, entity(a, 0)?)?.layers
        ))),
        |s: &mut GameState, a: &[Value]| {
            let m = mask(a, 1)?;
            edit_collider(s, entity(a, 0)?, |c| c.layers = m)
        }
    ));
    // Roblox's CanCollide: a solid collider blocks, a non-solid one is a
    // trigger that still reports touches (`on_trigger_enter`).
    reg!(r.property(
        e.clone(),
        "solid",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| Ok(Value::Bool(!collider(s, entity(a, 0)?)?.is_sensor)),
        |s: &mut GameState, a: &[Value]| {
            let solid = boolean(a, 1)?;
            edit_collider(s, entity(a, 0)?, |c| c.is_sensor = !solid)
        }
    ));
    reg!(r.property(
        e,
        "collision_mask",
        Type::Int,
        |s: &mut GameState, a: &[Value]| Ok(Value::Int(i64::from(
            collider(s, entity(a, 0)?)?.mask
        ))),
        |s: &mut GameState, a: &[Value]| {
            let m = mask(a, 1)?;
            edit_collider(s, entity(a, 0)?, |c| c.mask = m)
        }
    ));
    Ok(())
}

// ----------------------------------------------------------------- queries

fn register_queries(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "physics",
        "raycast_masked",
        &[Type::Vec3, Type::Vec3, Type::Float, Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let origin = finite3(vec3(a, 0)?, "origin")?;
            let dir = direction(a, 1)?;
            let max = positive(float(a, 2)?, "max distance")?;
            let options = QueryOptions::masked(mask(a, 3)?);
            let hit = s.physics.raycast_with(origin, dir, max, &options);
            hit_result(s, hit)
        }
    ));
    reg!(r.function(
        "physics",
        "raycast_all",
        &[Type::Vec3, Type::Vec3, Type::Float, Type::Int],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let origin = finite3(vec3(a, 0)?, "origin")?;
            let dir = direction(a, 1)?;
            let max = positive(float(a, 2)?, "max distance")?;
            let options = QueryOptions::masked(mask(a, 3)?);
            let hits = s.physics.raycast_all_with(origin, dir, max, &options);
            s.last_hit = hits.first().copied();
            s.last_hits = hits;
            Ok(Value::Int(s.last_hits.len() as i64))
        }
    ));
    reg!(r.function(
        "physics",
        "hit_count",
        &[],
        Type::Int,
        |s: &mut GameState, _a: &[Value]| Ok(Value::Int(s.last_hits.len() as i64))
    ));
    reg!(r.function(
        "physics",
        "hit_entity_at",
        &[Type::Int],
        Type::Entity,
        |s: &mut GameState, a: &[Value]| Ok(ent_value(hit_at(s, a)?.body))
    ));
    reg!(r.function(
        "physics",
        "hit_collider_at",
        &[Type::Int],
        Type::Entity,
        |s: &mut GameState, a: &[Value]| Ok(ent_value(hit_at(s, a)?.entity))
    ));
    reg!(r.function(
        "physics",
        "hit_point_at",
        &[Type::Int],
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| Ok(Value::Vec3(hit_at(s, a)?.point))
    ));
    reg!(r.function(
        "physics",
        "hit_normal_at",
        &[Type::Int],
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| Ok(Value::Vec3(hit_at(s, a)?.normal))
    ));
    reg!(r.function(
        "physics",
        "hit_distance_at",
        &[Type::Int],
        Type::Float,
        |s: &mut GameState, a: &[Value]| Ok(Value::Float(f64::from(hit_at(s, a)?.distance)))
    ));

    // Shape casts: (origin, shape..., rotation, dir, max, mask).
    reg!(r.function(
        "physics",
        "sphere_cast",
        &[Type::Vec3, Type::Float, Type::Vec3, Type::Float, Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let origin = finite3(vec3(a, 0)?, "origin")?;
            let radius = positive(float(a, 1)?, "radius")?;
            let dir = direction(a, 2)?;
            let max = positive(float(a, 3)?, "max distance")?;
            let options = QueryOptions::masked(mask(a, 4)?);
            let hit = s.physics.shape_cast(
                QueryShape::Sphere { radius },
                origin,
                Quat::IDENTITY,
                dir,
                max,
                &options,
            );
            hit_result(s, hit)
        }
    ));
    reg!(r.function(
        "physics",
        "sphere_cast_from",
        &[
            Type::Entity,
            Type::Vec3,
            Type::Float,
            Type::Vec3,
            Type::Float
        ],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let ignore = entity(a, 0)?;
            let origin = finite3(vec3(a, 1)?, "origin")?;
            let radius = positive(float(a, 2)?, "radius")?;
            let dir = direction(a, 3)?;
            let max = positive(float(a, 4)?, "max distance")?;
            let options = QueryOptions {
                exclude: Some(ignore),
                ..QueryOptions::default()
            };
            let hit = s.physics.shape_cast(
                QueryShape::Sphere { radius },
                origin,
                Quat::IDENTITY,
                dir,
                max,
                &options,
            );
            hit_result(s, hit)
        }
    ));
    reg!(r.function(
        "physics",
        "box_cast",
        &[
            Type::Vec3,
            Type::Vec3,
            Type::Quat,
            Type::Vec3,
            Type::Float,
            Type::Int
        ],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let origin = finite3(vec3(a, 0)?, "origin")?;
            let half_extents = box_half_extents(a, 1)?;
            let rotation = finite_quat(quat(a, 2)?, "rotation")?;
            let dir = direction(a, 3)?;
            let max = positive(float(a, 4)?, "max distance")?;
            let options = QueryOptions::masked(mask(a, 5)?);
            let hit = s.physics.shape_cast(
                QueryShape::Box { half_extents },
                origin,
                rotation,
                dir,
                max,
                &options,
            );
            hit_result(s, hit)
        }
    ));
    reg!(r.function(
        "physics",
        "capsule_cast",
        &[
            Type::Vec3,
            Type::Float,
            Type::Float,
            Type::Quat,
            Type::Vec3,
            Type::Float,
            Type::Int
        ],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let origin = finite3(vec3(a, 0)?, "origin")?;
            let half_height = non_negative(float(a, 1)?, "half height")?;
            let radius = positive(float(a, 2)?, "radius")?;
            let rotation = finite_quat(quat(a, 3)?, "rotation")?;
            let dir = direction(a, 4)?;
            let max = positive(float(a, 5)?, "max distance")?;
            let options = QueryOptions::masked(mask(a, 6)?);
            let hit = s.physics.shape_cast(
                QueryShape::Capsule {
                    half_height,
                    radius,
                },
                origin,
                rotation,
                dir,
                max,
                &options,
            );
            hit_result(s, hit)
        }
    ));

    // Overlaps (sensors included, like `physics.overlap_sphere`).
    let overlap = |s: &GameState, shape: QueryShape, center: Vec3, rotation: Quat, m: u32| {
        s.physics.overlap(
            shape,
            center,
            rotation,
            &QueryOptions {
                mask: m,
                include_sensors: true,
                ..QueryOptions::default()
            },
        )
    };
    reg!(r.function(
        "physics",
        "overlap_sphere_masked",
        &[Type::Vec3, Type::Float, Type::Int],
        Type::array(Type::Entity),
        move |s: &mut GameState, a: &[Value]| {
            let center = finite3(vec3(a, 0)?, "center")?;
            let radius = positive(float(a, 1)?, "radius")?;
            let m = mask(a, 2)?;
            Ok(entities(overlap(
                s,
                QueryShape::Sphere { radius },
                center,
                Quat::IDENTITY,
                m,
            )))
        }
    ));
    reg!(r.function(
        "physics",
        "overlap_box",
        &[Type::Vec3, Type::Vec3, Type::Quat, Type::Int],
        Type::array(Type::Entity),
        move |s: &mut GameState, a: &[Value]| {
            let center = finite3(vec3(a, 0)?, "center")?;
            let half_extents = box_half_extents(a, 1)?;
            let rotation = finite_quat(quat(a, 2)?, "rotation")?;
            let m = mask(a, 3)?;
            Ok(entities(overlap(
                s,
                QueryShape::Box { half_extents },
                center,
                rotation,
                m,
            )))
        }
    ));
    reg!(r.function(
        "physics",
        "overlap_capsule",
        &[Type::Vec3, Type::Float, Type::Float, Type::Quat, Type::Int],
        Type::array(Type::Entity),
        move |s: &mut GameState, a: &[Value]| {
            let center = finite3(vec3(a, 0)?, "center")?;
            let half_height = non_negative(float(a, 1)?, "half height")?;
            let radius = positive(float(a, 2)?, "radius")?;
            let rotation = finite_quat(quat(a, 3)?, "rotation")?;
            let m = mask(a, 4)?;
            Ok(entities(overlap(
                s,
                QueryShape::Capsule {
                    half_height,
                    radius,
                },
                center,
                rotation,
                m,
            )))
        }
    ));
    Ok(())
}

fn box_half_extents(a: &[Value], i: usize) -> Result<Vec3, String> {
    let h = finite3(vec3(a, i)?, "half extents")?;
    if h.min_element() > 0.0 {
        Ok(h)
    } else {
        Err(format!("half extents must be positive, got {h}"))
    }
}

// ---------------------------------------------------------- body settings

fn register_body_settings(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.method(
        e.clone(),
        "lock_translation",
        &[Type::Bool, Type::Bool, Type::Bool],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let axes = [boolean(a, 1)?, boolean(a, 2)?, boolean(a, 3)?];
            edit_body(s, entity(a, 0)?, |rb| rb.lock_translation = axes)
        }
    ));
    reg!(r.method(
        e.clone(),
        "lock_rotation",
        &[Type::Bool, Type::Bool, Type::Bool],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let axes = [boolean(a, 1)?, boolean(a, 2)?, boolean(a, 3)?];
            edit_body(s, entity(a, 0)?, |rb| {
                rb.lock_rotation = axes;
                rb.lock_rotations = false;
            })
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_mass",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let m = non_negative(float(a, 1)?, "mass")?;
            edit_body(s, entity(a, 0)?, |rb| rb.mass = m)
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_center_of_mass",
        &[Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let c = finite3(vec3(a, 1)?, "center of mass")?;
            edit_body(s, entity(a, 0)?, |rb| rb.center_of_mass = Some(c))
        }
    ));
    reg!(r.method(
        e.clone(),
        "reset_center_of_mass",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| edit_body(s, entity(a, 0)?, |rb| rb.center_of_mass = None)
    ));
    reg!(r.readonly_property(
        e.clone(),
        "center_of_mass",
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let c = s
                .physics
                .center_of_mass(id)
                .unwrap_or_else(|| s.world.compute_global_transform(id).translation());
            Ok(Value::Vec3(c))
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_collider_rotation",
        &[Type::Quat],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let q = finite_quat(quat(a, 1)?, "collider rotation")?;
            edit_collider(s, entity(a, 0)?, |c| c.rotation = q)
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_contact_threshold",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let t = non_negative(float(a, 1)?, "contact force threshold")?;
            edit_collider(s, entity(a, 0)?, |c| c.contact_force_threshold = t)
        }
    ));
    reg!(r.readonly_property(
        e.clone(),
        "render_position",
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Vec3(render_transform(&s.world, id).translation()))
        }
    ));
    reg!(r.readonly_property(
        e,
        "render_rotation",
        Type::Quat,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::from(
                render_transform(&s.world, id).to_transform().rotation,
            ))
        }
    ));
    Ok(())
}

// ------------------------------------------------------------------ joints

/// Adds a joint from world-space anchors: the joint entity's anchor is
/// converted to its local space and the target anchor to the target's.
fn add_joint(
    s: &mut GameState,
    id: EntityId,
    target: EntityId,
    anchor: Vec3,
    target_anchor: Vec3,
    kind: JointKind,
) -> R {
    alive(s, id)?;
    if target.is_valid() {
        alive(s, target)?;
        if target == id {
            return Err("a joint cannot connect an entity to itself".into());
        }
    }
    let to_local = |s: &GameState, e: EntityId, p: Vec3| -> Result<Vec3, String> {
        let m = s.world.compute_global_transform(e).0;
        if m.matrix3.determinant().abs() < 1e-12 {
            return Err(format!("entity {e} has a zero scale"));
        }
        Ok(m.inverse().transform_point3(p))
    };
    let local = to_local(s, id, anchor)?;
    let target_local = if target.is_valid() {
        to_local(s, target, target_anchor)?
    } else {
        target_anchor
    };
    let kind = match kind {
        // Axes are given in world space; store them in the entity's frame.
        JointKind::Hinge {
            axis,
            limits,
            motor,
        } => JointKind::Hinge {
            axis: world_axis_to_local(s, id, axis)?,
            limits,
            motor,
        },
        JointKind::Slider {
            axis,
            limits,
            motor,
        } => JointKind::Slider {
            axis: world_axis_to_local(s, id, axis)?,
            limits,
            motor,
        },
        other => other,
    };
    s.world
        .insert(
            id,
            Joint {
                kind,
                target,
                anchor: local,
                target_anchor: target_local,
                ..Joint::default()
            },
        )
        .map_err(|e| e.to_string())?;
    unit()
}

fn world_axis_to_local(s: &GameState, id: EntityId, axis: Vec3) -> Result<Vec3, String> {
    let axis = finite3(axis, "axis")?;
    if axis.length_squared() < 1e-12 {
        return Err("axis must not be zero".into());
    }
    let rot = s.world.compute_global_transform(id).to_transform().rotation;
    Ok((rot.inverse() * axis).normalize())
}

fn register_joints(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.method(
        e.clone(),
        "add_fixed_joint",
        &[Type::Entity, Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let anchor = finite3(vec3(a, 2)?, "anchor")?;
            add_joint(
                s,
                entity(a, 0)?,
                entity(a, 1)?,
                anchor,
                anchor,
                JointKind::Fixed,
            )
        }
    ));
    reg!(r.method(
        e.clone(),
        "add_ball_joint",
        &[Type::Entity, Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let anchor = finite3(vec3(a, 2)?, "anchor")?;
            add_joint(
                s,
                entity(a, 0)?,
                entity(a, 1)?,
                anchor,
                anchor,
                JointKind::Ball,
            )
        }
    ));
    reg!(r.method(
        e.clone(),
        "add_limited_ball_joint",
        &[Type::Entity, Type::Vec3, Type::Vec3, Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let anchor = finite3(vec3(a, 2)?, "anchor")?;
            let min = finite3(vec3(a, 3)?, "min angles")?;
            let max = finite3(vec3(a, 4)?, "max angles")?;
            let pi = std::f32::consts::PI;
            for (axis, lo, hi) in [
                ("x", min.x, max.x),
                ("y", min.y, max.y),
                ("z", min.z, max.z),
            ] {
                if !(-pi <= lo && lo <= hi && hi <= pi) {
                    return Err(format!(
                        "{axis} rotation limits [{lo}, {hi}] need -pi <= min <= max <= pi"
                    ));
                }
            }
            add_joint(
                s,
                entity(a, 0)?,
                entity(a, 1)?,
                anchor,
                anchor,
                JointKind::LimitedBall {
                    x: [min.x, max.x],
                    y: [min.y, max.y],
                    z: [min.z, max.z],
                },
            )
        }
    ));
    for (name, slider) in [("add_hinge_joint", false), ("add_slider_joint", true)] {
        reg!(r.method(
            e.clone(),
            name,
            &[Type::Entity, Type::Vec3, Type::Vec3],
            Type::Unit,
            move |s: &mut GameState, a: &[Value]| {
                let anchor = finite3(vec3(a, 2)?, "anchor")?;
                let axis = vec3(a, 3)?;
                let kind = if slider {
                    JointKind::Slider {
                        axis,
                        limits: None,
                        motor: JointMotor::default(),
                    }
                } else {
                    JointKind::Hinge {
                        axis,
                        limits: None,
                        motor: JointMotor::default(),
                    }
                };
                add_joint(s, entity(a, 0)?, entity(a, 1)?, anchor, anchor, kind)
            }
        ));
    }
    reg!(r.method(
        e.clone(),
        "add_distance_joint",
        &[Type::Entity, Type::Vec3, Type::Vec3, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let anchor = finite3(vec3(a, 2)?, "anchor")?;
            let target_anchor = finite3(vec3(a, 3)?, "target anchor")?;
            let max = positive(float(a, 4)?, "max distance")?;
            add_joint(
                s,
                entity(a, 0)?,
                entity(a, 1)?,
                anchor,
                target_anchor,
                JointKind::Distance { min: 0.0, max },
            )
        }
    ));
    reg!(r.method(
        e.clone(),
        "add_spring_joint",
        &[
            Type::Entity,
            Type::Vec3,
            Type::Vec3,
            Type::Float,
            Type::Float,
            Type::Float
        ],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let anchor = finite3(vec3(a, 2)?, "anchor")?;
            let target_anchor = finite3(vec3(a, 3)?, "target anchor")?;
            let rest_length = non_negative(float(a, 4)?, "rest length")?;
            let stiffness = non_negative(float(a, 5)?, "stiffness")?;
            let damping = non_negative(float(a, 6)?, "damping")?;
            add_joint(
                s,
                entity(a, 0)?,
                entity(a, 1)?,
                anchor,
                target_anchor,
                JointKind::Spring {
                    rest_length,
                    stiffness,
                    damping,
                },
            )
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_joint_limits",
        &[Type::Float, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let min = finite_f32(float(a, 1)?, "min limit")?;
            let max = finite_f32(float(a, 2)?, "max limit")?;
            if min > max {
                return Err(format!("min limit {min} exceeds max limit {max}"));
            }
            edit_joint(s, entity(a, 0)?, |j| match &mut j.kind {
                JointKind::Hinge { limits, .. } | JointKind::Slider { limits, .. } => {
                    *limits = Some([min, max]);
                    Ok(())
                }
                JointKind::Distance { max: hi, .. } => {
                    if min != 0.0 || max <= 0.0 {
                        return Err(
                            "a distance joint only limits the maximum distance: use set_joint_limits(0.0, max) with max > 0"
                                .into(),
                        );
                    }
                    *hi = max;
                    Ok(())
                }
                _ => Err("only hinge, slider and distance joints have limits".into()),
            })
        }
    ));
    reg!(r.method(
        e.clone(),
        "clear_joint_limits",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            edit_joint(s, entity(a, 0)?, |j| match &mut j.kind {
                JointKind::Hinge { limits, .. } | JointKind::Slider { limits, .. } => {
                    *limits = None;
                    Ok(())
                }
                _ => Err("only hinge and slider joints have optional limits".into()),
            })
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_joint_motor",
        &[Type::Float, Type::Float, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let motor = JointMotor {
                enabled: true,
                target_position: 0.0,
                target_velocity: finite_f32(float(a, 1)?, "target velocity")?,
                stiffness: 0.0,
                damping: non_negative(float(a, 2)?, "damping")?,
                max_force: non_negative(float(a, 3)?, "max force")?,
            };
            set_motor(s, entity(a, 0)?, motor)
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_joint_motor_position",
        &[Type::Float, Type::Float, Type::Float, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let motor = JointMotor {
                enabled: true,
                target_position: finite_f32(float(a, 1)?, "target position")?,
                target_velocity: 0.0,
                stiffness: non_negative(float(a, 2)?, "stiffness")?,
                damping: non_negative(float(a, 3)?, "damping")?,
                max_force: non_negative(float(a, 4)?, "max force")?,
            };
            set_motor(s, entity(a, 0)?, motor)
        }
    ));
    reg!(r.method(
        e.clone(),
        "disable_joint_motor",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| set_motor(s, entity(a, 0)?, JointMotor::default())
    ));
    reg!(r.method(
        e.clone(),
        "set_joint_break_force",
        &[Type::Float, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let force = non_negative(float(a, 1)?, "break force")?;
            let torque = non_negative(float(a, 2)?, "break torque")?;
            edit_joint(s, entity(a, 0)?, |j| {
                j.break_force = force;
                j.break_torque = torque;
                Ok(())
            })
        }
    ));
    reg!(r.method(
        e.clone(),
        "joint_position",
        &[],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            joint(s, id)?;
            s.physics
                .joint_position(id)
                .map(|p| Value::Float(f64::from(p)))
                .ok_or_else(|| {
                    format!("the joint of entity {id} is not active yet (it starts at the next physics step)")
                })
        }
    ));
    reg!(r.method(
        e.clone(),
        "joint_force",
        &[],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            joint(s, id)?;
            Ok(Value::Float(f64::from(
                s.physics.joint_load(id).map(|(f, _)| f).unwrap_or(0.0),
            )))
        }
    ));
    reg!(r.function(
        "physics",
        "world_anchor",
        &[],
        Type::Entity,
        |_s: &mut GameState, _a: &[Value]| Ok(ent_value(EntityId::INVALID))
    ));
    reg!(r.method(
        e,
        "has_joint",
        &[],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Bool(s.physics.has_active_joint(id)))
        }
    ));
    Ok(())
}

fn set_motor(s: &mut GameState, id: EntityId, m: JointMotor) -> R {
    edit_joint(s, id, |j| match &mut j.kind {
        JointKind::Hinge { motor, .. } | JointKind::Slider { motor, .. } => {
            *motor = m;
            Ok(())
        }
        _ => Err("only hinge and slider joints have motors".into()),
    })
}

// --------------------------------------------------------------- character

fn register_character(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.method(
        e.clone(),
        "add_character_controller",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            // A character is moved by its script, not by forces: a missing
            // or dynamic body becomes kinematic (a dynamic one would fall
            // and tumble under the controller).
            let body = s.world.get::<RigidBody>(id).map(|b| *b);
            if body.is_none_or(|b| b.body_type == BodyType::Dynamic) {
                s.world
                    .insert(
                        id,
                        RigidBody {
                            body_type: BodyType::KinematicPosition,
                            ..body.unwrap_or_default()
                        },
                    )
                    .map_err(|e| e.to_string())?;
            }
            if !s.world.has::<CharacterController>(id) {
                s.world
                    .insert(id, CharacterController::default())
                    .map_err(|e| e.to_string())?;
            }
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "move_and_slide",
        &[Type::Vec3, Type::Float],
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let velocity = finite3(vec3(a, 1)?, "velocity")?;
            let dt = finite_f32(float(a, 2)?, "dt")?;
            let moved = s
                .physics
                .move_character(&mut s.world, id, velocity, dt)
                .map_err(|e| e.to_string())?;
            Ok(Value::Vec3(moved.translation))
        }
    ));
    reg!(r.readonly_property(
        e.clone(),
        "is_grounded",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Bool(s.physics.is_grounded(id)))
        }
    ));
    reg!(r.readonly_property(
        e.clone(),
        "touching_wall",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Bool(s.physics.character_on_wall(id)))
        }
    ));
    reg!(r.readonly_property(
        e.clone(),
        "touching_ceiling",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Bool(s.physics.character_on_ceiling(id)))
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_step_height",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let h = non_negative(float(a, 1)?, "step height")?;
            edit_character(s, entity(a, 0)?, |c| c.step_height = h)
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_max_slope",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let d = finite_f32(float(a, 1)?, "max slope")?;
            if !(0.0..=90.0).contains(&d) {
                return Err(format!(
                    "max slope must be between 0 and 90 degrees, got {d}"
                ));
            }
            edit_character(s, entity(a, 0)?, |c| {
                c.max_slope_degrees = d;
                c.min_slide_degrees = d;
            })
        }
    ));
    reg!(r.method(
        e,
        "set_snap_to_ground",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let d = non_negative(float(a, 1)?, "snap distance")?;
            edit_character(s, entity(a, 0)?, |c| c.snap_to_ground = d)
        }
    ));
    Ok(())
}

// ----------------------------------------------------------- mesh colliders

/// Argument `i` as a list of at most `max` finite vectors.
pub(crate) fn vec3_list(
    a: &[Value],
    i: usize,
    what: &str,
    max: usize,
) -> Result<Vec<Vec3>, String> {
    let list = a
        .get(i)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("argument {i} must be a [vec3]"))?;
    let list = list
        .try_borrow()
        .map_err(|_| format!("the {what} array is in use"))?;
    if list.len() > max {
        return Err(format!(
            "at most {max} {what} are supported, got {}",
            list.len()
        ));
    }
    // A script's `[vec3]` stores its elements unboxed: copy them at once
    // (a large generated mesh passes tens of thousands).
    if let spark::array::Array::Vec3(v) = &*list {
        if let Some(p) = v.iter().find(|p| !p.is_finite()) {
            finite3(*p, what)?;
        }
        return Ok(v.clone());
    }
    list.iter()
        .enumerate()
        .map(|(k, v)| {
            v.as_vec3()
                .ok_or_else(|| format!("{what} {k} is not a vec3"))
                .and_then(|p| finite3(p, what))
        })
        .collect()
}

fn register_mesh_colliders(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.method(
        e.clone(),
        "add_mesh_collider",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let convex = match string(a, 1)? {
                "trimesh" => false,
                "convex" => true,
                other => {
                    return Err(format!(
                        "unknown mesh collider kind `{other}` (expected trimesh or convex)"
                    ));
                }
            };
            let mesh = s
                .world
                .get::<MeshRenderer>(id)
                .map(|m| m.mesh.clone())
                .ok_or_else(|| format!("entity {id} has no mesh to build a collider from"))?;
            let shape = if convex {
                MeshColliderShape::ConvexHull { mesh }
            } else {
                MeshColliderShape::TriMesh { mesh }
            };
            s.world
                .insert(id, MeshCollider { shape })
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "add_convex_collider",
        &[Type::array(Type::Vec3)],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let points = vec3_list(a, 1, "points", MAX_INLINE_POINTS)?;
            let shape = MeshColliderShape::convex_points(points)
                .map_err(|e| format!("add_convex_collider: {e}"))?;
            s.world
                .insert(id, MeshCollider { shape })
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "add_trimesh_collider",
        &[Type::array(Type::Vec3), Type::array(Type::Int)],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let vertices = vec3_list(a, 1, "vertices", MAX_INLINE_VERTICES)?;
            let list = a
                .get(2)
                .and_then(Value::as_array)
                .ok_or("argument 2 must be an [int]")?;
            let list = list
                .try_borrow()
                .map_err(|_| "the indices array is in use".to_string())?;
            if list.len() % 3 != 0 {
                return Err(format!(
                    "add_trimesh_collider: {} indices is not a multiple of 3 (three per triangle)",
                    list.len()
                ));
            }
            if list.len() / 3 > MAX_INLINE_TRIANGLES {
                return Err(format!(
                    "add_trimesh_collider: at most {MAX_INLINE_TRIANGLES} triangles are supported, got {}",
                    list.len() / 3
                ));
            }
            let mut flat = Vec::with_capacity(list.len());
            for (i, v) in list.iter().enumerate() {
                let index = v
                    .as_int()
                    .and_then(|x| u32::try_from(x).ok())
                    .ok_or_else(|| format!("index {i} is not a non-negative int"))?;
                flat.push(index);
            }
            drop(list);
            let (triangles, _) = flat.as_chunks::<3>();
            let shape = MeshColliderShape::triangle_list(vertices, triangles.to_vec())
                .map_err(|e| format!("add_trimesh_collider: {e}"))?;
            s.world
                .insert(id, MeshCollider { shape })
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.method(
        e,
        "add_heightfield_collider",
        &[Type::Int, Type::Int, Type::array(Type::Float), Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let side = |v: i64, what: &str| -> Result<u32, String> {
                u32::try_from(v)
                    .ok()
                    .filter(|n| (2..=MAX_HEIGHTFIELD_SIDE).contains(n))
                    .ok_or_else(|| {
                        format!("{what} must be between 2 and {MAX_HEIGHTFIELD_SIDE}, got {v}")
                    })
            };
            let rows = side(int(a, 1)?, "rows")?;
            let cols = side(int(a, 2)?, "cols")?;
            let samples = rows as usize * cols as usize;
            if samples > MAX_HEIGHTFIELD_SAMPLES {
                return Err(format!(
                    "a heightfield is limited to {MAX_HEIGHTFIELD_SAMPLES} samples, got {samples}"
                ));
            }
            let list = a
                .get(3)
                .and_then(Value::as_array)
                .ok_or("argument 3 must be a [float]")?;
            let list = list
                .try_borrow()
                .map_err(|_| "the heights array is in use".to_string())?;
            if list.len() != samples {
                return Err(format!(
                    "a {rows}x{cols} heightfield needs {samples} heights, got {}",
                    list.len()
                ));
            }
            let mut heights = Vec::with_capacity(samples);
            for (i, v) in list.iter().enumerate() {
                let h = v
                    .as_float()
                    .ok_or_else(|| format!("height {i} is not a float"))?;
                heights.push(finite_f32(h, "height")?);
            }
            drop(list);
            let size = finite3(vec3(a, 4)?, "size")?;
            if size.x <= 0.0 || size.z <= 0.0 {
                return Err(format!(
                    "the heightfield size needs positive X and Z extents, got {size}"
                ));
            }
            s.world
                .insert(
                    id,
                    MeshCollider {
                        shape: MeshColliderShape::Heightfield {
                            rows,
                            cols,
                            heights: heights.into(),
                            size,
                        },
                    },
                )
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    Ok(())
}
