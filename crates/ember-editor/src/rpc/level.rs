//! JSON-RPC methods for level design: surface ray casts, vertex snapping,
//! placing objects on surfaces, parametric blockout pieces and array
//! duplication. They mirror the viewport tools (hold V to vertex-snap,
//! surface snapping, Create > Blockout, Duplicate Array) so automation
//! clients build levels the way a designer does. Kept in their own table
//! like [`super::gameplay`]; `rpc.methods` and `docs/rpc.md` list it.

use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::{Blockout, EntityId, Transform};
use serde_json::{Value, json};

use super::methods::{
    MethodDoc, finite_param, from_editor, id_list, opt_bool, opt_id, param, req_id, vec3_param,
};
use super::server::RpcError;
use crate::core::arrange::Arrange;
use crate::core::piece_look::PieceLook;
use crate::core::{EditorCore, SurfaceHit, blockout};

/// The level-design methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "level.raycast",
        params: "origin: [x,y,z], direction: [x,y,z], exclude?: [int], ground?: bool (true)",
        doc: "Cast a ray against the triangles of the visible meshes (skipping `exclude` and their descendants) and, unless `ground: false`, the ground plane y = 0. Returns {hit: null | {entity (null for the ground), point, normal, distance}}.",
    },
    MethodDoc {
        name: "level.nearest_vertex",
        params: "point: [x,y,z], exclude?: [int], max_distance?: float (1)",
        doc: "The mesh vertex nearest to `point` within `max_distance` (vertices of `exclude` and their descendants ignored). Returns {vertex: [x,y,z] | null}.",
    },
    MethodDoc {
        name: "level.snap_vertex",
        params: "ids: [int], target: [x,y,z], source?: [x,y,z], max_distance?: float (1)",
        doc: "Vertex snapping: move the objects so their vertex nearest to `source` (default: nearest to `target`) lands exactly on the scene vertex nearest to `target` (within `max_distance`). One undo step. Returns {source, target, offset}.",
    },
    MethodDoc {
        name: "level.place_on_surface",
        params: "ids: [int], origin: [x,y,z], direction: [x,y,z], align?: bool (false)",
        doc: "Surface snapping: cast the ray (ignoring the objects themselves) and rest the objects' lowest point on the surface it hits (meshes, else the ground plane); `align` turns their up axis to the surface normal. The objects move rigidly around the first one's origin. One undo step. Returns the hit.",
    },
    MethodDoc {
        name: "level.blockout_create",
        params: "blockout?: object ({shape: {Stairs: {height, length, width, steps (0: from the height)}}}, {shape: {Ramp: {height, length, width}}} or {shape: {Wall: {length, height, thickness, opening_width, opening_height, sill, offset}}} or {shape: {Platform: {width, depth, height}}} or {shape: {Pillar: {width, depth, height, round}}}, pivot?: \"LowEdge\"|\"Center\"; default stairs), position?: [x,y,z], yaw_degrees?: float, parent?: int",
        doc: "Create a parametric blockout piece: a static root with the `blockout` component and generated, collidable parts (tagged `blockout_part`) standing on its origin. Stairs and ramps climb along +Z, by default starting at the origin (pivot `LowEdge`; `Center` centres them on it). One undo step. Returns {id, parts}.",
    },
    MethodDoc {
        name: "level.blockout_set",
        params: "id: int, blockout: object",
        doc: "Change a blockout piece's parameters and regenerate its parts (existing parts are reused; their material and collider settings carry over; untagged children are kept). A `pivot` given in `blockout` moves the piece's origin without moving its geometry. One undo step each. component.set/patch on `blockout` regenerate too. Returns {id, parts}.",
    },
    MethodDoc {
        name: "level.resize_face",
        params: "id: int, face: \"+x\"|\"-x\"|\"+y\"|\"-y\"|\"+z\"|\"-z\", size: float (0.01..=10000)",
        doc: "Brush-style resize: make the object's mesh measure `size` metres (world) along the axis of `face` (in its local space) by moving that face; the opposite face stays where it is. One undo step. Returns {transform}.",
    },
    MethodDoc {
        name: "level.extrude_face",
        params: "id: int, face: \"+x\"|\"-x\"|\"+y\"|\"-y\"|\"+z\"|\"-z\", distance: float (0.01..=10000)",
        doc: "Extrude a face of a box (a cube primitive without children) into a new box `distance` metres thick, attached flush to that face with the same section, orientation, material and physics. One undo step. Returns {id} of the new box.",
    },
    MethodDoc {
        name: "level.extrude_blockout",
        params: "id: int, side: \"+x\"|\"-x\"|\"top\"|\"+z\"|\"-z\", distance: float (0.01..=1000, local units)",
        doc: "ProBuilder-style extrusion of a parametric blockout piece: add a new piece `distance` deep touching that side of it (local axes; +z is a ramp's or stair flight's high end), with the same rotation and scale. Platforms grow a platform from any side (stacked on the top), pillars a pillar; walls continue along their length (no opening), rise on top or thicken; the high end of a ramp or stairs grows a landing level with its top and their sides another flight. One undo step. Returns {id} of the new piece.",
    },
    MethodDoc {
        name: "level.scatter",
        params: "prefabs: [string], points: [[x,y,z]] (brush centres on surfaces), normal?: [x,y,z] ([0,1,0]), radius?: float (3), density?: float (0.1 per m²), random_rotation?: bool (true), scale_min?: float (0.8), scale_max?: float (1.2), align_to_normal?: bool (false), surfaces?: \"any\"|\"stroke_start\"|\"selected\" (any), max_slope?: float (90, degrees), avoid_overlaps?: bool (false), seed?: int (0), erase?: bool (false)",
        doc: "The scatter brush as one stroke (one undo step): at each point, place prefab instances at random spots of the disc, each resting on the surface under it, at least the density's spacing apart (also from props already there), turned and sized at random; surface filters skip spots on other objects than the one under the first point (`stroke_start`) or than the selected objects and their children (`selected`), surfaces steeper than `max_slope`, and with `avoid_overlaps` spots where the prop would poke into another object; they go into a folder tagged `scatter` (\"Scatter: <prefab>\") in the active folder, or at the scene root without one. With `erase`, remove instead the scattered instances of those prefabs (of any when `prefabs` is empty) within the disc. The same seed gives the same result. Returns {placed: [int], erased: int}.",
    },
    MethodDoc {
        name: "level.arrange",
        params: "ids: [int], op: \"align_x\"|\"align_y\"|\"align_z\"|\"distribute_x\"|\"distribute_y\"|\"distribute_z\"|\"snap_to_grid\"|\"align_to_surface\"|\"drop_to_floor\", step?: float (snap_to_grid; 1)",
        doc: "Edit › Arrange: align the objects' origins on an axis to the first object's, space them evenly along an axis between the outermost two (order kept), round each origin (pivot) to the grid of `step`, rest each object's lowest point on the surface under its pivot turned to its slope, or drop it straight down (keeping its rotation) onto the highest surface under its footprint. Surfaces count from the object's top down, so one it is sunk into is the one below; with no surface below it is an error. Align and distribute need two objects. Objects move rigidly with their children. One undo step. Returns {moved}.",
    },
    MethodDoc {
        name: "play.from_here",
        params: "position?: [x,y,z] | origin: [x,y,z], direction: [x,y,z], keep_on_restart?: bool (true)",
        doc: "Play From Here: start (or restart) play mode with the player standing on `position`, or on the surface the ray hits (as level.placement_point). With `keep_on_restart`, the game restarting its scene (`scene.load(scene.current())`) starts the player there again. The player is the first active entity tagged `player`, else the first with a CharacterController; it is moved before any `on_start` runs, and the edited scene is untouched. Returns {player: int | null, position: [x,y,z] | null} (the player's origin in the game).",
    },
    MethodDoc {
        name: "play.characters",
        params: "(none)",
        doc: "While playing: every active character (character controller and collider) with what its last move found, what View › Character collision draws: [{id, name, position, collider, moved, grounded, sliding, on_wall, on_ceiling, ground_point, ground_normal, wall_normal}] (`moved` false until it moved as a character). Empty when not playing.",
    },
    MethodDoc {
        name: "entity.piece_look",
        params: "id: int",
        doc: "The Parts card of an object that draws and collides through its children (a blockout platform's Deck, a coin's Disc): {look: null | {solid, visible, transparency, color}} read from its first parts (each null when it has no part of that kind); `look` is null when the object draws and collides by itself or has no parts.",
    },
    MethodDoc {
        name: "entity.set_piece_look",
        params: "ids: [int], solid?: bool, visible?: bool, transparency?: float (0..=1), color?: [r,g,b]",
        doc: "Set Solid (colliders block; off makes them triggers), Visible, Transparency (above 0 switches the material to blending) and Colour on every part of the objects (on their own components when they have them): what the inspector's Parts card and the Spark properties `solid`, `visible`, `alpha`, `color` on the object do. One undo step. Returns {changed} (parts changed).",
    },
    MethodDoc {
        name: "play.collision_shapes",
        params: "(none)",
        doc: "While playing: every active collider, what Show collision shapes while playing draws (View menu, play toolbar): [{id, name, role: \"solid\"|\"trigger\"|\"deadly\", collider, mesh}] in id order (at most 4096); `deadly` when a Kill zone or Hazard script (or a script with `kills` on, a Spinner) is on it or an object it belongs to. Empty when not playing.",
    },
    MethodDoc {
        name: "entity.duplicate_array",
        params: "ids: [int], count: int (1..=1000), offset: [x,y,z]",
        doc: "Duplicate the objects `count` times, each copy shifted by `offset` (world space) from the previous one: duplicate with offset (count 1) or an array. One undo step. Returns {ids} grouped by copy.",
    },
];

/// The `face` parameter (`"+x"` ... `"-z"`) as a face index.
fn face_param(p: &Value) -> Result<u8, RpcError> {
    let name = param(p, "face")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params("missing string parameter `face`"))?;
    crate::core::brush::face_index(name).ok_or_else(|| {
        RpcError::invalid_params(format!(
            "unknown face `{name}` (use +x, -x, +y, -y, +z or -z)"
        ))
    })
}

fn hit_json(hit: Option<SurfaceHit>) -> Value {
    match hit {
        None => Value::Null,
        Some(h) => json!({
            "entity": h.entity.map(|e| e.0),
            "point": h.point.to_array(),
            "normal": h.normal.to_array(),
            "distance": h.distance,
        }),
    }
}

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

fn opt_ids(p: &Value, name: &str) -> Result<Vec<EntityId>, RpcError> {
    match param(p, name) {
        None => Ok(Vec::new()),
        Some(_) => id_list(p, name),
    }
}

fn max_distance(p: &Value) -> Result<f32, RpcError> {
    let d = finite_param(p, "max_distance")?.unwrap_or(1.0);
    if d > 0.0 {
        Ok(d)
    } else {
        Err(RpcError::invalid_params("`max_distance` must be positive"))
    }
}

fn blockout_param(p: &Value) -> Result<Option<Blockout>, RpcError> {
    match param(p, "blockout") {
        None => Ok(None),
        Some(v) => serde_json::from_value::<Blockout>(v.clone())
            .map(Some)
            .map_err(|e| RpcError::invalid_params(format!("`blockout`: {e}"))),
    }
}

fn piece_json(core: &EditorCore, id: EntityId) -> Value {
    let parts = blockout::parts(core.active_world(), id);
    json!({"id": id.0, "parts": parts.iter().map(|p| p.0).collect::<Vec<_>>()})
}

/// Handles a level-design method; `None` when `method` is not one.
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "play.collision_shapes" => serde_json::to_value(core.collision_shapes())
            .map(|v| json!({"shapes": v}))
            .map_err(|e| RpcError::app(e.to_string())),
        "play.characters" => serde_json::to_value(core.character_probes())
            .map(|v| json!({"characters": v}))
            .map_err(|e| RpcError::app(e.to_string())),
        "level.raycast" => (|| {
            let origin = req_vec3(p, "origin")?;
            let dir = req_vec3(p, "direction")?;
            if dir.length_squared() < 1e-12 {
                return Err(RpcError::invalid_params("`direction` must not be zero"));
            }
            let exclude = opt_ids(p, "exclude")?;
            let ground = opt_bool(p, "ground")?.unwrap_or(true);
            let hit = core.raycast_surface(origin, dir, &exclude, ground);
            Ok(json!({"hit": hit_json(hit)}))
        })(),
        "level.nearest_vertex" => (|| {
            let point = req_vec3(p, "point")?;
            let exclude = opt_ids(p, "exclude")?;
            let max = max_distance(p)?;
            let v = core.nearest_scene_vertex(point, &exclude, max);
            Ok(json!({"vertex": v.map(|v| v.to_array())}))
        })(),
        "level.snap_vertex" => (|| {
            let ids = id_list(p, "ids")?;
            let target = req_vec3(p, "target")?;
            let source = vec3_param(p, "source")?
                .map(|s| finite3(s, "source"))
                .transpose()?;
            let max = max_distance(p)?;
            let snap = core
                .snap_vertex(&ids, target, source, max)
                .map_err(from_editor)?;
            Ok(json!({
                "source": snap.source.to_array(),
                "target": snap.target.to_array(),
                "offset": snap.offset.to_array(),
            }))
        })(),
        "level.place_on_surface" => (|| {
            let ids = id_list(p, "ids")?;
            let origin = req_vec3(p, "origin")?;
            let dir = req_vec3(p, "direction")?;
            let align = opt_bool(p, "align")?.unwrap_or(false);
            let hit = core
                .place_on_surface(&ids, origin, dir, align)
                .map_err(from_editor)?;
            Ok(hit_json(Some(hit)))
        })(),
        "level.blockout_create" => (|| {
            let b = blockout_param(p)?.unwrap_or_default();
            let position = vec3_param(p, "position")?
                .map(|v| finite3(v, "position"))
                .transpose()?
                .unwrap_or(Vec3::ZERO);
            let yaw = finite_param(p, "yaw_degrees")?.unwrap_or(0.0);
            let parent = opt_id(p, "parent")?;
            let mut t = Transform::from_translation(position);
            t.rotation = Quat::from_rotation_y(yaw.to_radians());
            let id = core
                .create_blockout_piece(b, parent, t)
                .map_err(from_editor)?;
            Ok(piece_json(core, id))
        })(),
        "level.blockout_set" => (|| {
            let id = req_id(p, "id")?;
            let b =
                blockout_param(p)?.ok_or_else(|| RpcError::invalid_params("missing `blockout`"))?;
            core.set_blockout(id, b.shape).map_err(from_editor)?;
            if param(p, "blockout").and_then(|v| v.get("pivot")).is_some() {
                core.set_blockout_pivot(id, b.pivot).map_err(from_editor)?;
            }
            Ok(piece_json(core, id))
        })(),
        "level.resize_face" => (|| {
            let id = req_id(p, "id")?;
            let face = face_param(p)?;
            let size = finite_param(p, "size")?
                .ok_or_else(|| RpcError::invalid_params("missing number `size`"))?;
            let t = core.resize_face(id, face, size).map_err(from_editor)?;
            Ok(json!({ "transform": serde_json::to_value(t).unwrap_or(Value::Null) }))
        })(),
        "level.extrude_face" => (|| {
            let id = req_id(p, "id")?;
            let face = face_param(p)?;
            let distance = finite_param(p, "distance")?
                .ok_or_else(|| RpcError::invalid_params("missing number `distance`"))?;
            let block = core.extrude_face(id, face, distance).map_err(from_editor)?;
            Ok(json!({ "id": block.0 }))
        })(),
        "level.extrude_blockout" => (|| {
            let id = req_id(p, "id")?;
            let side = param(p, "side")
                .and_then(Value::as_str)
                .and_then(blockout::ExtrudeSide::parse)
                .ok_or_else(|| {
                    RpcError::invalid_params(
                        "`side` must be \"+x\", \"-x\", \"top\", \"+z\" or \"-z\"",
                    )
                })?;
            let distance = finite_param(p, "distance")?
                .ok_or_else(|| RpcError::invalid_params("missing number `distance`"))?;
            if !(0.01..=1000.0).contains(&distance) {
                return Err(RpcError::invalid_params(
                    "`distance` must be between 0.01 and 1000",
                ));
            }
            let piece = core
                .extrude_blockout(id, side, distance)
                .map_err(from_editor)?;
            Ok(json!({ "id": piece.0 }))
        })(),
        "level.scatter" => (|| {
            let mut settings = crate::core::scatter::ScatterSettings::default();
            if let Some(list) = param(p, "prefabs") {
                let list = list.as_array().ok_or_else(|| {
                    RpcError::invalid_params("`prefabs` must be an array of asset paths")
                })?;
                settings.prefabs = list
                    .iter()
                    .map(|v| {
                        v.as_str().map(str::to_string).ok_or_else(|| {
                            RpcError::invalid_params("`prefabs` must be an array of asset paths")
                        })
                    })
                    .collect::<Result<_, _>>()?;
            }
            if let Some(v) = finite_param(p, "radius")? {
                settings.radius = v;
            }
            if let Some(v) = finite_param(p, "density")? {
                settings.density = v;
            }
            if let Some(v) = finite_param(p, "scale_min")? {
                settings.scale_min = v;
            }
            if let Some(v) = finite_param(p, "scale_max")? {
                settings.scale_max = v;
            }
            if let Some(v) = opt_bool(p, "random_rotation")? {
                settings.random_rotation = v;
            }
            if let Some(v) = opt_bool(p, "align_to_normal")? {
                settings.align_to_normal = v;
            }
            if let Some(v) = param(p, "surfaces") {
                settings.surfaces = serde_json::from_value(v.clone()).map_err(|_| {
                    RpcError::invalid_params(
                        "`surfaces` must be \"any\", \"stroke_start\" or \"selected\"",
                    )
                })?;
            }
            if let Some(v) = finite_param(p, "max_slope")? {
                settings.max_slope = v;
            }
            if let Some(v) = opt_bool(p, "avoid_overlaps")? {
                settings.avoid_overlaps = v;
            }
            let normal = vec3_param(p, "normal")?
                .map(|v| finite3(v, "normal"))
                .transpose()?
                .unwrap_or(Vec3::Y);
            let points = param(p, "points")
                .and_then(Value::as_array)
                .ok_or_else(|| RpcError::invalid_params("missing array `points`"))?;
            if points.len() > 10_000 {
                return Err(RpcError::invalid_params("at most 10000 points per stroke"));
            }
            let dabs = points
                .iter()
                .map(|v| {
                    let a = v
                        .as_array()
                        .filter(|a| a.len() == 3)
                        .and_then(|a| {
                            Some(Vec3::new(
                                a[0].as_f64()? as f32,
                                a[1].as_f64()? as f32,
                                a[2].as_f64()? as f32,
                            ))
                        })
                        .ok_or_else(|| RpcError::invalid_params("points are [x,y,z] arrays"))?;
                    Ok((finite3(a, "points")?, normal))
                })
                .collect::<Result<Vec<_>, RpcError>>()?;
            let seed = param(p, "seed").and_then(Value::as_u64).unwrap_or(0);
            let erase = opt_bool(p, "erase")?.unwrap_or(false);
            let (placed, erased) = core
                .scatter(&settings, &dabs, seed, erase)
                .map_err(from_editor)?;
            Ok(json!({
                "placed": placed.iter().map(|e| e.0).collect::<Vec<_>>(),
                "erased": erased,
            }))
        })(),
        "level.arrange" => (|| {
            let ids = id_list(p, "ids")?;
            let op = param(p, "op")
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("missing string parameter `op`"))?;
            let step = finite_param(p, "step")?;
            let op = Arrange::from_name(op, step)
                .ok_or_else(|| RpcError::invalid_params(format!("unknown arrange op `{op}`")))?;
            let moved = core.arrange(&ids, op).map_err(from_editor)?;
            Ok(json!({ "moved": moved }))
        })(),
        "play.from_here" => (|| {
            let spot = match vec3_param(p, "position")? {
                Some(v) => finite3(v, "position")?,
                None => {
                    let origin = req_vec3(p, "origin").map_err(|_| {
                        RpcError::invalid_params("give `position` or `origin` and `direction`")
                    })?;
                    let dir = req_vec3(p, "direction")?;
                    core.placement_point(origin, dir, None, &[])
                        .map_err(from_editor)?
                        .point
                }
            };
            let keep = opt_bool(p, "keep_on_restart")?.unwrap_or(true);
            let player = core.start_play_from(spot, keep).map_err(from_editor)?;
            let position = player.map(|id| {
                core.active_world()
                    .global_transform(id)
                    .translation()
                    .to_array()
            });
            Ok(json!({ "player": player.map(|id| id.0), "position": position }))
        })(),
        "entity.piece_look" => (|| {
            let id = req_id(p, "id")?;
            if !core.active_world().contains(id) {
                return Err(RpcError::invalid_params(format!(
                    "entity {id} does not exist"
                )));
            }
            let look = PieceLook::read(core.active_world(), id).map(|l| {
                json!({
                    "solid": l.solid,
                    "visible": l.visible,
                    "transparency": l.transparency,
                    "color": l.color.map(|c| c.to_array()),
                })
            });
            Ok(json!({ "look": look }))
        })(),
        "entity.set_piece_look" => (|| {
            let ids = id_list(p, "ids")?;
            let look = PieceLook {
                solid: opt_bool(p, "solid")?,
                visible: opt_bool(p, "visible")?,
                transparency: finite_param(p, "transparency")?,
                color: vec3_param(p, "color")?
                    .map(|c| finite3(c, "color"))
                    .transpose()?,
            };
            let changed = core.set_piece_look(&ids, look).map_err(from_editor)?;
            Ok(json!({ "changed": changed }))
        })(),
        "entity.duplicate_array" => (|| {
            let ids = id_list(p, "ids")?;
            let count = param(p, "count")
                .and_then(Value::as_u64)
                .ok_or_else(|| RpcError::invalid_params("missing integer `count`"))?;
            let count = usize::try_from(count)
                .map_err(|_| RpcError::invalid_params("`count` is too large"))?;
            let offset = req_vec3(p, "offset")?;
            let copies = core
                .duplicate_array(&ids, count, offset)
                .map_err(from_editor)?;
            Ok(json!({"ids": copies.iter().map(|c| c.0).collect::<Vec<_>>()}))
        })(),
        _ => return None,
    };
    Some(result)
}
