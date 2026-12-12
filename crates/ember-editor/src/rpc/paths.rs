//! JSON-RPC methods for paths and patrols: creating splines and editing
//! their points, giving objects a path to follow or waypoints to patrol,
//! and reading where followers and patrols are while the game runs. They
//! mirror the scene view's point handles and the inspector (see
//! [`crate::core::splines`]), so automation clients lay out routes the way
//! a designer does. Kept in their own table like [`super::level`];
//! `rpc.methods` and `docs/rpc.md` list it.

use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{EntityId, Spline};
use serde_json::{Value, json};

use super::methods::{
    MethodDoc, finite_param, from_editor, opt_bool, opt_id, param, req_id, require_entity,
    vec3_param,
};
use super::server::RpcError;
use crate::core::EditorCore;
use crate::core::splines::{self, PointPart};

/// The path methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "spline.create",
        params: "name?: string (\"Path\"), position?: [x,y,z] (origin), points?: [[x,y,z]] (world; default a three-point curve), closed?: bool (false), parent?: int",
        doc: "Create a path: an entity with a `spline` component (points stored in its local space). One undo step. Returns {id}.",
    },
    MethodDoc {
        name: "spline.info",
        params: "id: int",
        doc: "A spline in world space: {points: [[x,y,z]], modes: [\"Auto\"|\"Linear\"|\"Mirrored\"|\"Broken\"], closed, length, followers: [int]} (followers: entities whose path follower uses it).",
    },
    MethodDoc {
        name: "spline.sample",
        params: "id: int, distance: float",
        doc: "The point `distance` metres along the curve (wrapped round a closed one, clamped on an open one) and the direction of travel there: {point, direction}.",
    },
    MethodDoc {
        name: "spline.add_point",
        params: "id: int, after?: int (the end), position?: [x,y,z] (world; default halfway along the next segment or one step past the end)",
        doc: "Add a point after point `after`. One undo step. Returns {index}.",
    },
    MethodDoc {
        name: "spline.move_point",
        params: "id: int, index: int, position: [x,y,z] (world), part?: \"point\"|\"in\"|\"out\" (\"point\")",
        doc: "Move a point, or one of its handles (a smooth point's handle drag makes them mirrored). One undo step.",
    },
    MethodDoc {
        name: "spline.remove_point",
        params: "id: int, index: int",
        doc: "Remove a point. One undo step.",
    },
    MethodDoc {
        name: "spline.drop_to_ground",
        params: "id: int, height?: float (0)",
        doc: "Put every point on the surface under it (meshes, else the ground plane y = 0), `height` metres above it. One undo step. Returns {moved}.",
    },
    MethodDoc {
        name: "path.follow",
        params: "id: int, path: int",
        doc: "Make `id` follow `path`'s spline: adds a `path_follower` (or points its existing one at `path`). One undo step.",
    },
    MethodDoc {
        name: "path.new_for",
        params: "id: int",
        doc: "Create a path starting at `id` (three points ahead of it) and make `id` follow it, as one undo step. Returns {path}.",
    },
    MethodDoc {
        name: "patrol.add_waypoint",
        params: "id: int, position: [x,y,z], after?: int (the end)",
        doc: "Add a waypoint to `id`'s `nav_patrol` (adding the patrol and a `nav_agent` when it has none). One undo step. Returns {index}.",
    },
    MethodDoc {
        name: "patrol.move_waypoint",
        params: "id: int, index: int, position: [x,y,z]",
        doc: "Move a patrol waypoint. One undo step.",
    },
    MethodDoc {
        name: "patrol.remove_waypoint",
        params: "id: int, index: int",
        doc: "Remove a patrol waypoint. One undo step.",
    },
    MethodDoc {
        name: "play.path_state",
        params: "id: int",
        doc: "While playing: where a path follower and a patrol on `id` are: {follower: null | {distance, forward, playing, finished}, patrol: null | {index, points, playing, finished}} (null before their first step or when not playing).",
    },
];

fn req_vec3(p: &Value, name: &str) -> Result<Vec3, RpcError> {
    let v = vec3_param(p, name)?
        .ok_or_else(|| RpcError::invalid_params(format!("missing `{name}` ([x, y, z])")))?;
    finite3(v, name)
}

fn finite3(v: Vec3, name: &str) -> Result<Vec3, RpcError> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(RpcError::invalid_params(format!("`{name}` must be finite")))
    }
}

fn req_index(p: &Value, name: &str) -> Result<usize, RpcError> {
    param(p, name)
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .ok_or_else(|| RpcError::invalid_params(format!("missing non-negative integer `{name}`")))
}

fn opt_index(p: &Value, name: &str) -> Result<Option<usize>, RpcError> {
    match param(p, name) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => req_index(p, name).map(Some),
    }
}

fn points_param(p: &Value) -> Result<Option<Vec<Vec3>>, RpcError> {
    match param(p, "points") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let list: Vec<[f32; 3]> = serde_json::from_value(v.clone())
                .map_err(|_| RpcError::invalid_params("`points` must be [[x, y, z], ...]"))?;
            list.into_iter()
                .map(|a| finite3(Vec3::from_array(a), "points"))
                .collect::<Result<Vec<_>, _>>()
                .map(Some)
        }
    }
}

fn part_param(p: &Value) -> Result<PointPart, RpcError> {
    match param(p, "part").and_then(Value::as_str) {
        None | Some("point") => Ok(PointPart::Point),
        Some("in") => Ok(PointPart::In),
        Some("out") => Ok(PointPart::Out),
        Some(other) => Err(RpcError::invalid_params(format!(
            "unknown part `{other}` (use \"point\", \"in\" or \"out\")"
        ))),
    }
}

fn spline_id(core: &EditorCore, p: &Value) -> Result<EntityId, RpcError> {
    let id = req_id(p, "id")?;
    require_entity(core.active_world(), id)?;
    if !core.active_world().has::<Spline>(id) {
        return Err(RpcError::invalid_params(format!(
            "entity {id} has no spline"
        )));
    }
    Ok(id)
}

/// Handles a path method; `None` when `method` is not one.
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "spline.create" => (|| {
            let name = param(p, "name").and_then(Value::as_str).unwrap_or("Path");
            let at = vec3_param(p, "position")?
                .map(|v| finite3(v, "position"))
                .transpose()?
                .unwrap_or(Vec3::ZERO);
            let points = points_param(p)?;
            let closed = opt_bool(p, "closed")?.unwrap_or(false);
            let parent = opt_id(p, "parent")?;
            let id = core
                .create_path(name, at, points.as_deref(), closed, parent)
                .map_err(from_editor)?;
            Ok(json!({ "id": id.0 }))
        })(),
        "spline.info" => (|| {
            let id = spline_id(core, p)?;
            let world = core.active_world();
            let s = world
                .get::<Spline>(id)
                .map(|s| (*s).clone())
                .unwrap_or_default();
            let points: Vec<[f32; 3]> = splines::world_points(world, id)
                .into_iter()
                .map(|v| v.to_array())
                .collect();
            let modes: Vec<String> = s.points.iter().map(|k| format!("{:?}", k.mode)).collect();
            let length = splines::world_path(world, id).map_or(0.0, |path| path.length());
            let followers: Vec<u64> = splines::followers_of(world, id)
                .into_iter()
                .map(|e| e.0)
                .collect();
            Ok(json!({
                "points": points,
                "modes": modes,
                "closed": s.closed,
                "length": length,
                "followers": followers,
            }))
        })(),
        "spline.sample" => (|| {
            let id = spline_id(core, p)?;
            let d = finite_param(p, "distance")?
                .ok_or_else(|| RpcError::invalid_params("missing number `distance`"))?;
            let path = splines::world_path(core.active_world(), id).unwrap_or_default();
            Ok(json!({
                "point": path.point_at(d).to_array(),
                "direction": path.direction_at(d).to_array(),
            }))
        })(),
        "spline.add_point" => (|| {
            let id = spline_id(core, p)?;
            let after = opt_index(p, "after")?;
            let at = vec3_param(p, "position")?
                .map(|v| finite3(v, "position"))
                .transpose()?;
            let index = core.spline_add_point(id, after, at).map_err(from_editor)?;
            Ok(json!({ "index": index }))
        })(),
        "spline.move_point" => (|| {
            let id = spline_id(core, p)?;
            let index = req_index(p, "index")?;
            let at = req_vec3(p, "position")?;
            let part = part_param(p)?;
            core.spline_move_point(id, index, part, at)
                .map_err(from_editor)?;
            Ok(json!({}))
        })(),
        "spline.remove_point" => (|| {
            let id = spline_id(core, p)?;
            let index = req_index(p, "index")?;
            core.spline_remove_point(id, index).map_err(from_editor)?;
            Ok(json!({}))
        })(),
        "spline.drop_to_ground" => (|| {
            let id = spline_id(core, p)?;
            let height = finite_param(p, "height")?.unwrap_or(0.0);
            let moved = core
                .spline_snap_to_ground(id, height)
                .map_err(from_editor)?;
            Ok(json!({ "moved": moved }))
        })(),
        "path.follow" => (|| {
            let id = req_id(p, "id")?;
            let path = req_id(p, "path")?;
            core.follow_path(id, path).map_err(from_editor)?;
            Ok(json!({}))
        })(),
        "path.new_for" => (|| {
            let id = req_id(p, "id")?;
            let path = core.new_path_for(id).map_err(from_editor)?;
            Ok(json!({ "path": path.0 }))
        })(),
        "patrol.add_waypoint" => (|| {
            let id = req_id(p, "id")?;
            let at = req_vec3(p, "position")?;
            let after = opt_index(p, "after")?;
            let index = core
                .patrol_add_waypoint(id, after, at)
                .map_err(from_editor)?;
            Ok(json!({ "index": index }))
        })(),
        "patrol.move_waypoint" => (|| {
            let id = req_id(p, "id")?;
            let index = req_index(p, "index")?;
            let at = req_vec3(p, "position")?;
            core.patrol_move_waypoint(id, index, at)
                .map_err(from_editor)?;
            Ok(json!({}))
        })(),
        "patrol.remove_waypoint" => (|| {
            let id = req_id(p, "id")?;
            let index = req_index(p, "index")?;
            core.patrol_remove_waypoint(id, index)
                .map_err(from_editor)?;
            Ok(json!({}))
        })(),
        "play.path_state" => (|| {
            let id = req_id(p, "id")?;
            let Some(play) = core.play.as_ref() else {
                return Ok(json!({ "follower": null, "patrol": null }));
            };
            let paths = &play.sim.state.paths;
            let follower = paths.follower(id).map(|f| {
                json!({
                    "distance": f.distance,
                    "forward": f.forward,
                    "playing": f.playing,
                    "finished": f.finished,
                })
            });
            let patrol = paths.patrol(id).map(|s| {
                json!({
                    "index": s.index,
                    "points": s.points.iter().map(|v| v.to_array()).collect::<Vec<_>>(),
                    "playing": s.playing,
                    "finished": s.finished,
                })
            });
            Ok(json!({ "follower": follower, "patrol": patrol }))
        })(),
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::super::methods::{Effects, dispatch as rpc};
    use super::*;

    fn call(core: &mut EditorCore, method: &str, params: Value) -> Result<Value, RpcError> {
        rpc(core, None, method, &params, &mut Effects::default())
    }

    #[test]
    fn a_path_is_laid_out_and_ridden_over_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let made = call(
            &mut core,
            "spline.create",
            json!({"name": "Rail", "position": [0, 3, 0], "points": [[0, 3, 0], [6, 3, 0]]}),
        )
        .unwrap();
        let path = made["id"].as_u64().unwrap();
        let added = call(
            &mut core,
            "spline.add_point",
            json!({"id": path, "position": [6, 3, 6]}),
        )
        .unwrap();
        assert_eq!(added["index"], 2);
        call(
            &mut core,
            "spline.move_point",
            json!({"id": path, "index": 2, "position": [6, 3, 8]}),
        )
        .unwrap();
        let info = call(&mut core, "spline.info", json!({"id": path})).unwrap();
        assert_eq!(info["points"][2], json!([6.0, 3.0, 8.0]));
        assert_eq!(info["closed"], false);
        let length = info["length"].as_f64().unwrap();
        assert!(length > 13.9 && length < 16.0, "{length}");
        let sample = call(
            &mut core,
            "spline.sample",
            json!({"id": path, "distance": 0}),
        )
        .unwrap();
        assert_eq!(sample["point"], json!([0.0, 3.0, 0.0]));
        let cart = core.create_entity("Cart", None, None).unwrap();
        call(
            &mut core,
            "path.follow",
            json!({"id": cart.0, "path": path}),
        )
        .unwrap();
        let info = call(&mut core, "spline.info", json!({"id": path})).unwrap();
        assert_eq!(info["followers"], json!([cart.0]));
        // Bad input is an error, not a crash.
        assert!(
            call(
                &mut core,
                "spline.remove_point",
                json!({"id": path, "index": 9})
            )
            .is_err()
        );
        assert!(
            call(
                &mut core,
                "spline.move_point",
                json!({"id": path, "index": 0, "position": [0, 0, 0], "part": "middle"})
            )
            .is_err()
        );
        assert!(call(&mut core, "spline.info", json!({"id": cart.0})).is_err());
        assert!(
            call(
                &mut core,
                "path.follow",
                json!({"id": cart.0, "path": cart.0})
            )
            .is_err()
        );
        // Play: the cart rides it.
        core.start_play().unwrap();
        core.step(30, 1.0 / 60.0).unwrap();
        let state = call(&mut core, "play.path_state", json!({"id": cart.0})).unwrap();
        let d = state["follower"]["distance"].as_f64().unwrap();
        assert!(d > 1.0, "{state}");
        assert_eq!(state["patrol"], Value::Null);
        core.stop_play();
        let state = call(&mut core, "play.path_state", json!({"id": cart.0})).unwrap();
        assert_eq!(state["follower"], Value::Null);
    }

    #[test]
    fn patrol_waypoints_and_new_paths_over_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let guard = core.create_entity("Guard", None, None).unwrap();
        for (i, at) in [[1, 0, 0], [1, 0, 4]].iter().enumerate() {
            let r = call(
                &mut core,
                "patrol.add_waypoint",
                json!({"id": guard.0, "position": at}),
            )
            .unwrap();
            assert_eq!(r["index"], i);
        }
        call(
            &mut core,
            "patrol.move_waypoint",
            json!({"id": guard.0, "index": 1, "position": [2, 0, 4]}),
        )
        .unwrap();
        call(
            &mut core,
            "patrol.remove_waypoint",
            json!({"id": guard.0, "index": 0}),
        )
        .unwrap();
        assert_eq!(
            core.world
                .get::<ember_runtime::core::NavPatrol>(guard)
                .unwrap()
                .waypoints,
            vec![Vec3::new(2.0, 0.0, 4.0)]
        );
        let r = call(&mut core, "path.new_for", json!({"id": guard.0})).unwrap();
        let path = EntityId(r["path"].as_u64().unwrap());
        assert!(core.world.has::<Spline>(path));
        let moved = call(
            &mut core,
            "spline.drop_to_ground",
            json!({"id": path.0, "height": 0.5}),
        )
        .unwrap();
        assert!(moved["moved"].as_u64().unwrap() > 0);
    }
}
