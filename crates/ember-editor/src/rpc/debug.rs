//! JSON-RPC methods of the script debugger (`debug.*`): breakpoints,
//! pause-on-error, continue/step/pause, the paused call stack, locals and
//! watch expressions. Kept in its own table like [`super::gameplay`];
//! `rpc.methods` and `docs/rpc.md` list it with the others.

use ember_runtime::core::EntityId;
use ember_runtime::scripts::{BreakpointRule, HitCount};
use serde_json::{Value, json};

use super::methods::MethodDoc;
use super::server::RpcError;
use crate::core::{DebugAction, EditorCore, EditorError};

/// The debugger methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "debug.state",
        params: "",
        doc: "Debugger state: {playing, paused, pause: {entity, entity_name, script, reason (breakpoint|step|pause|error|warning), error, frames: [{function, path, line, col}], origin: {kind (signal|message), name, source, source_name, script, frames}|null}|null, breakpoints: {path: [line]}, rules: {path: {line: rule}}, pause_on_error, watches}.",
    },
    MethodDoc {
        name: "debug.set_breakpoints",
        params: "path: string, lines: [int]",
        doc: "Replace the breakpoints of a script (empty list clears). Lines without code move to the next line with code. Saved per project (.ember/debug.json) and applied to the running game. Returns {path, lines}.",
    },
    MethodDoc {
        name: "debug.toggle_breakpoint",
        params: "path: string, line: int",
        doc: "Add or remove one breakpoint (a line without code means the next line with code). Returns {path, line, set} with the line actually used.",
    },
    MethodDoc {
        name: "debug.set_breakpoint_rule",
        params: "path: string, line: int, condition?: string, hit_count?: {equals|at_least|every: int}, log?: string",
        doc: "Make the breakpoint at path:line conditional (stop only when `condition`, a watch expression, is true), stop only on some hits (`hit_count`, counted while the condition holds), or a logpoint (`log`: log the message, with each {expression} replaced by its value, instead of stopping). Adds the breakpoint if needed; no rule fields make it a plain breakpoint again. Saved with the breakpoints and moved with them. Returns {path, line, rule}.",
    },
    MethodDoc {
        name: "debug.clear_breakpoints",
        params: "path?: string",
        doc: "Remove the breakpoints of one script, or all.",
    },
    MethodDoc {
        name: "debug.pause_on_error",
        params: "enabled: bool",
        doc: "Pause the game at a script's runtime error (inspect the stack and locals; continuing reports the error). Saved per project.",
    },
    MethodDoc {
        name: "debug.continue",
        params: "",
        doc: "Resume the paused script; the frame finishes unless it hits another breakpoint. Returns debug.state.",
    },
    MethodDoc {
        name: "debug.step_over",
        params: "",
        doc: "Run to the next line of the paused function (calls run through). Returns debug.state.",
    },
    MethodDoc {
        name: "debug.step_into",
        params: "",
        doc: "Run to the next line executed, entering called functions (also a function of another script called through a script handle). Returns debug.state.",
    },
    MethodDoc {
        name: "debug.step_out",
        params: "",
        doc: "Run until the paused function returns, stopping at the next line of its caller, also a caller in another script that called it through a script handle (a function a signal or message called has none: the game goes on). Returns debug.state.",
    },
    MethodDoc {
        name: "debug.pause",
        params: "",
        doc: "Pause at the next script line the running game executes (resumes a play-paused game so it can get there). Fails if a script is already paused.",
    },
    MethodDoc {
        name: "debug.stack",
        params: "",
        doc: "The paused call stack: {frames: [{function, path, line, col}], text} (innermost first; text is copyable).",
    },
    MethodDoc {
        name: "debug.locals",
        params: "frame?: int (0)",
        doc: "Variables of a frame of the paused script: {frame, locals: [var], globals: [var]} where var = {name, ty, value, children?}; globals start with `self`.",
    },
    MethodDoc {
        name: "debug.evaluate",
        params: "expr: string, frame?: int (0)",
        doc: "Evaluate a watch expression (variables, constants, enum variants, fields, entity properties, indexing, operators, `f\"...\"`, pure builtins; no script/engine calls, no array/map/struct literals) in a paused frame. Returns a var tree.",
    },
    MethodDoc {
        name: "debug.coroutines",
        params: "entity?: int",
        doc: "The running game's coroutines (of one entity, or all), paused or not: {coroutines: [{entity, entity_name, script, id, function, at_function, path, line, wait, kind (start|seconds|realtime|frames|signal), running}]} in entity, script and start order; `line` is where it waits (0 before it first ran).",
    },
    MethodDoc {
        name: "debug.state_machines",
        params: "entity?: int",
        doc: "The running game's state machines (`ember/state_machine.spk` machines kept in a script variable), of one entity or all: {playing, machines: [{entity, entity_name, index, script, variable, state, elapsed, changes, recent: [{from, to, at, after, count}]}]} in entity, script and declaration order; `recent` holds the last 16 transitions, oldest first (`at`: game time, `after`: seconds spent in `from`, `count` > 1: that many changes in one frame). Empty outside play mode.",
    },
    MethodDoc {
        name: "debug.set_watches",
        params: "watches: [string]",
        doc: "Replace the watch list (saved per project, at most 64). Returns debug.watches.",
    },
    MethodDoc {
        name: "debug.watches",
        params: "frame?: int (0)",
        doc: "The watch list evaluated in a frame of the paused call, or live while the game runs (against the selected entity's scripts, else the last paused entity's; read only): {watches: [{expr, value, error, out_of_scope, live}]} (out_of_scope: it failed only because a name it uses is not in scope; live: evaluated while running).",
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

fn line_value(v: &Value) -> Option<u32> {
    v.as_u64().and_then(|l| u32::try_from(l).ok())
}

fn frame(p: &Value) -> Result<usize, RpcError> {
    match param(p, "frame") {
        None => Ok(0),
        Some(v) => v
            .as_u64()
            .and_then(|f| usize::try_from(f).ok())
            .filter(|f| *f < 1 << 16)
            .ok_or_else(|| RpcError::invalid_params("`frame` must be a frame index >= 0")),
    }
}

fn to_json<T: serde::Serialize>(v: &T) -> Result<Value, RpcError> {
    serde_json::to_value(v).map_err(|e| RpcError::app(e.to_string()))
}

fn state(core: &EditorCore) -> Result<Value, RpcError> {
    to_json(&core.debug_state())
}

fn resume(core: &mut EditorCore, action: DebugAction) -> Result<Value, RpcError> {
    core.debug_resume(action).map_err(from_editor)?;
    state(core)
}

/// Executes one debugger method, or returns `None` if `method` is not one
/// of [`METHODS`].
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "debug.state" => state(core),
        "debug.set_breakpoints" => (|| {
            let path = req_str(p, "path")?;
            let lines = param(p, "lines")
                .and_then(Value::as_array)
                .ok_or_else(|| RpcError::invalid_params("missing array parameter `lines`"))?;
            if lines.len() > crate::core::debugger::MAX_BREAKPOINTS_PER_FILE {
                return Err(RpcError::invalid_params("too many breakpoint lines"));
            }
            let lines: Vec<u32> = lines
                .iter()
                .map(|v| {
                    line_value(v).ok_or_else(|| {
                        RpcError::invalid_params("`lines` must contain line numbers >= 1")
                    })
                })
                .collect::<Result<_, _>>()?;
            let set = core.set_breakpoints(path, &lines).map_err(from_editor)?;
            let path = ember_runtime::core::assets::normalize_path(path)
                .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            Ok(json!({"path": path, "lines": set}))
        })(),
        "debug.toggle_breakpoint" => (|| {
            let path = req_str(p, "path")?;
            let line = param(p, "line")
                .and_then(line_value)
                .ok_or_else(|| RpcError::invalid_params("`line` must be a line number >= 1"))?;
            let (set, line) = core.toggle_breakpoint(path, line).map_err(from_editor)?;
            let path = ember_runtime::core::assets::normalize_path(path)
                .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            Ok(json!({"path": path, "line": line, "set": set}))
        })(),
        "debug.set_breakpoint_rule" => (|| {
            let path = req_str(p, "path")?;
            let line = param(p, "line")
                .and_then(line_value)
                .ok_or_else(|| RpcError::invalid_params("`line` must be a line number >= 1"))?;
            let text = |name: &str| -> Result<Option<String>, RpcError> {
                match param(p, name) {
                    None => Ok(None),
                    Some(v) => v.as_str().map(|s| Some(s.to_string())).ok_or_else(|| {
                        RpcError::invalid_params(format!("`{name}` must be a string"))
                    }),
                }
            };
            let hit_count = match param(p, "hit_count") {
                None => None,
                Some(v) => Some(serde_json::from_value::<HitCount>(v.clone()).map_err(|_| {
                    RpcError::invalid_params(
                        "`hit_count` must be {\"equals\": n}, {\"at_least\": n} or {\"every\": n}",
                    )
                })?),
            };
            let rule = BreakpointRule {
                condition: text("condition")?,
                hit_count,
                log: text("log")?,
            };
            let line = core
                .set_breakpoint_rule(path, line, &rule)
                .map_err(from_editor)?;
            let path = ember_runtime::core::assets::normalize_path(path)
                .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            let rule = core
                .breakpoint_rule(&path, line)
                .cloned()
                .unwrap_or_default();
            Ok(json!({"path": path, "line": line, "rule": to_json(&rule)?}))
        })(),
        "debug.clear_breakpoints" => (|| {
            let path = match param(p, "path") {
                None => None,
                Some(v) => Some(
                    v.as_str()
                        .ok_or_else(|| RpcError::invalid_params("`path` must be a string"))?,
                ),
            };
            core.clear_breakpoints(path).map_err(from_editor)?;
            Ok(json!({"cleared": true}))
        })(),
        "debug.pause_on_error" => (|| {
            let on = param(p, "enabled")
                .and_then(Value::as_bool)
                .ok_or_else(|| RpcError::invalid_params("missing bool parameter `enabled`"))?;
            core.set_pause_on_error(on).map_err(from_editor)?;
            Ok(json!({"pause_on_error": on}))
        })(),
        "debug.continue" => resume(core, DebugAction::Continue),
        "debug.step_over" => resume(core, DebugAction::StepOver),
        "debug.step_into" => resume(core, DebugAction::StepInto),
        "debug.step_out" => resume(core, DebugAction::StepOut),
        "debug.pause" => core
            .debug_request_pause()
            .map(|()| json!({"requested": true}))
            .map_err(from_editor),
        "debug.stack" => (|| {
            let pause = core
                .debug_state()
                .pause
                .ok_or_else(|| RpcError::app("no script is paused in the debugger"))?;
            Ok(json!({"frames": to_json(&pause.frames)?, "text": pause.stack_text()}))
        })(),
        "debug.locals" => (|| {
            let scopes = core.debug_scopes(frame(p)?).map_err(from_editor)?;
            to_json(&scopes)
        })(),
        "debug.evaluate" => (|| {
            let expr = req_str(p, "expr")?;
            let v = core.debug_evaluate(frame(p)?, expr).map_err(from_editor)?;
            to_json(&v)
        })(),
        "debug.coroutines" => (|| {
            let entity = match param(p, "entity") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_u64()
                        .ok_or_else(|| RpcError::invalid_params("`entity` must be an entity id"))?,
                ),
            };
            let list = core.debug_coroutines(entity).map_err(from_editor)?;
            Ok(json!({"coroutines": to_json(&list)?}))
        })(),
        "debug.state_machines" => (|| {
            let entity = match param(p, "entity") {
                None | Some(Value::Null) => None,
                Some(v) => Some(EntityId(v.as_u64().ok_or_else(|| {
                    RpcError::invalid_params("`entity` must be an entity id")
                })?)),
            };
            let world = core.active_world();
            let list: Vec<Value> = core
                .state_machines(entity)
                .into_iter()
                .map(|m| {
                    let mut v = to_json(m)?;
                    v["entity"] = json!(m.entity.0);
                    v["entity_name"] = json!(world.name(m.entity));
                    Ok(v)
                })
                .collect::<Result<_, RpcError>>()?;
            Ok(json!({"playing": core.is_playing(), "machines": list}))
        })(),
        "debug.set_watches" => (|| {
            let list = param(p, "watches")
                .and_then(Value::as_array)
                .ok_or_else(|| RpcError::invalid_params("missing array parameter `watches`"))?;
            if list.len() > crate::core::debugger::MAX_WATCHES {
                return Err(RpcError::invalid_params("too many watch expressions"));
            }
            let watches: Vec<String> = list
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| RpcError::invalid_params("`watches` must be strings"))
                })
                .collect::<Result<_, _>>()?;
            core.set_watches(watches).map_err(from_editor)?;
            Ok(json!({"watches": to_json(&core.evaluate_watches(0))?}))
        })(),
        "debug.watches" => (|| {
            let f = frame(p)?;
            Ok(json!({"watches": to_json(&core.evaluate_watches(f))?}))
        })(),
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
#[path = "debug_tests.rs"]
mod tests;
