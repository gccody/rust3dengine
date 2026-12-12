//! JSON-RPC methods for animation graphs (`.animgraph.ron` state machines): creating,
//! reading, writing and checking graph assets, assigning them to animators, previewing a
//! blend state's pose in edit mode, and reading or driving a running graph in play mode.
//! Kept apart from [`super::methods`] so the subsystem owns its table; `rpc.methods` and
//! `docs/rpc.md` list every table.

use ember_runtime::core::EntityId;
use ember_runtime::core::anim_graph::AnimGraph;
use ember_runtime::core::glam::Vec2;
use serde_json::{Value, json};

use super::methods::MethodDoc;
use super::server::RpcError;
use crate::core::{EditorCore, EditorError};

/// The animation graph methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "animgraph.create",
        params: "path: string (ends in .animgraph.ron), model?: string",
        doc: "Create an animation graph asset (fails if it exists). With a model: a state per clip, and when the model has walk and run clips a `speed` parameter and a \"Locomotion\" 1D blend space (idle, walk, run) as the entry state. Undoable. Returns {path, graph, issues}.",
    },
    MethodDoc {
        name: "animgraph.get",
        params: "path: string",
        doc: "Read a graph: {path, graph (the RON as JSON: model, parameters, layers with states, transitions, mask, entry; events), issues: [{at, message}]}.",
    },
    MethodDoc {
        name: "animgraph.set",
        params: "path: string, graph: object, label?: string",
        doc: "Write a whole graph (same JSON as animgraph.get; unknown fields are errors). One undo step; reloads it into running animators while playing (parameters and states are kept). Half-finished graphs are saved and their problems returned; only graphs beyond the limits are refused. Returns {path, changed, issues}.",
    },
    MethodDoc {
        name: "animgraph.check",
        params: "path: string",
        doc: "Problems of a graph: structural issues plus clips and mask bones its model lacks. Returns {issues: [{at, message}]}.",
    },
    MethodDoc {
        name: "animgraph.clips",
        params: "model: string",
        doc: "Clips and node names of a glTF/GLB model, for building graphs (layer masks name nodes): {clips: [{name, duration}], nodes: [string]}.",
    },
    MethodDoc {
        name: "animgraph.assign",
        params: "id: int, path: string (\"\" removes the graph), drive?: bool",
        doc: "Set the animation graph of an entity's animator (undoable). With drive: true and a graph whose blend space uses a float `speed`, also drives `speed` by the entity's horizontal speed (Animator drivers; only when the animator drives nothing yet). Returns {driven}.",
    },
    MethodDoc {
        name: "animgraph.users",
        params: "path: string",
        doc: "Entities of the active world whose animator plays the graph: {ids}.",
    },
    MethodDoc {
        name: "animgraph.preview_blend",
        params: "id: int, path: string, state: string, layer?: int (0), x: float, y?: float (0), phase?: float (0..1, 0)",
        doc: "Edit mode: pose the entity's model as a blend state of the graph at a parameter position and cycle phase (undoable; consecutive previews share one undo step). Returns {weights: [{clip, weight}]}.",
    },
    MethodDoc {
        name: "animgraph.state",
        params: "id: int",
        doc: "Play mode: the running graph of an animator: {path, parameters: [{name, kind, value}], layers: [{index, name, state, normalized_time, transition: {index, from, to, progress}|null, blend: {position, weights: [[clip, weight]]}|null, weight}], warnings}.",
    },
    MethodDoc {
        name: "animgraph.set_parameter",
        params: "id: int, name: string, value: number|bool",
        doc: "Play mode: set a parameter of an animator's running graph (converted to its type; true sets a trigger). Returns animgraph.state.",
    },
    MethodDoc {
        name: "animgraph.preview",
        params: "path: string, model?: string, close?: bool, motion?: string (\"graph\" or a clip name), root_motion?: bool, restart?: bool, playing?: bool, speed?: float (0-4), parameters?: {name: number|bool}, seek?: float (seconds, clip motion), step?: float (seconds to advance)",
        doc: "The animation preview (no play mode needed): the graph's model (or `model`) plays the graph, or one clip, in a world of its own with a floor and studio light, as the graph panel's Preview shows it. Opens the preview on first use; the other parameters apply in the order listed; `step` advances time (at most 0.1 s per frame of it, times the speed, while playing). Returns {graph, model, motion: {kind, clip}, playing, speed, root_motion, position, clips: [[name, duration]], state: animgraph.state|null, playback: animation.state|null}; with close: {closed}.",
    },
];

fn param<'a>(params: &'a Value, name: &str) -> Option<&'a Value> {
    params.get(name).filter(|v| !v.is_null())
}

fn from_editor(e: EditorError) -> RpcError {
    match e {
        EditorError::Invalid(m) => RpcError::invalid_params(m),
        other => RpcError::app(other.to_string()),
    }
}

fn req_str<'a>(p: &'a Value, name: &str) -> Result<&'a str, RpcError> {
    param(p, name)
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params(format!("missing string parameter `{name}`")))
}

fn req_id(p: &Value) -> Result<EntityId, RpcError> {
    param(p, "id")
        .and_then(Value::as_u64)
        .map(EntityId)
        .ok_or_else(|| RpcError::invalid_params("missing entity id parameter `id`"))
}

fn number(p: &Value, name: &str, default: Option<f32>) -> Result<f32, RpcError> {
    match param(p, name) {
        None => default
            .ok_or_else(|| RpcError::invalid_params(format!("missing number parameter `{name}`"))),
        Some(v) => v
            .as_f64()
            .map(|f| f as f32)
            .filter(|f| f.is_finite())
            .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be a finite number"))),
    }
}

fn issues_json(issues: &[ember_runtime::core::anim_graph::GraphIssue]) -> Value {
    serde_json::to_value(issues).unwrap_or(Value::Null)
}

/// Executes one animation graph method, or returns `None` if `method` is not one of
/// [`METHODS`].
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "animgraph.create" => (|| {
            let path = req_str(p, "path")?;
            let model = param(p, "model").and_then(Value::as_str);
            let path = core.create_anim_graph(path, model).map_err(from_editor)?;
            let graph = core.read_anim_graph(&path).map_err(from_editor)?;
            let issues = core.graph_issues(&graph);
            Ok(json!({"path": path, "graph": graph, "issues": issues_json(&issues)}))
        })(),
        "animgraph.get" => (|| {
            let path = req_str(p, "path")?;
            let graph = core.read_anim_graph(path).map_err(from_editor)?;
            let issues = core.graph_issues(&graph);
            Ok(json!({"path": path, "graph": graph, "issues": issues_json(&issues)}))
        })(),
        "animgraph.set" => (|| {
            let path = req_str(p, "path")?;
            let graph: AnimGraph = serde_json::from_value(
                param(p, "graph")
                    .cloned()
                    .ok_or_else(|| RpcError::invalid_params("missing object parameter `graph`"))?,
            )
            .map_err(|e| RpcError::invalid_params(format!("`graph` is not a valid graph: {e}")))?;
            let label = param(p, "label").and_then(Value::as_str).unwrap_or("");
            let w = core
                .write_anim_graph(path, &graph, label)
                .map_err(from_editor)?;
            Ok(serde_json::to_value(w).unwrap_or(Value::Null))
        })(),
        "animgraph.check" => (|| {
            let issues = core
                .check_anim_graph(req_str(p, "path")?)
                .map_err(from_editor)?;
            Ok(json!({"issues": issues_json(&issues)}))
        })(),
        "animgraph.clips" => (|| {
            let model = req_str(p, "model")?;
            let clips = core.model_clips(model).map_err(from_editor)?;
            let nodes = core.model_nodes(model).map_err(from_editor)?;
            Ok(json!({
                "nodes": nodes,
                "clips": clips
                    .iter()
                    .map(|(name, duration)| json!({"name": name, "duration": duration}))
                    .collect::<Vec<_>>(),
            }))
        })(),
        "animgraph.assign" => (|| {
            let id = req_id(p)?;
            let path = param(p, "path")
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("missing string parameter `path`"))?;
            core.assign_anim_graph(id, path).map_err(from_editor)?;
            let driven = param(p, "drive").and_then(Value::as_bool) == Some(true)
                && !path.is_empty()
                && core.add_locomotion_driver(id, path).map_err(from_editor)?;
            Ok(json!({"driven": driven}))
        })(),
        "animgraph.users" => (|| {
            let path = req_str(p, "path")?;
            let ids: Vec<u64> = core.anim_graph_users(path).iter().map(|e| e.0).collect();
            Ok(json!({"ids": ids}))
        })(),
        "animgraph.preview_blend" => (|| {
            let id = req_id(p)?;
            let path = req_str(p, "path")?;
            let state = req_str(p, "state")?;
            let layer = match param(p, "layer") {
                None => 0,
                Some(v) => v
                    .as_u64()
                    .and_then(|l| usize::try_from(l).ok())
                    .ok_or_else(|| RpcError::invalid_params("`layer` must be a layer index"))?,
            };
            let at = Vec2::new(number(p, "x", None)?, number(p, "y", Some(0.0))?);
            let phase = number(p, "phase", Some(0.0))?;
            core.preview_anim_graph_blend(id, path, layer, state, at, phase)
                .map_err(from_editor)
        })(),
        "animgraph.state" => (|| {
            let s = core.anim_graph_state(req_id(p)?).map_err(from_editor)?;
            Ok(serde_json::to_value(s).unwrap_or(Value::Null))
        })(),
        "animgraph.set_parameter" => (|| {
            let id = req_id(p)?;
            let name = req_str(p, "name")?;
            let value = match param(p, "value") {
                Some(Value::Bool(b)) => {
                    if *b {
                        1.0
                    } else {
                        0.0
                    }
                }
                _ => number(p, "value", None)?,
            };
            let s = core
                .set_anim_graph_parameter(id, name, value)
                .map_err(from_editor)?;
            Ok(serde_json::to_value(s).unwrap_or(Value::Null))
        })(),
        "animgraph.preview" => preview(core, p),
        _ => return None,
    };
    Some(result)
}

/// `animgraph.preview` (see [`METHODS`]).
fn preview(core: &mut EditorCore, p: &Value) -> Result<Value, RpcError> {
    use crate::core::anim_preview::{MAX_STEP, PreviewMotion, SPEED_RANGE};
    let path = req_str(p, "path")?;
    if param(p, "close").and_then(Value::as_bool) == Some(true) {
        let graph = ember_runtime::core::anim_graph::graph_path(path)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        return Ok(json!({"closed": core.close_anim_preview(&graph)}));
    }
    let model = param(p, "model").and_then(Value::as_str);
    let preview = core.open_anim_preview(path, model).map_err(from_editor)?;
    if let Some(m) = param(p, "motion") {
        let m = m
            .as_str()
            .ok_or_else(|| RpcError::invalid_params("`motion` must be \"graph\" or a clip name"))?;
        let motion = if m == "graph" {
            PreviewMotion::Graph
        } else {
            PreviewMotion::Clip(m.to_string())
        };
        preview.set_motion(motion).map_err(from_editor)?;
    }
    if let Some(v) = param(p, "root_motion") {
        let on = v
            .as_bool()
            .ok_or_else(|| RpcError::invalid_params("`root_motion` must be a bool"))?;
        preview.set_root_motion(on).map_err(from_editor)?;
    }
    if param(p, "restart").and_then(Value::as_bool) == Some(true) {
        preview.restart().map_err(from_editor)?;
    }
    if let Some(v) = param(p, "playing") {
        preview.playing = v
            .as_bool()
            .ok_or_else(|| RpcError::invalid_params("`playing` must be a bool"))?;
    }
    if param(p, "speed").is_some() {
        preview.speed = number(p, "speed", None)?.clamp(SPEED_RANGE.0, SPEED_RANGE.1);
    }
    if let Some(values) = param(p, "parameters") {
        let values = values
            .as_object()
            .ok_or_else(|| RpcError::invalid_params("`parameters` must be an object"))?;
        for (name, v) in values {
            let value = match v {
                Value::Bool(b) => f32::from(u8::from(*b)),
                other => other.as_f64().map(|f| f as f32).ok_or_else(|| {
                    RpcError::invalid_params(format!("parameter `{name}` must be a number or bool"))
                })?,
            };
            preview.set_param(name, value).map_err(from_editor)?;
        }
    }
    if param(p, "seek").is_some() {
        preview
            .seek(number(p, "seek", None)?)
            .map_err(from_editor)?;
    }
    if param(p, "step").is_some() {
        let mut left = number(p, "step", None)?.clamp(0.0, 60.0);
        while left > 0.0 {
            let dt = left.min(MAX_STEP);
            preview.step(dt);
            left -= dt;
        }
    } else {
        preview.step(0.0);
    }
    Ok(serde_json::to_value(preview.info()).unwrap_or(Value::Null))
}
