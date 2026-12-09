//! Spark bindings for navigation: path queries on the `nav` module and agent control as
//! entity methods, plus the `on_destination_reached()` hook.
//!
//! Queries work on the running game's navmesh ([`crate::navigation`]); without one they
//! return empty results rather than errors, so scripts can check `nav.has_mesh()` once
//! and degrade gracefully. The plain queries use the default mesh (the lowest agent
//! type); the `*_for` variants take an agent type and use the mesh agents of that type
//! walk on. Agent methods require a live entity with a `NavAgent` component. Every float
//! argument must be finite.

use ember_core::glam::Vec3;
use ember_core::{EntityId, NavAgent};
use ember_navigation::{AgentState, PointKind, random_point, raycast};
use spark::{HostRegistry, Type, Value};

use crate::bindings::{alive, entity, finite_f32, finite3, float, int, unit, vec3};
use crate::navigation::QUERY_EXTENTS;
use crate::state::GameState;

/// Name of the hook called on an agent's entity when it reaches its destination.
pub const DESTINATION_REACHED_HOOK: &str = "on_destination_reached";

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

fn point(a: &[Value], i: usize, what: &str) -> Result<Vec3, String> {
    finite3(vec3(a, i)?, what)
}

fn vec3_array(points: impl IntoIterator<Item = Vec3>) -> Value {
    Value::array(points.into_iter().map(Value::Vec3).collect())
}

/// The live agent entity of argument 0.
fn agent(s: &GameState, a: &[Value]) -> Result<(EntityId, NavAgent), String> {
    let id = entity(a, 0)?;
    alive(s, id)?;
    let agent = s
        .world
        .get::<NavAgent>(id)
        .map(|c| *c)
        .ok_or_else(|| format!("entity {id} has no nav_agent component"))?;
    Ok((id, agent))
}

/// The agent type argument `i` (a non-negative int).
fn agent_type(a: &[Value], i: usize) -> Result<u32, String> {
    let t = int(a, i)?;
    u32::try_from(t).map_err(|_| format!("agent_type must be in 0..={}, got {t}", u32::MAX))
}

/// A smoothed path between two points on the mesh of `agent_type` (`None`: the default
/// mesh), empty without a mesh or a start on it, with its length as travelled (jump arcs
/// at their arc length).
fn find_path(
    s: &mut GameState,
    agent_type: Option<u32>,
    from: Vec3,
    to: Vec3,
) -> Option<(ember_navigation::NavPath, f32)> {
    let filter = match agent_type {
        Some(t) => s.navigation.filter_for(t),
        None => s.navigation.filter(),
    };
    let t = agent_type.unwrap_or_else(|| s.navigation.agent_types().next().unwrap_or(0));
    let (mesh, query) = s.navigation.query_parts_for(t);
    let mesh = mesh?;
    let path = query.find_path(mesh, from, to, QUERY_EXTENTS, &filter)?;
    let len = path.length_on(mesh);
    Some((path, len))
}

fn path_points(path: Option<(ember_navigation::NavPath, f32)>) -> Value {
    vec3_array(
        path.into_iter()
            .flat_map(|(p, _)| p.points.into_iter().map(|c| c.pos)),
    )
}

fn path_len(path: Option<(ember_navigation::NavPath, f32)>) -> Value {
    Value::Float(match path {
        Some((p, len)) if !p.partial => f64::from(len),
        _ => -1.0,
    })
}

/// Registers the navigation bindings.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.hook(DESTINATION_REACHED_HOOK, &[]));
    register_queries(r)?;
    register_agents(r)?;
    Ok(())
}

fn register_queries(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let v3 = Type::Vec3;
    reg!(r.function(
        "nav",
        "has_mesh",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Bool(s.navigation.mesh().is_some())) }
    ));
    reg!(r.function(
        "nav",
        "find_path",
        &[v3.clone(), v3.clone()],
        Type::Array(Box::new(Type::Vec3)),
        |s: &mut GameState, a: &[Value]| {
            let from = point(a, 0, "from")?;
            let to = point(a, 1, "to")?;
            let path = find_path(s, None, from, to);
            s.navigation.last_partial = path.as_ref().is_some_and(|(p, _)| p.partial);
            Ok(path_points(path))
        }
    ));
    reg!(r.function(
        "nav",
        "find_path_for",
        &[Type::Int, v3.clone(), v3.clone()],
        Type::Array(Box::new(Type::Vec3)),
        |s: &mut GameState, a: &[Value]| {
            let t = agent_type(a, 0)?;
            let from = point(a, 1, "from")?;
            let to = point(a, 2, "to")?;
            let path = find_path(s, Some(t), from, to);
            s.navigation.last_partial = path.as_ref().is_some_and(|(p, _)| p.partial);
            Ok(path_points(path))
        }
    ));
    reg!(r.function(
        "nav",
        "last_path_partial",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Bool(s.navigation.last_partial)) }
    ));
    reg!(r.function(
        "nav",
        "path_length",
        &[v3.clone(), v3.clone()],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let from = point(a, 0, "from")?;
            let to = point(a, 1, "to")?;
            Ok(path_len(find_path(s, None, from, to)))
        }
    ));
    reg!(r.function(
        "nav",
        "path_length_for",
        &[Type::Int, v3.clone(), v3.clone()],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let t = agent_type(a, 0)?;
            let from = point(a, 1, "from")?;
            let to = point(a, 2, "to")?;
            Ok(path_len(find_path(s, Some(t), from, to)))
        }
    ));
    reg!(r.function(
        "nav",
        "is_reachable",
        &[v3.clone(), v3.clone()],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let from = point(a, 0, "from")?;
            let to = point(a, 1, "to")?;
            Ok(Value::Bool(
                find_path(s, None, from, to).is_some_and(|(p, _)| !p.partial),
            ))
        }
    ));
    reg!(r.function(
        "nav",
        "is_reachable_for",
        &[Type::Int, v3.clone(), v3.clone()],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let t = agent_type(a, 0)?;
            let from = point(a, 1, "from")?;
            let to = point(a, 2, "to")?;
            Ok(Value::Bool(
                find_path(s, Some(t), from, to).is_some_and(|(p, _)| !p.partial),
            ))
        }
    ));
    reg!(r.function(
        "nav",
        "closest_point_for",
        &[Type::Int, v3.clone()],
        v3.clone(),
        |s: &mut GameState, a: &[Value]| {
            let t = agent_type(a, 0)?;
            let p = point(a, 1, "point")?;
            let filter = s.navigation.filter_for(t);
            let q = s
                .navigation
                .agent_mesh(t)
                .and_then(|m| m.find_nearest_poly(p, QUERY_EXTENTS, &filter))
                .map_or(p, |(_, q)| q);
            Ok(Value::Vec3(q))
        }
    ));
    reg!(r.function(
        "nav",
        "has_mesh_for",
        &[Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let t = agent_type(a, 0)?;
            Ok(Value::Bool(s.navigation.mesh_for(t).is_some()))
        }
    ));
    reg!(r.function(
        "nav",
        "agent_types",
        &[],
        Type::Array(Box::new(Type::Int)),
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::array(
                s.navigation
                    .agent_types()
                    .map(|t| Value::Int(i64::from(t)))
                    .collect(),
            ))
        }
    ));
    reg!(r.function(
        "nav",
        "closest_point",
        std::slice::from_ref(&v3),
        v3.clone(),
        |s: &mut GameState, a: &[Value]| {
            let p = point(a, 0, "point")?;
            let filter = s.navigation.filter();
            let q = s
                .navigation
                .mesh()
                .and_then(|m| m.find_nearest_poly(p, QUERY_EXTENTS, &filter))
                .map_or(p, |(_, q)| q);
            Ok(Value::Vec3(q))
        }
    ));
    reg!(r.function(
        "nav",
        "is_on_mesh",
        std::slice::from_ref(&v3),
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let p = point(a, 0, "point")?;
            let filter = s.navigation.filter();
            let on = s
                .navigation
                .mesh()
                .and_then(|m| m.find_nearest_poly(p, Vec3::new(0.05, 1.0, 0.05), &filter))
                .is_some();
            Ok(Value::Bool(on))
        }
    ));
    reg!(r.function(
        "nav",
        "raycast",
        &[v3.clone(), v3.clone()],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let from = point(a, 0, "from")?;
            let to = point(a, 1, "to")?;
            let filter = s.navigation.filter();
            let hit = s.navigation.mesh().and_then(|m| {
                let (start, sp) = m.find_nearest_poly(from, QUERY_EXTENTS, &filter)?;
                raycast(m, start, sp, to, &filter)
            });
            match hit {
                Some(h) => {
                    s.navigation.last_hit = (h.point, h.normal);
                    Ok(Value::Bool(h.hit))
                }
                None => {
                    // Off the mesh: nothing is walkable.
                    s.navigation.last_hit = (from, Vec3::ZERO);
                    Ok(Value::Bool(true))
                }
            }
        }
    ));
    reg!(r.function(
        "nav",
        "hit_point",
        &[],
        v3.clone(),
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Vec3(s.navigation.last_hit.0)) }
    ));
    reg!(r.function(
        "nav",
        "hit_normal",
        &[],
        v3.clone(),
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Vec3(s.navigation.last_hit.1)) }
    ));
    reg!(r.function(
        "nav",
        "random_point",
        &[],
        v3.clone(),
        |s: &mut GameState, _a: &[Value]| {
            let filter = s.navigation.filter();
            let mut rng = *s.navigation.rng();
            let p = s
                .navigation
                .mesh()
                .and_then(|m| random_point(m, &filter, &mut rng))
                .map_or(Vec3::ZERO, |(_, p)| p);
            *s.navigation.rng() = rng;
            Ok(Value::Vec3(p))
        }
    ));
    reg!(r.function(
        "nav",
        "random_point_near",
        &[v3.clone(), Type::Float],
        v3.clone(),
        |s: &mut GameState, a: &[Value]| {
            let center = point(a, 0, "center")?;
            let radius = finite_f32(float(a, 1)?, "radius")?;
            if radius < 0.0 {
                return Err(format!("radius must not be negative, got {radius}"));
            }
            let filter = s.navigation.filter();
            let mut rng = *s.navigation.rng();
            let default = s.navigation.agent_types().next().unwrap_or(0);
            let (mesh, query) = s.navigation.query_parts_for(default);
            let p = mesh
                .and_then(|m| {
                    let (start, sp) = m.find_nearest_poly(center, QUERY_EXTENTS, &filter)?;
                    query.random_point_around(m, start, sp, radius, &filter, &mut rng)
                })
                .map_or(center, |(_, p)| p);
            *s.navigation.rng() = rng;
            Ok(Value::Vec3(p))
        }
    ));
    reg!(r.function(
        "nav",
        "set_area_cost",
        &[Type::Int, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let area = int(a, 0)?;
            let cost = finite_f32(float(a, 1)?, "cost")?;
            let ok = u8::try_from(area).is_ok_and(|ar| s.navigation.set_area_cost(ar, cost));
            if !ok {
                return Err(format!(
                    "area must be in 0..{} and cost non-negative (got area {area}, cost {cost})",
                    ember_navigation::MAX_AREAS
                ));
            }
            unit()
        }
    ));
    reg!(r.function(
        "nav",
        "area_cost",
        &[Type::Int],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let area = int(a, 0)?;
            let costs = s.navigation.area_costs();
            let i = usize::try_from(area)
                .ok()
                .filter(|&i| i < costs.len())
                .ok_or_else(|| format!("area must be in 0..{}, got {area}", costs.len()))?;
            Ok(Value::Float(f64::from(costs[i])))
        }
    ));
    Ok(())
}

fn register_agents(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.method(
        e.clone(),
        "set_destination",
        &[Type::Vec3],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let (id, _) = agent(s, a)?;
            let target = point(a, 1, "destination")?;
            Ok(Value::Bool(s.navigation.set_destination(id, target)))
        }
    ));
    reg!(r.method(
        e.clone(),
        "stop_navigation",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let (id, _) = agent(s, a)?;
            s.navigation.stop(id);
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "has_path",
        &[],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let (id, _) = agent(s, a)?;
            let pending = s.navigation.path_pending(id);
            Ok(Value::Bool(
                !pending && s.navigation.agent(id).is_some_and(|ag| ag.has_path()),
            ))
        }
    ));
    reg!(r.method(
        e.clone(),
        "path_pending",
        &[],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let (id, _) = agent(s, a)?;
            Ok(Value::Bool(s.navigation.path_pending(id)))
        }
    ));
    reg!(r.method(
        e.clone(),
        "remaining_distance",
        &[],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let (id, _) = agent(s, a)?;
            let d = s
                .navigation
                .agent(id)
                .map_or(0.0, |ag| ag.remaining_distance());
            Ok(Value::Float(f64::from(d)))
        }
    ));
    reg!(r.method(
        e.clone(),
        "nav_velocity",
        &[],
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let (id, _) = agent(s, a)?;
            Ok(Value::Vec3(
                s.navigation.agent(id).map_or(Vec3::ZERO, |ag| ag.vel),
            ))
        }
    ));
    reg!(r.method(
        e.clone(),
        "is_path_partial",
        &[],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let (id, _) = agent(s, a)?;
            Ok(Value::Bool(
                s.navigation.agent(id).is_some_and(|ag| ag.is_partial()),
            ))
        }
    ));
    reg!(r.method(
        e.clone(),
        "destination",
        &[],
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let (id, _) = agent(s, a)?;
            let pos = s.world.compute_global_transform(id).translation();
            Ok(Value::Vec3(s.navigation.destination(id).unwrap_or(pos)))
        }
    ));
    reg!(r.method(
        e.clone(),
        "nav_path",
        &[],
        Type::Array(Box::new(Type::Vec3)),
        |s: &mut GameState, a: &[Value]| {
            let (id, _) = agent(s, a)?;
            let corners: Vec<Vec3> = s
                .navigation
                .agent(id)
                .filter(|ag| ag.has_path() && ag.state != AgentState::Arrived)
                .map(|ag| ag.corners().iter().map(|c| c.pos).collect())
                .unwrap_or_default();
            Ok(vec3_array(corners))
        }
    ));
    reg!(r.method(
        e.clone(),
        "nav_warp",
        &[Type::Vec3],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let (id, ag) = agent(s, a)?;
            let p = point(a, 1, "position")?;
            let filter = s.navigation.filter_for(ag.agent_type);
            let Some(q) = s
                .navigation
                .agent_mesh(ag.agent_type)
                .and_then(|m| {
                    m.find_nearest_poly(p - Vec3::Y * ag.base_offset, QUERY_EXTENTS, &filter)
                })
                .map(|(_, q)| q)
            else {
                return Ok(Value::Bool(false));
            };
            let target = q + Vec3::Y * ag.base_offset;
            let local = match s.world.parent(id) {
                Some(parent) => s
                    .world
                    .compute_global_transform(parent)
                    .0
                    .inverse()
                    .transform_point3(target),
                None => target,
            };
            if let Some(mut t) = s.world.get_mut::<ember_core::Transform>(id) {
                t.translation = local;
            }
            s.navigation.warp(id, target);
            Ok(Value::Bool(true))
        }
    ));
    reg!(r.method(
        e.clone(),
        "is_on_nav_link",
        &[],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let (id, _) = agent(s, a)?;
            Ok(Value::Bool(s.navigation.agent(id).is_some_and(|ag| {
                matches!(ag.state, AgentState::OnLink { .. })
            })))
        }
    ));
    reg!(r.method(
        e.clone(),
        "nav_link_kind",
        &[],
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let (id, _) = agent(s, a)?;
            let kind = s
                .navigation
                .agent(id)
                .and_then(|ag| ag.link_progress())
                .map_or("", |(_, k, _)| k.name());
            Ok(Value::str(kind))
        }
    ));
    reg!(r.method(
        e.clone(),
        "nav_link_progress",
        &[],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let (id, _) = agent(s, a)?;
            let t = s
                .navigation
                .agent(id)
                .and_then(|ag| ag.link_progress())
                .map_or(-1.0, |(_, _, t)| f64::from(t));
            Ok(Value::Float(t))
        }
    ));
    reg!(r.method(
        e.clone(),
        "next_nav_corner",
        &[],
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let (id, _) = agent(s, a)?;
            let pos = s.world.compute_global_transform(id).translation();
            let next = s
                .navigation
                .agent(id)
                .and_then(|ag| ag.corners().get(1).map(|c| (c.pos, c.kind)))
                .filter(|(_, k)| *k != PointKind::Start)
                .map_or(pos, |(p, _)| p);
            Ok(Value::Vec3(next))
        }
    ));
    reg!(r.property(
        e.clone(),
        "nav_speed",
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let (_, ag) = agent(s, a)?;
            Ok(Value::Float(f64::from(ag.speed)))
        },
        |s: &mut GameState, a: &[Value]| {
            let (id, _) = agent(s, a)?;
            let v = finite_f32(float(a, 1)?, "nav_speed")?;
            if v < 0.0 {
                return Err(format!("nav_speed must not be negative, got {v}"));
            }
            if let Some(mut c) = s.world.get_mut::<NavAgent>(id) {
                c.speed = v;
            }
            unit()
        }
    ));
    Ok(())
}
