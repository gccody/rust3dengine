//! Spark bindings for splines, path followers and patrols: curve queries and
//! edits on the `spline` module, mover control as entity methods, plus the
//! `on_path_end()` hook (see [`crate::paths`]).
//!
//! Spline functions take the entity holding the [`Spline`] and work in world
//! space, by distance along the curve in metres, so a script never deals
//! with the curve's parameterisation or its entity's transform. Every float
//! argument must be finite; indices are checked.

use ember_core::glam::Vec3;
use ember_core::{EntityId, NavPatrol, PathFollower, Spline, SplinePoint};
use spark::{HostRegistry, Type, Value};

use crate::bindings::{alive, boolean, entity, finite_f32, finite3, float, int, unit, vec3};
use crate::state::GameState;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

/// The live entity of argument `i`, which must hold a spline.
fn spline_entity(s: &GameState, a: &[Value], i: usize) -> Result<EntityId, String> {
    let id = entity(a, i)?;
    alive(s, id)?;
    if !s.world.has::<Spline>(id) {
        return Err(format!(
            "{} (entity {id}) has no spline component",
            s.world.name(id)
        ));
    }
    Ok(id)
}

/// The world-space path of the spline entity of argument 0.
fn path(s: &mut GameState, a: &[Value]) -> Result<ember_core::SplinePath, String> {
    let id = spline_entity(s, a, 0)?;
    let GameState { paths, world, .. } = s;
    paths
        .path_of(world, id)
        .cloned()
        .ok_or_else(|| format!("entity {id} has no spline component"))
}

/// Knot index argument `i` of a spline with `n` points (`n` itself allowed
/// when `inclusive`).
fn index(a: &[Value], i: usize, n: usize, inclusive: bool) -> Result<usize, String> {
    let v = int(a, i)?;
    let max = if inclusive { n } else { n.saturating_sub(1) };
    match usize::try_from(v) {
        Ok(v) if v <= max && (inclusive || n > 0) => Ok(v),
        _ => Err(format!(
            "point index {v} is out of range (the spline has {n} points)"
        )),
    }
}

/// `p` (world) in the local space of `id`.
fn to_local(s: &GameState, id: EntityId, p: Vec3) -> Result<Vec3, String> {
    let local = s
        .world
        .compute_global_transform(id)
        .0
        .inverse()
        .transform_point3(p);
    if local.is_finite() {
        Ok(local)
    } else {
        Err(format!("entity {id} has a degenerate transform"))
    }
}

/// The live entity of argument 0 with a component `C`.
fn with<C: hecs::Component>(s: &GameState, a: &[Value], what: &str) -> Result<EntityId, String> {
    let id = entity(a, 0)?;
    alive(s, id)?;
    if !s.world.has::<C>(id) {
        return Err(format!(
            "{} (entity {id}) has no {what} component",
            s.world.name(id)
        ));
    }
    Ok(id)
}

/// Registers the path bindings.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.hook(crate::paths::PATH_END_HOOK, &[]));
    register_spline(r)?;
    register_movers(r)?;
    Ok(())
}

fn register_spline(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.function(
        "spline",
        "length",
        std::slice::from_ref(&e),
        Type::Float,
        |s: &mut GameState, a: &[Value]| Ok(Value::Float(f64::from(path(s, a)?.length())))
    ));
    reg!(r.function(
        "spline",
        "point_at",
        &[e.clone(), Type::Float],
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let d = finite_f32(float(a, 1)?, "distance")?;
            Ok(Value::Vec3(path(s, a)?.point_at(d)))
        }
    ));
    reg!(r.function(
        "spline",
        "direction_at",
        &[e.clone(), Type::Float],
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let d = finite_f32(float(a, 1)?, "distance")?;
            Ok(Value::Vec3(path(s, a)?.direction_at(d)))
        }
    ));
    reg!(r.function(
        "spline",
        "closest_distance",
        &[e.clone(), Type::Vec3],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let p = finite3(vec3(a, 1)?, "point")?;
            Ok(Value::Float(f64::from(path(s, a)?.closest(p).0)))
        }
    ));
    reg!(r.function(
        "spline",
        "point_count",
        std::slice::from_ref(&e),
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let id = spline_entity(s, a, 0)?;
            let n = s.world.get::<Spline>(id).map_or(0, |sp| sp.points.len());
            Ok(Value::Int(n as i64))
        }
    ));
    reg!(r.function(
        "spline",
        "get_point",
        &[e.clone(), Type::Int],
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let id = spline_entity(s, a, 0)?;
            let points: Vec<Vec3> = s
                .world
                .get::<Spline>(id)
                .map(|sp| sp.points.iter().map(|p| p.position).collect())
                .unwrap_or_default();
            let i = index(a, 1, points.len(), false)?;
            let m = s.world.compute_global_transform(id).0;
            Ok(Value::Vec3(m.transform_point3(points[i])))
        }
    ));
    reg!(r.function(
        "spline",
        "set_point",
        &[e.clone(), Type::Int, Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = spline_entity(s, a, 0)?;
            let n = s.world.get::<Spline>(id).map_or(0, |sp| sp.points.len());
            let i = index(a, 1, n, false)?;
            let p = to_local(s, id, finite3(vec3(a, 2)?, "position")?)?;
            if let Some(mut sp) = s.world.get_mut::<Spline>(id) {
                sp.points[i].position = p;
            }
            unit()
        }
    ));
    reg!(r.function(
        "spline",
        "add_point",
        &[e.clone(), Type::Vec3],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let id = spline_entity(s, a, 0)?;
            let p = to_local(s, id, finite3(vec3(a, 1)?, "position")?)?;
            let mut sp = s
                .world
                .get_mut::<Spline>(id)
                .ok_or_else(|| format!("entity {id} has no spline component"))?;
            if sp.points.len() >= ember_core::spline::MAX_SPLINE_POINTS {
                return Err(format!(
                    "a spline holds at most {} points",
                    ember_core::spline::MAX_SPLINE_POINTS
                ));
            }
            sp.points.push(SplinePoint::new(p));
            Ok(Value::Int(sp.points.len() as i64 - 1))
        }
    ));
    reg!(r.function(
        "spline",
        "remove_point",
        &[e.clone(), Type::Int],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = spline_entity(s, a, 0)?;
            let n = s.world.get::<Spline>(id).map_or(0, |sp| sp.points.len());
            let i = index(a, 1, n, false)?;
            if let Some(mut sp) = s.world.get_mut::<Spline>(id) {
                sp.points.remove(i);
            }
            unit()
        }
    ));
    reg!(r.function(
        "spline",
        "is_closed",
        std::slice::from_ref(&e),
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = spline_entity(s, a, 0)?;
            Ok(Value::Bool(
                s.world.get::<Spline>(id).is_some_and(|sp| sp.closed),
            ))
        }
    ));
    reg!(r.function(
        "spline",
        "set_closed",
        &[e, Type::Bool],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = spline_entity(s, a, 0)?;
            let closed = boolean(a, 1)?;
            if let Some(mut sp) = s.world.get_mut::<Spline>(id) {
                sp.closed = closed;
            }
            unit()
        }
    ));
    Ok(())
}

fn register_movers(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.method(
        e.clone(),
        "add_spline",
        &[Type::array(Type::Vec3), Type::Bool],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let points = crate::bindings_physics::vec3_list(
                a,
                1,
                "points",
                ember_core::spline::MAX_SPLINE_POINTS,
            )?;
            let local = points
                .into_iter()
                .map(|p| to_local(s, id, p))
                .collect::<Result<Vec<_>, _>>()?;
            let closed = boolean(a, 2)?;
            s.world
                .insert(id, Spline::through(local, closed))
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "follow_path",
        &[Type::Entity],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let path = spline_entity(s, a, 1)?;
            if path == id {
                return Err(
                    "an entity cannot follow its own spline; put the spline on another entity"
                        .into(),
                );
            }
            if let Some(mut f) = s.world.get_mut::<PathFollower>(id) {
                f.path = path;
            } else {
                s.world
                    .insert(
                        id,
                        PathFollower {
                            path,
                            ..PathFollower::default()
                        },
                    )
                    .map_err(|e| e.to_string())?;
            }
            let start = s
                .world
                .get::<PathFollower>(id)
                .map_or(0.0, |f| f.start_distance);
            s.paths.follow(id, path, start);
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "stop_path",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = with::<PathFollower>(s, a, "path_follower")?;
            if !s.paths.set_following(id, false) {
                // Not started yet: it must not start on its own either.
                let path = s
                    .world
                    .get::<PathFollower>(id)
                    .map(|f| (f.path, f.start_distance));
                if let Some((p, d)) = path {
                    s.paths.follow(id, p, d);
                    s.paths.set_following(id, false);
                }
            }
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "resume_path",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = with::<PathFollower>(s, a, "path_follower")?;
            if !s.paths.set_following(id, true) {
                let path = s
                    .world
                    .get::<PathFollower>(id)
                    .map(|f| (f.path, f.start_distance));
                if let Some((p, d)) = path {
                    s.paths.follow(id, p, d);
                }
            }
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "path_finished",
        &[],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = with::<PathFollower>(s, a, "path_follower")?;
            Ok(Value::Bool(
                s.paths.follower(id).is_some_and(|f| f.finished),
            ))
        }
    ));
    reg!(r.property(
        e.clone(),
        "path_distance",
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = with::<PathFollower>(s, a, "path_follower")?;
            let d = match s.paths.follower(id) {
                Some(f) => f.distance,
                None => s
                    .world
                    .get::<PathFollower>(id)
                    .map_or(0.0, |f| f.start_distance),
            };
            Ok(Value::Float(f64::from(d)))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = with::<PathFollower>(s, a, "path_follower")?;
            let d = finite_f32(float(a, 1)?, "path_distance")?;
            if !s.paths.set_distance(id, d)
                && let Some(mut f) = s.world.get_mut::<PathFollower>(id)
            {
                f.start_distance = d;
            }
            unit()
        }
    ));
    reg!(r.property(
        e.clone(),
        "path_speed",
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = with::<PathFollower>(s, a, "path_follower")?;
            let v = s.world.get::<PathFollower>(id).map_or(0.0, |f| f.speed);
            Ok(Value::Float(f64::from(v)))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = with::<PathFollower>(s, a, "path_follower")?;
            let v = finite_f32(float(a, 1)?, "path_speed")?;
            if v < 0.0 {
                return Err(format!("path_speed must not be negative, got {v}"));
            }
            if let Some(mut f) = s.world.get_mut::<PathFollower>(id) {
                f.speed = v;
            }
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "start_patrol",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = with::<NavPatrol>(s, a, "nav_patrol")?;
            crate::paths::start_patrol(s, id);
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "stop_patrol",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = with::<NavPatrol>(s, a, "nav_patrol")?;
            crate::paths::stop_patrol(s, id);
            unit()
        }
    ));
    reg!(r.method(
        e,
        "patrol_index",
        &[],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let id = with::<NavPatrol>(s, a, "nav_patrol")?;
            Ok(Value::Int(s.paths.patrol(id).map_or(0, |p| p.index as i64)))
        }
    ));
    Ok(())
}
