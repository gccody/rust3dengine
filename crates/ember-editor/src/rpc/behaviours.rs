//! JSON-RPC methods for an entity's script list and its signal
//! connections: what the inspector's Script section does (add, remove,
//! reorder and switch scripts off, connect a signal to another entity's
//! `pub fn`), the interface a script shows other scripts, the connections
//! that cannot work, and what the running game delivered.
//!
//! Every edit goes through the [`EditorCore`] methods the inspector uses
//! (`core/script_list.rs`), so it is one undo step and checked the same
//! way. Kept separate from [`super::methods`] so each subsystem owns its
//! table; `rpc.methods` and `docs/rpc.md` list both.

use ember_runtime::bindings::{field_value, value_to_field};
use ember_runtime::core::{EntityId, FieldValue, Script, SignalConnection};
use serde_json::{Map, Value, json};
use spark::Type;

use super::methods::{
    MethodDoc, from_editor, json_script_value, opt_bool, param, req_id, req_str, require_entity,
    script_value_json,
};
use super::server::RpcError;
use crate::core::EditorCore;
use crate::core::script_list::default_arg;

/// The script-list and signal methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "script.list",
        params: "id: int",
        doc: "An entity's scripts in run order: [{index, path, enabled, fields: {name: value} (overrides), connections: [{signal, target, script, function, args}], problems: [{connection, message}]}]; `problems` lists connections that cannot work (scripts changed, target deleted). Empty for an entity without scripts.",
    },
    MethodDoc {
        name: "script.add",
        params: "id: int, path: string",
        doc: "Add a project script to the end of an entity's list (scripts run in list order; an empty Script component takes it as its first script), with the tags and body its template needs like script.attach. At most 32 scripts. One undo step. Returns {index, tags_added, body_type}.",
    },
    MethodDoc {
        name: "script.remove",
        params: "id: int, index: int",
        doc: "Remove the script at `index` of an entity's list (the Script component goes with its last script). One undo step.",
    },
    MethodDoc {
        name: "script.move",
        params: "id: int, from: int, to: int",
        doc: "Move the script at `from` of an entity's list to position `to` (changes the order hooks run in). One undo step.",
    },
    MethodDoc {
        name: "script.set_enabled",
        params: "id: int, index: int, enabled: bool",
        doc: "Switch one script of an entity's list on or off (a disabled script does not run). One undo step.",
    },
    MethodDoc {
        name: "script.interface",
        params: "path: string",
        doc: "What other scripts (and Events connections) see of a script: {variables: [{name, type, writable, exported}], functions: [{name, params: [{name, type}], ret}], signals: [{name, params: [{name, type}]}]}. Fails when the script does not compile.",
    },
    MethodDoc {
        name: "signal.functions",
        params: "id: int, index?: int (0), signal: string, target: int",
        doc: "The `pub fn`s of `target`'s scripts a signal of the script at `index` of entity `id` can be connected to, as the inspector's picker offers them: [{script, function, signature, takes_signal_values}] (`takes_signal_values` false: the function only takes constant arguments).",
    },
    MethodDoc {
        name: "signal.connect",
        params: "id: int, index?: int (0), signal: string, target: int, function: string, script?: string, args?: [any]",
        doc: "Connect a signal of the script at `index` of entity `id` to a `pub fn` of `target` (of its script `script`, or the first that has it): when the script emits the signal, the function runs with the signal's values followed by `args`, or with `args` alone. Checked like the inspector does (the signal exists, the function fits). Saved in the scene; survives prefab instancing. One undo step. Returns {connection} (its position in the script's list).",
    },
    MethodDoc {
        name: "signal.disconnect",
        params: "id: int, index?: int (0), connection: int",
        doc: "Remove connection `connection` of the script at `index` of entity `id`. One undo step.",
    },
    MethodDoc {
        name: "signal.problems",
        params: "",
        doc: "Every Events connection of the active world that cannot work, in entity order: [{id, name, index, connection, signal, message}]. The running game warns about each once when its script starts.",
    },
    MethodDoc {
        name: "signal.list",
        params: "",
        doc: "Every Events connection of the open document (scene, or the prefab being edited) and of every prefab file, as the Connections panel lists them: [{document, open, emitter, emitter_path, script_index, script, index, signal, target, target_path, target_script, function, args, problem}]. `target_script` is the target's script declaring the function (null when none does); `problem` says why a connection cannot work (null when it can).",
    },
    MethodDoc {
        name: "debug.signals",
        params: "",
        doc: "Play mode: the most recent signal deliveries (up to 64, oldest first) and the connections made in code: {recent: [{frame, source, script, signal, target, target_script, function, editor}], code_connections: [{source, signal, target, function}]}.",
    },
];

fn opt_index(p: &Value, name: &str) -> Result<usize, RpcError> {
    match param(p, name) {
        None => Ok(0),
        Some(v) => req_index_value(v, name),
    }
}

fn req_index(p: &Value, name: &str) -> Result<usize, RpcError> {
    let v = param(p, name)
        .ok_or_else(|| RpcError::invalid_params(format!("missing parameter `{name}`")))?;
    req_index_value(v, name)
}

fn req_index_value(v: &Value, name: &str) -> Result<usize, RpcError> {
    v.as_u64()
        .and_then(|i| usize::try_from(i).ok())
        .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be a non-negative integer")))
}

fn type_name(t: &Type) -> String {
    t.to_string()
}

fn params_json(params: &[(String, Type)]) -> Value {
    Value::Array(
        params
            .iter()
            .map(|(n, t)| json!({"name": n, "type": type_name(t)}))
            .collect(),
    )
}

fn connection_json(c: &SignalConnection) -> Value {
    json!({
        "signal": c.signal,
        "target": c.target.0,
        "script": c.script,
        "function": c.function,
        "args": c.args.iter().map(|a| script_value_json(&field_value(a))).collect::<Vec<_>>(),
    })
}

/// Converts the JSON `args` of a connection to constant arguments of the
/// types the function's last parameters have.
fn connection_args(
    core: &EditorCore,
    target: EntityId,
    script: &str,
    function: &str,
    args: &[Value],
) -> Result<Vec<FieldValue>, RpcError> {
    if args.is_empty() {
        return Ok(Vec::new());
    }
    let target_script = core
        .active_world()
        .get::<Script>(target)
        .map(|s| (*s).clone())
        .ok_or_else(|| RpcError::invalid_params(format!("entity {target} has no script")))?;
    let params = target_script
        .slots()
        .filter(|s| !s.path.is_empty() && (script.is_empty() || s.path == script))
        .find_map(|s| {
            core.script_interface(s.path)
                .and_then(|i| i.function(function).map(|f| f.param_types()))
        })
        .ok_or_else(|| {
            RpcError::invalid_params(format!(
                "no script of entity {target} has a `pub fn {function}`"
            ))
        })?;
    if args.len() > params.len() {
        return Err(RpcError::invalid_params(format!(
            "`{function}` takes {} argument(s); {} given",
            params.len(),
            args.len()
        )));
    }
    let bound = &params[params.len() - args.len()..];
    bound
        .iter()
        .zip(args)
        .enumerate()
        .map(|(i, (ty, v))| {
            let like = default_arg(ty).ok_or_else(|| {
                RpcError::invalid_params(format!(
                    "argument {} has type `{ty}`, which cannot be a constant",
                    i + 1
                ))
            })?;
            json_script_value(v, &field_value(&like))
                .and_then(|v| value_to_field(&v))
                .ok_or_else(|| {
                    RpcError::invalid_params(format!("argument {} must be a `{ty}`", i + 1))
                })
        })
        .collect()
}

/// Executes one method of [`METHODS`]; `None` when `method` is not one.
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    Some(match method {
        "script.list" => (|| {
            let id = req_id(p, "id")?;
            require_entity(core.active_world(), id)?;
            let Some(script) = core.active_world().get::<Script>(id).map(|s| (*s).clone()) else {
                return Ok(json!([]));
            };
            let problems = core.connection_problems(id);
            Ok(Value::Array(
                script
                    .slots()
                    .map(|s| {
                        let fields: Map<String, Value> = s
                            .fields
                            .iter()
                            .map(|(k, v)| (k.clone(), script_value_json(&field_value(v))))
                            .collect();
                        json!({
                            "index": s.index,
                            "path": s.path,
                            "enabled": !s.disabled,
                            "fields": fields,
                            "connections": s.connections.iter().map(connection_json).collect::<Vec<_>>(),
                            "problems": problems
                                .iter()
                                .filter(|(i, _, _)| *i == s.index)
                                .map(|(_, c, m)| json!({"connection": c, "message": m}))
                                .collect::<Vec<_>>(),
                        })
                    })
                    .collect(),
            ))
        })(),
        "script.add" => (|| {
            let id = req_id(p, "id")?;
            let path = req_str(p, "path")?;
            let (index, out) = core.add_script(id, path).map_err(from_editor)?;
            Ok(json!({
                "index": index,
                "tags_added": out.tags_added,
                "body_type": out.body_changed.map(|(_, b)| crate::core::body_name(b)),
            }))
        })(),
        "script.remove" => (|| {
            let id = req_id(p, "id")?;
            let index = req_index(p, "index")?;
            core.remove_script(id, index).map_err(from_editor)?;
            Ok(json!({"id": id.0}))
        })(),
        "script.move" => (|| {
            let id = req_id(p, "id")?;
            let from = req_index(p, "from")?;
            let to = req_index(p, "to")?;
            core.move_script(id, from, to).map_err(from_editor)?;
            Ok(json!({"id": id.0}))
        })(),
        "script.set_enabled" => (|| {
            let id = req_id(p, "id")?;
            let index = req_index(p, "index")?;
            let enabled = opt_bool(p, "enabled")?
                .ok_or_else(|| RpcError::invalid_params("missing bool parameter `enabled`"))?;
            core.set_script_enabled(id, index, enabled)
                .map_err(from_editor)?;
            Ok(json!({"id": id.0, "index": index, "enabled": enabled}))
        })(),
        "script.interface" => (|| {
            let path = req_str(p, "path")?;
            let path = ember_runtime::core::assets::normalize_path(path)
                .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            let i = core.script_interface(&path).ok_or_else(|| {
                RpcError::app(format!(
                    "{path} does not compile (or is not a script); see script.check"
                ))
            })?;
            Ok(json!({
                "variables": i.variables.iter().map(|v| json!({
                    "name": v.name, "type": type_name(&v.ty),
                    "writable": v.writable, "exported": v.exported,
                })).collect::<Vec<_>>(),
                "functions": i.functions.iter().map(|f| json!({
                    "name": f.name, "params": params_json(&f.params), "ret": type_name(&f.ret),
                })).collect::<Vec<_>>(),
                "signals": i.signals.iter().map(|s| json!({
                    "name": s.name, "params": params_json(&s.params),
                })).collect::<Vec<_>>(),
            }))
        })(),
        "signal.functions" => (|| {
            let id = req_id(p, "id")?;
            let index = opt_index(p, "index")?;
            let signal = req_str(p, "signal")?;
            let target = req_id(p, "target")?;
            let types = signal_types(core, id, index, signal)?;
            require_entity(core.active_world(), target)?;
            Ok(Value::Array(
                core.signal_function_choices(target, &types)
                    .iter()
                    .map(|f| {
                        json!({
                            "script": f.script,
                            "function": f.function.name,
                            "signature": f.function.signature(),
                            "takes_signal_values": f.takes_signal_values,
                        })
                    })
                    .collect(),
            ))
        })(),
        "signal.connect" => (|| {
            let id = req_id(p, "id")?;
            let index = opt_index(p, "index")?;
            let signal = req_str(p, "signal")?;
            let target = req_id(p, "target")?;
            let function = req_str(p, "function")?;
            let script = match param(p, "script") {
                None => String::new(),
                Some(v) => {
                    let s = v
                        .as_str()
                        .ok_or_else(|| RpcError::invalid_params("`script` must be a string"))?;
                    ember_runtime::core::assets::normalize_path(s)
                        .map_err(|e| RpcError::invalid_params(e.to_string()))?
                }
            };
            let args = match param(p, "args") {
                None => Vec::new(),
                Some(v) => v
                    .as_array()
                    .filter(|a| a.len() <= 16)
                    .cloned()
                    .ok_or_else(|| {
                        RpcError::invalid_params("`args` must be an array of at most 16 values")
                    })?,
            };
            require_entity(core.active_world(), target)?;
            let args = connection_args(core, target, &script, function, &args)?;
            let connection = core
                .connect_signal(
                    id,
                    index,
                    SignalConnection {
                        signal: signal.to_string(),
                        target,
                        script,
                        function: function.to_string(),
                        args,
                    },
                )
                .map_err(from_editor)?;
            Ok(json!({"connection": connection}))
        })(),
        "signal.disconnect" => (|| {
            let id = req_id(p, "id")?;
            let index = opt_index(p, "index")?;
            let connection = req_index(p, "connection")?;
            core.disconnect_signal(id, index, connection)
                .map_err(from_editor)?;
            Ok(json!({"id": id.0}))
        })(),
        "signal.list" => Ok(serde_json::to_value(core.all_connections()).unwrap_or(Value::Null)),
        "signal.problems" => {
            let world = core.active_world();
            let mut out = Vec::new();
            for id in world.entities() {
                let Some(script) = world.get::<Script>(id).map(|s| (*s).clone()) else {
                    continue;
                };
                for (index, connection, message) in core.connection_problems(id) {
                    let signal = script
                        .slot(index)
                        .and_then(|s| s.connections.get(connection).map(|c| c.signal.clone()))
                        .unwrap_or_default();
                    out.push(json!({
                        "id": id.0,
                        "name": world.name(id),
                        "index": index,
                        "connection": connection,
                        "signal": signal,
                        "message": message,
                    }));
                }
            }
            Ok(Value::Array(out))
        }
        "debug.signals" => match &core.play {
            None => Err(RpcError::app("not in play mode")),
            Some(play) => {
                let state = &play.sim.state;
                Ok(json!({
                    "recent": state.recent_signals(),
                    "code_connections": state.code_connections().iter().map(|(s, sig, t, f)| json!({
                        "source": s.0, "signal": sig, "target": t.0, "function": f,
                    })).collect::<Vec<_>>(),
                }))
            }
        },
        _ => return None,
    })
}

/// The parameter types of signal `signal` of the script at `index` of
/// entity `id`.
fn signal_types(
    core: &EditorCore,
    id: EntityId,
    index: usize,
    signal: &str,
) -> Result<Vec<Type>, RpcError> {
    require_entity(core.active_world(), id)?;
    let script = core
        .active_world()
        .get::<Script>(id)
        .map(|s| (*s).clone())
        .ok_or_else(|| RpcError::invalid_params(format!("entity {id} has no script")))?;
    let slot = script
        .slot(index)
        .ok_or_else(|| RpcError::invalid_params(format!("entity {id} has no script {index}")))?;
    let interface = core
        .script_interface(slot.path)
        .ok_or_else(|| RpcError::app(format!("{} does not compile", slot.path)))?;
    interface
        .signal(signal)
        .map(|s| s.param_types())
        .ok_or_else(|| {
            RpcError::invalid_params(format!("{} declares no signal `{signal}`", slot.path))
        })
}
