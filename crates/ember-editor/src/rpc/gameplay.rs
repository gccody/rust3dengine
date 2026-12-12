//! JSON-RPC methods for gameplay services: simulated gamepads and typed
//! text for headless tests, input action inspection, and the play-mode save
//! store. Kept separate from [`super::methods`] so each subsystem owns its
//! table; `rpc.methods` and `docs/rpc.md` list both.

use ember_runtime::core::actions::{
    ActionDef, ActionKind, Binding, ContextDef, Interaction, MAX_BINDINGS,
};
use ember_runtime::core::input::{GamepadAxis, GamepadButton, MAX_GAMEPADS};
use ember_runtime::core::save::{MAX_VALUE_DEPTH, PREFS_SLOT, SaveData, SaveValue, StoreKind};
use serde_json::{Map, Value, json};

use super::methods::MethodDoc;
use super::server::RpcError;
use crate::core::{EditorCore, EditorError, PlaySaveMode};

/// The gameplay methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "input.gamepad_connect",
        params: "name?: string (\"Virtual Gamepad\")",
        doc: "Plug a simulated gamepad into the running game. Returns {pad} (the lowest free id, 0-7).",
    },
    MethodDoc {
        name: "input.gamepad_disconnect",
        params: "pad: int",
        doc: "Unplug a gamepad; buttons it held are released (scripts see the release).",
    },
    MethodDoc {
        name: "input.gamepad_button",
        params: "pad: int, button: string, down: bool",
        doc: "Press/release a gamepad button (South/A, East/B, West/X, North/Y, LeftBumper, RightBumper, LeftTrigger, RightTrigger, Select, Start, Guide, LeftStick, RightStick, DPadUp/Down/Left/Right).",
    },
    MethodDoc {
        name: "input.gamepad_axis",
        params: "pad: int, axis: string, value: float",
        doc: "Set a gamepad axis (LeftX, LeftY, RightX, RightY: -1..1, +Y up; LeftTrigger, RightTrigger: 0..1). Values are clamped.",
    },
    MethodDoc {
        name: "input.text",
        params: "text: string",
        doc: "Type text into the running game (seen by input.text()/input.edit_text() next frame, or by the focused UI text field; \"\\b\" is Backspace). At most 1024 bytes per frame (the game's per-frame text buffer). Returns {typed}: characters accepted (fewer if earlier text this frame filled the buffer; control characters are dropped).",
    },
    MethodDoc {
        name: "input.action",
        params: "name: string, player?: int",
        doc: "State of an input action at the last frame: {down, pressed, released, triggered, value, vector, bindings}; with `player`, that local player's instance (only its devices).",
    },
    MethodDoc {
        name: "input.actions",
        params: "",
        doc: "The project's action map (input.ron): {path, contexts: {name: {priority, enabled, consume}}, actions: {name: {kind, bindings, threshold, context, interaction}}}. Bindings use the text form (key:Space, stick:Right~invert_y); interaction is press, hold:S, tap:S or double_tap:S.",
    },
    MethodDoc {
        name: "input.set_action",
        params: "name: string, kind?: \"button\"|\"axis\"|\"vector\", bindings?: [string], threshold?: float, context?: string, interaction?: string",
        doc: "Create or replace an action in the project's input.ron (omitted fields keep the existing value, or the default for a new action). Validated like the game validates it; the file is rewritten in canonical form (comments are not kept). A running game hot-reloads it. Returns the action.",
    },
    MethodDoc {
        name: "input.remove_action",
        params: "name: string",
        doc: "Remove an action from the project's input.ron. Returns {removed}.",
    },
    MethodDoc {
        name: "input.set_context",
        params: "name: string, priority?: int, enabled?: bool, consume?: bool",
        doc: "Create or replace a context in the project's input.ron (omitted fields keep the existing value, or the default). Returns the context.",
    },
    MethodDoc {
        name: "input.remove_context",
        params: "name: string",
        doc: "Remove a context that no action belongs to from the project's input.ron. Returns {removed}.",
    },
    MethodDoc {
        name: "input.rebind",
        params: "name: string, bindings: [string]",
        doc: "Replace an action's bindings in the running game, as its controls menu would (input.ron is unchanged; the game's export_bindings sees the change). All bindings are validated first.",
    },
    MethodDoc {
        name: "input.reset_bindings",
        params: "",
        doc: "Restore every action of the running game to input.ron.",
    },
    MethodDoc {
        name: "save.mode",
        params: "mode?: \"memory\"|\"project\"|\"user\"",
        doc: "Where play mode keeps saves and prefs (default memory: never touches real saves; project: <project>/.ember/saves and .ember/prefs; user: the shipped game's per-user directory). Sets it when given; a running game switches at once, keeping its working save and preferences. Returns {mode}.",
    },
    MethodDoc {
        name: "save.list",
        params: "store?: \"saves\"|\"prefs\" (saves)",
        doc: "Slot names in the play-mode store. Returns {slots}.",
    },
    MethodDoc {
        name: "save.read",
        params: "slot: string, store?: \"saves\"|\"prefs\" (saves)",
        doc: "Decoded contents of a slot: {exists, values: {key: {type, value}}}. Corrupt slots are an error.",
    },
    MethodDoc {
        name: "save.working",
        params: "store?: \"saves\"|\"prefs\" (saves)",
        doc: "The running game's working save (what scripts set with save.*, before save.commit) or its preferences, in the save.read form: {playing, values}; values is empty when not playing.",
    },
    MethodDoc {
        name: "save.write",
        params: "slot: string, values: {key: {type, value}}, store?: \"saves\"|\"prefs\" (saves), meta?: {string: string}, schema?: int, merge?: bool (false)",
        doc: "Write a slot of the play-mode store, e.g. to seed a save before play.start. Values use the save.read form: types int, float, bool, str, vec2, vec3, list (value: [{type, value}]) and map (value: {key: {type, value}}). With merge, the values and metadata are added to the existing slot. The prefs store has the one slot \"prefs\". Returns {slot, keys}.",
    },
    MethodDoc {
        name: "save.delete",
        params: "slot: string, store?: \"saves\"|\"prefs\" (saves)",
        doc: "Delete one slot of the play-mode store (and its backup). Returns {deleted}.",
    },
    MethodDoc {
        name: "save.clear",
        params: "store?: \"saves\"|\"prefs\" (both)",
        doc: "Delete every slot of the play-mode store. Returns {deleted}.",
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

fn req_pad(p: &Value) -> Result<u32, RpcError> {
    param(p, "pad")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| *v < MAX_GAMEPADS)
        .ok_or_else(|| {
            RpcError::invalid_params(format!("`pad` must be a gamepad id 0-{}", MAX_GAMEPADS - 1))
        })
}

fn store(p: &Value) -> Result<Option<StoreKind>, RpcError> {
    match param(p, "store") {
        None => Ok(None),
        Some(v) => v
            .as_str()
            .and_then(StoreKind::from_name)
            .map(Some)
            .ok_or_else(|| RpcError::invalid_params("`store` must be \"saves\" or \"prefs\"")),
    }
}

fn save_value_json(v: &SaveValue) -> Value {
    let value = match v {
        SaveValue::Int(i) => json!(i),
        SaveValue::Float(f) => json!(f),
        SaveValue::Bool(b) => json!(b),
        SaveValue::Str(s) => json!(s),
        SaveValue::Vec2(a) => json!(a),
        SaveValue::Vec3(a) => json!(a),
        SaveValue::List(items) => Value::Array(items.iter().map(save_value_json).collect()),
        SaveValue::Map(entries) => Value::Object(
            entries
                .iter()
                .map(|(k, v)| (k.clone(), save_value_json(v)))
                .collect(),
        ),
    };
    json!({"type": v.type_name(), "value": value})
}

/// Parses the `{type, value}` form of [`save_value_json`] (nesting is
/// bounded by [`MAX_VALUE_DEPTH`]; the document validates the rest).
fn json_save_value(v: &Value, depth: usize) -> Result<SaveValue, String> {
    if depth > MAX_VALUE_DEPTH {
        return Err(format!("values nest at most {MAX_VALUE_DEPTH} deep"));
    }
    let ty = v
        .get("type")
        .and_then(Value::as_str)
        .ok_or("each value needs a `type`")?;
    let value = v.get("value").ok_or("each value needs a `value`")?;
    let floats = |n: usize| -> Result<Vec<f32>, String> {
        let a = value
            .as_array()
            .filter(|a| a.len() == n)
            .ok_or_else(|| format!("a {ty} value is an array of {n} numbers"))?;
        a.iter()
            .map(|x| {
                x.as_f64()
                    .map(|f| f as f32)
                    .ok_or_else(|| format!("a {ty} value is an array of {n} numbers"))
            })
            .collect()
    };
    Ok(match ty {
        "int" => SaveValue::Int(value.as_i64().ok_or("an int value must be an integer")?),
        "float" => SaveValue::Float(value.as_f64().ok_or("a float value must be a number")?),
        "bool" => SaveValue::Bool(
            value
                .as_bool()
                .ok_or("a bool value must be true or false")?,
        ),
        "str" => SaveValue::Str(
            value
                .as_str()
                .ok_or("a str value must be a string")?
                .to_string(),
        ),
        "vec2" => {
            let f = floats(2)?;
            SaveValue::Vec2([f[0], f[1]])
        }
        "vec3" => {
            let f = floats(3)?;
            SaveValue::Vec3([f[0], f[1], f[2]])
        }
        "list" => SaveValue::List(
            value
                .as_array()
                .ok_or("a list value must be an array")?
                .iter()
                .map(|x| json_save_value(x, depth + 1))
                .collect::<Result<_, _>>()?,
        ),
        "map" => SaveValue::Map(
            value
                .as_object()
                .ok_or("a map value must be an object")?
                .iter()
                .map(|(k, x)| Ok((k.clone(), json_save_value(x, depth + 1)?)))
                .collect::<Result<_, String>>()?,
        ),
        other => {
            return Err(format!(
                "unknown value type `{other}` (int, float, bool, str, vec2, vec3, list, map)"
            ));
        }
    })
}

/// The JSON form of an action (see `input.actions`).
fn action_json(def: &ActionDef) -> Value {
    json!({
        "kind": def.kind.name(),
        "bindings": def.bindings.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "threshold": def.threshold,
        "context": def.context,
        "interaction": def.interaction.to_string(),
    })
}

fn context_json(def: &ContextDef) -> Value {
    json!({"priority": def.priority, "enabled": def.enabled, "consume": def.consume})
}

fn bindings_param(p: &Value) -> Result<Option<Vec<Binding>>, RpcError> {
    let Some(list) = param(p, "bindings") else {
        return Ok(None);
    };
    let list = list
        .as_array()
        .ok_or_else(|| RpcError::invalid_params("`bindings` must be an array of strings"))?;
    if list.len() > MAX_BINDINGS {
        return Err(RpcError::invalid_params(format!(
            "at most {MAX_BINDINGS} bindings"
        )));
    }
    list.iter()
        .map(|b| {
            let text = b.as_str().ok_or_else(|| {
                RpcError::invalid_params("`bindings` must be an array of strings")
            })?;
            Binding::parse(text).map_err(|e| RpcError::invalid_params(e.to_string()))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

fn opt_bool(p: &Value, name: &str) -> Result<Option<bool>, RpcError> {
    param(p, name)
        .map(|v| {
            v.as_bool()
                .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be a bool")))
        })
        .transpose()
}

/// Executes one gameplay method, or returns `None` if `method` is not one
/// of [`METHODS`].
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "input.gamepad_connect" => (|| {
            let name = match param(p, "name") {
                None => "Virtual Gamepad",
                Some(v) => v
                    .as_str()
                    .ok_or_else(|| RpcError::invalid_params("`name` must be a string"))?,
            };
            let pad = core.connect_gamepad(name).map_err(from_editor)?;
            Ok(json!({"pad": pad}))
        })(),
        "input.gamepad_disconnect" => (|| {
            let pad = req_pad(p)?;
            core.disconnect_gamepad(pad).map_err(from_editor)?;
            Ok(json!({"pad": pad, "connected": false}))
        })(),
        "input.gamepad_button" => (|| {
            let pad = req_pad(p)?;
            let name = req_str(p, "button")?;
            let button = GamepadButton::from_name(name).ok_or_else(|| {
                RpcError::invalid_params(format!("unknown gamepad button `{name}`"))
            })?;
            let down = param(p, "down")
                .and_then(Value::as_bool)
                .ok_or_else(|| RpcError::invalid_params("missing bool parameter `down`"))?;
            core.gamepad_button(pad, button, down)
                .map_err(from_editor)?;
            Ok(json!({"pad": pad, "button": button.name(), "down": down}))
        })(),
        "input.gamepad_axis" => (|| {
            let pad = req_pad(p)?;
            let name = req_str(p, "axis")?;
            let axis = GamepadAxis::from_name(name).ok_or_else(|| {
                RpcError::invalid_params(format!("unknown gamepad axis `{name}`"))
            })?;
            let value = param(p, "value")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .ok_or_else(|| RpcError::invalid_params("`value` must be a finite number"))?;
            core.gamepad_axis(pad, axis, value as f32)
                .map_err(from_editor)?;
            Ok(json!({"pad": pad, "axis": axis.name(), "value": value}))
        })(),
        "input.text" => (|| {
            let text = req_str(p, "text")?;
            let typed = core.type_text(text).map_err(from_editor)?;
            Ok(json!({"typed": typed}))
        })(),
        "input.action" => (|| {
            let name = req_str(p, "name")?;
            let player = match param(p, "player") {
                None => None,
                Some(v) => Some(
                    v.as_u64()
                        .and_then(|v| u32::try_from(v).ok())
                        .ok_or_else(|| RpcError::invalid_params("`player` must be a player id"))?,
                ),
            };
            let play = core
                .play
                .as_ref()
                .ok_or_else(|| RpcError::app("not in play mode"))?;
            let actions = &play.sim.state.actions;
            let sample = match player {
                None => actions.sample(name, false),
                Some(id) => actions.player_sample(id, name, false),
            }
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            let bindings: Vec<String> = actions
                .bindings(name)
                .map_err(|e| RpcError::invalid_params(e.to_string()))?
                .iter()
                .map(|b| b.to_string())
                .collect();
            Ok(json!({
                "name": name,
                "down": sample.down,
                "pressed": sample.pressed,
                "released": sample.released,
                "triggered": sample.triggered,
                "value": sample.value,
                "vector": [sample.vector.x, sample.vector.y],
                "bindings": bindings,
            }))
        })(),
        "save.mode" => (|| {
            if let Some(v) = param(p, "mode") {
                let mode = v
                    .as_str()
                    .and_then(PlaySaveMode::from_name)
                    .ok_or_else(|| {
                        RpcError::invalid_params(
                            "`mode` must be \"memory\", \"project\" or \"user\"",
                        )
                    })?;
                core.set_play_save_mode(mode).map_err(from_editor)?;
            }
            Ok(json!({"mode": core.play_save_mode().name()}))
        })(),
        "save.list" => (|| {
            let store = store(p)?.unwrap_or(StoreKind::Saves);
            let slots = core.save_slots(store).map_err(from_editor)?;
            Ok(json!({"store": store.name(), "slots": slots}))
        })(),
        "save.read" => (|| {
            let slot = req_str(p, "slot")?;
            let store = store(p)?.unwrap_or(StoreKind::Saves);
            match core.read_save(store, slot).map_err(from_editor)? {
                None => Ok(json!({"slot": slot, "exists": false, "values": {}})),
                Some(data) => {
                    let values: Map<String, Value> = data
                        .iter()
                        .map(|(k, v)| (k.clone(), save_value_json(v)))
                        .collect();
                    Ok(json!({"slot": slot, "exists": true, "values": values}))
                }
            }
        })(),
        "save.working" => (|| {
            let store = store(p)?.unwrap_or(StoreKind::Saves);
            let data = core.running_save(store);
            let values: Map<String, Value> = data
                .into_iter()
                .flat_map(SaveData::iter)
                .map(|(k, v)| (k.clone(), save_value_json(v)))
                .collect();
            Ok(json!({"store": store.name(), "playing": data.is_some(), "values": values}))
        })(),
        "input.actions" => (|| {
            let map = core.input_action_map().map_err(from_editor)?;
            let actions: Map<String, Value> = map
                .names()
                .into_iter()
                .filter_map(|n| map.get(&n).map(|d| (n.clone(), action_json(d))))
                .collect();
            let contexts: Map<String, Value> = map
                .context_names()
                .into_iter()
                .filter_map(|n| map.context(&n).map(|d| (n.clone(), context_json(d))))
                .collect();
            Ok(json!({"path": core.input_actions_path(), "contexts": contexts, "actions": actions}))
        })(),
        "input.set_action" => (|| {
            let name = req_str(p, "name")?;
            let mut def = core
                .input_action_map()
                .map_err(from_editor)?
                .get(name)
                .cloned()
                .unwrap_or_default();
            if let Some(v) = param(p, "kind") {
                def.kind = v.as_str().and_then(ActionKind::from_name).ok_or_else(|| {
                    RpcError::invalid_params("`kind` must be \"button\", \"axis\" or \"vector\"")
                })?;
            }
            if let Some(b) = bindings_param(p)? {
                def.bindings = b;
            }
            if let Some(v) = param(p, "threshold") {
                def.threshold = v
                    .as_f64()
                    .ok_or_else(|| RpcError::invalid_params("`threshold` must be a number"))?
                    as f32;
            }
            if let Some(v) = param(p, "context") {
                def.context = v
                    .as_str()
                    .ok_or_else(|| RpcError::invalid_params("`context` must be a string"))?
                    .to_string();
            }
            if let Some(v) = param(p, "interaction") {
                let text = v
                    .as_str()
                    .ok_or_else(|| RpcError::invalid_params("`interaction` must be a string"))?;
                def.interaction = Interaction::parse(text)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            }
            core.set_input_action(name, def.clone())
                .map_err(from_editor)?;
            let mut out = action_json(&def);
            out["name"] = json!(name);
            Ok(out)
        })(),
        "input.remove_action" => (|| {
            let removed = core
                .remove_input_action(req_str(p, "name")?)
                .map_err(from_editor)?;
            Ok(json!({"removed": removed}))
        })(),
        "input.set_context" => (|| {
            let name = req_str(p, "name")?;
            let mut def = core
                .input_action_map()
                .map_err(from_editor)?
                .context(name)
                .copied()
                .unwrap_or_default();
            if let Some(v) = param(p, "priority") {
                def.priority = v
                    .as_i64()
                    .and_then(|v| i32::try_from(v).ok())
                    .ok_or_else(|| RpcError::invalid_params("`priority` must be an integer"))?;
            }
            if let Some(v) = opt_bool(p, "enabled")? {
                def.enabled = v;
            }
            if let Some(v) = opt_bool(p, "consume")? {
                def.consume = v;
            }
            core.set_input_context(name, def).map_err(from_editor)?;
            let mut out = context_json(&def);
            out["name"] = json!(name);
            Ok(out)
        })(),
        "input.remove_context" => (|| {
            let removed = core
                .remove_input_context(req_str(p, "name")?)
                .map_err(from_editor)?;
            Ok(json!({"removed": removed}))
        })(),
        "input.rebind" => (|| {
            let name = req_str(p, "name")?;
            let bindings = bindings_param(p)?
                .ok_or_else(|| RpcError::invalid_params("missing array parameter `bindings`"))?;
            core.rebind_play_action(name, &bindings)
                .map_err(from_editor)?;
            let texts: Vec<String> = bindings.iter().map(ToString::to_string).collect();
            Ok(json!({"name": name, "bindings": texts}))
        })(),
        "input.reset_bindings" => (|| {
            core.reset_play_bindings().map_err(from_editor)?;
            Ok(json!({"reset": true}))
        })(),
        "save.write" => (|| {
            let store = store(p)?.unwrap_or(StoreKind::Saves);
            let slot = match (param(p, "slot"), store) {
                (Some(v), _) => v
                    .as_str()
                    .ok_or_else(|| RpcError::invalid_params("`slot` must be a string"))?,
                (None, StoreKind::Prefs) => PREFS_SLOT,
                (None, StoreKind::Saves) => {
                    return Err(RpcError::invalid_params("missing string parameter `slot`"));
                }
            };
            let merge = opt_bool(p, "merge")?.unwrap_or(false);
            let mut data = if merge {
                core.read_save(store, slot)
                    .map_err(from_editor)?
                    .unwrap_or_default()
            } else {
                SaveData::new()
            };
            let values = param(p, "values")
                .and_then(Value::as_object)
                .ok_or_else(|| RpcError::invalid_params("`values` must be an object"))?;
            for (key, v) in values {
                let value = json_save_value(v, 1)
                    .map_err(|e| RpcError::invalid_params(format!("`{key}`: {e}")))?;
                data.set(key, value)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            }
            if let Some(meta) = param(p, "meta") {
                let meta = meta
                    .as_object()
                    .ok_or_else(|| RpcError::invalid_params("`meta` must be an object"))?;
                for (k, v) in meta {
                    let v = v
                        .as_str()
                        .ok_or_else(|| RpcError::invalid_params("`meta` values must be strings"))?;
                    data.set_meta(k, v)
                        .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                }
            }
            if let Some(v) = param(p, "schema") {
                let version = v
                    .as_i64()
                    .ok_or_else(|| RpcError::invalid_params("`schema` must be an integer"))?;
                data.set_schema_version(version)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            }
            core.write_save(store, slot, &data).map_err(from_editor)?;
            Ok(json!({"slot": slot, "store": store.name(), "keys": data.len()}))
        })(),
        "save.delete" => (|| {
            let slot = req_str(p, "slot")?;
            let store = store(p)?.unwrap_or(StoreKind::Saves);
            let deleted = core.delete_save(store, slot).map_err(from_editor)?;
            Ok(json!({"slot": slot, "deleted": deleted}))
        })(),
        "save.clear" => (|| {
            let stores = match store(p)? {
                Some(s) => vec![s],
                None => vec![StoreKind::Saves, StoreKind::Prefs],
            };
            let deleted = core.clear_saves(&stores).map_err(from_editor)?;
            Ok(json!({"deleted": deleted}))
        })(),
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rpc(core: &mut EditorCore, method: &str, params: Value) -> Result<Value, RpcError> {
        dispatch(core, method, &params).expect("gameplay method")
    }

    fn setup() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        (dir, core)
    }

    #[test]
    fn every_method_is_dispatched() {
        let (_dir, mut core) = setup();
        for m in METHODS {
            assert!(
                dispatch(&mut core, m.name, &json!({})).is_some(),
                "{} not dispatched",
                m.name
            );
        }
        assert!(dispatch(&mut core, "input.key", &json!({})).is_none());
    }

    #[test]
    fn gamepad_methods_validate_and_require_play() {
        let (_dir, mut core) = setup();
        assert!(rpc(&mut core, "input.gamepad_connect", json!({})).is_err());
        core.start_play().unwrap();
        let pad = rpc(&mut core, "input.gamepad_connect", json!({"name": "Pad"})).unwrap()["pad"]
            .as_u64()
            .unwrap();
        assert_eq!(pad, 0);
        assert!(rpc(&mut core, "input.gamepad_connect", json!({"name": 5})).is_err());
        rpc(
            &mut core,
            "input.gamepad_button",
            json!({"pad": pad, "button": "A", "down": true}),
        )
        .unwrap();
        for bad in [
            json!({"pad": pad, "button": "Turbo", "down": true}),
            json!({"pad": 9, "button": "A", "down": true}),
            json!({"pad": -1, "button": "A", "down": true}),
            json!({"pad": pad, "button": "A"}),
            json!({"pad": 3, "button": "A", "down": true}),
        ] {
            assert!(
                rpc(&mut core, "input.gamepad_button", bad.clone()).is_err(),
                "{bad}"
            );
        }
        rpc(
            &mut core,
            "input.gamepad_axis",
            json!({"pad": pad, "axis": "LeftY", "value": 2.0}),
        )
        .unwrap();
        assert!(
            rpc(
                &mut core,
                "input.gamepad_axis",
                json!({"pad": pad, "axis": "LeftY", "value": "x"})
            )
            .is_err()
        );
        let input = &core.play.as_ref().unwrap().sim.state.input;
        assert_eq!(input.gamepad_axis(0, GamepadAxis::LeftY), 1.0, "clamped");
        rpc(&mut core, "input.gamepad_disconnect", json!({"pad": pad})).unwrap();
        assert!(rpc(&mut core, "input.gamepad_disconnect", json!({"pad": pad})).is_err());
        rpc(&mut core, "input.text", json!({"text": "hello"})).unwrap();
        assert!(rpc(&mut core, "input.text", json!({})).is_err());
    }

    #[test]
    fn save_methods() {
        let (_dir, mut core) = setup();
        assert_eq!(
            rpc(&mut core, "save.mode", json!({})).unwrap()["mode"],
            "memory"
        );
        assert!(rpc(&mut core, "save.mode", json!({"mode": "cloud"})).is_err());
        core.start_play().unwrap();
        let saves = &mut core.play.as_mut().unwrap().sim.state.saves;
        saves.data.set("lvl", SaveValue::Int(3)).unwrap();
        saves
            .data
            .set("pos", SaveValue::Vec3([1.0, 2.0, 3.0]))
            .unwrap();
        saves.commit("a").unwrap();
        saves.set_pref("vol", SaveValue::Float(0.5)).unwrap();
        saves.save_prefs().unwrap();
        saves.data.set("unsaved", SaveValue::Bool(true)).unwrap();
        // The working save holds what is not committed yet.
        let working = rpc(&mut core, "save.working", json!({})).unwrap();
        assert_eq!(working["playing"], true);
        assert_eq!(working["values"]["unsaved"]["value"], true);
        let prefs = rpc(&mut core, "save.working", json!({"store": "prefs"})).unwrap();
        assert_eq!(prefs["values"]["vol"]["value"], 0.5);
        assert_eq!(
            rpc(&mut core, "save.list", json!({})).unwrap()["slots"],
            json!(["a"])
        );
        assert_eq!(
            rpc(&mut core, "save.list", json!({"store": "prefs"})).unwrap()["slots"],
            json!(["prefs"])
        );
        assert!(rpc(&mut core, "save.list", json!({"store": "nope"})).is_err());
        let read = rpc(&mut core, "save.read", json!({"slot": "a"})).unwrap();
        assert_eq!(read["values"]["lvl"], json!({"type": "int", "value": 3}));
        assert_eq!(read["values"]["pos"]["value"], json!([1.0, 2.0, 3.0]));
        assert_eq!(
            rpc(&mut core, "save.read", json!({"slot": "zzz"})).unwrap()["exists"],
            false
        );
        assert!(rpc(&mut core, "save.read", json!({"slot": "../a"})).is_err());
        assert_eq!(
            rpc(&mut core, "save.clear", json!({})).unwrap()["deleted"],
            2
        );
        assert_eq!(
            rpc(&mut core, "save.list", json!({})).unwrap()["slots"],
            json!([])
        );
        assert_eq!(
            rpc(&mut core, "save.mode", json!({"mode": "project"})).unwrap()["mode"],
            "project"
        );
        core.stop_play();
        let working = rpc(&mut core, "save.working", json!({})).unwrap();
        assert_eq!(working["playing"], false);
        assert_eq!(working["values"], json!({}));
    }

    #[test]
    fn input_action_methods_edit_the_project_and_the_running_game() {
        let (dir, mut core) = setup();
        rpc(
            &mut core,
            "input.set_context",
            json!({"name": "menu", "priority": 10, "enabled": false}),
        )
        .unwrap();
        let jump = rpc(
            &mut core,
            "input.set_action",
            json!({"name": "jump", "bindings": ["key:Space", "button:South"], "interaction": "hold:0.25"}),
        )
        .unwrap();
        assert_eq!(jump["interaction"], "hold:0.25");
        rpc(
            &mut core,
            "input.set_action",
            json!({"name": "look", "kind": "vector", "bindings": ["stick:Right~invert_y"]}),
        )
        .unwrap();
        // Omitted fields keep their values.
        rpc(
            &mut core,
            "input.set_action",
            json!({"name": "jump", "threshold": 0.7}),
        )
        .unwrap();
        let all = rpc(&mut core, "input.actions", json!({})).unwrap();
        assert_eq!(all["path"], "input.ron");
        assert_eq!(
            all["actions"]["jump"]["bindings"],
            json!(["key:Space", "button:South"])
        );
        assert!((all["actions"]["jump"]["threshold"].as_f64().unwrap() - 0.7).abs() < 1e-6);
        assert_eq!(all["actions"]["jump"]["interaction"], "hold:0.25");
        assert_eq!(
            all["actions"]["look"]["bindings"][0],
            "stick:Right@0.15:radial~invert_y"
        );
        assert_eq!(
            all["contexts"]["menu"],
            json!({"priority": 10, "enabled": false, "consume": true})
        );
        assert!(dir.path().join("input.ron").exists());
        for bad in [
            json!({"name": "x", "kind": "stick"}),
            json!({"name": "x", "bindings": ["key:Nope"]}),
            json!({"name": "x", "bindings": "key:A"}),
            json!({"name": "x", "kind": "vector", "bindings": ["key:A"]}),
            json!({"name": "x", "interaction": "wiggle"}),
            json!({"name": "x", "context": "nowhere"}),
            json!({"name": "x", "threshold": 2.0}),
            json!({"bindings": []}),
        ] {
            assert!(
                rpc(&mut core, "input.set_action", bad.clone()).is_err(),
                "{bad}"
            );
        }
        assert!(
            rpc(
                &mut core,
                "input.set_context",
                json!({"name": "m", "priority": 5000})
            )
            .is_err()
        );
        assert!(
            rpc(
                &mut core,
                "input.set_context",
                json!({"name": "m", "enabled": 1})
            )
            .is_err()
        );
        // The running game: rebind, inspect, reset.
        assert!(
            rpc(
                &mut core,
                "input.rebind",
                json!({"name": "jump", "bindings": []})
            )
            .is_err()
        );
        core.start_play().unwrap();
        rpc(
            &mut core,
            "input.rebind",
            json!({"name": "jump", "bindings": ["key:J"]}),
        )
        .unwrap();
        let state = rpc(&mut core, "input.action", json!({"name": "jump"})).unwrap();
        assert_eq!(state["bindings"], json!(["key:J"]));
        assert_eq!(state["triggered"], false);
        assert!(rpc(&mut core, "input.rebind", json!({"name": "jump"})).is_err());
        assert!(
            rpc(
                &mut core,
                "input.rebind",
                json!({"name": "jump", "bindings": ["stick:Left"]})
            )
            .is_err()
        );
        rpc(&mut core, "input.reset_bindings", json!({})).unwrap();
        let state = rpc(&mut core, "input.action", json!({"name": "jump"})).unwrap();
        assert_eq!(state["bindings"], json!(["key:Space", "button:South"]));
        // A local player's instance.
        let actions = &mut core.play.as_mut().unwrap().sim.state.actions;
        let p = actions.add_player().unwrap();
        let state = rpc(
            &mut core,
            "input.action",
            json!({"name": "jump", "player": p}),
        )
        .unwrap();
        assert_eq!(state["down"], false);
        assert!(
            rpc(
                &mut core,
                "input.action",
                json!({"name": "jump", "player": 5})
            )
            .is_err()
        );
        assert!(
            rpc(
                &mut core,
                "input.action",
                json!({"name": "jump", "player": "x"})
            )
            .is_err()
        );
        core.stop_play();
        // Removing.
        assert!(
            rpc(&mut core, "input.remove_context", json!({"name": "menu"})).unwrap()["removed"]
                == true
        );
        assert!(
            rpc(&mut core, "input.remove_action", json!({"name": "look"})).unwrap()["removed"]
                == true
        );
        assert!(
            rpc(&mut core, "input.remove_action", json!({"name": "look"})).unwrap()["removed"]
                == false
        );
    }

    #[test]
    fn save_write_seeds_slots_in_the_read_form() {
        let (_dir, mut core) = setup();
        let values = json!({
            "coins": {"type": "int", "value": 12},
            "spawn": {"type": "vec3", "value": [1.0, 2.0, 3.0]},
            "visited": {"type": "list", "value": [{"type": "str", "value": "cave"}]},
            "items": {"type": "map", "value": {"potion": {"type": "int", "value": 2}}},
        });
        let out = rpc(
            &mut core,
            "save.write",
            json!({"slot": "slot1", "values": values, "meta": {"name": "Cave"}, "schema": 2}),
        )
        .unwrap();
        assert_eq!(out["keys"], 4);
        let read = rpc(&mut core, "save.read", json!({"slot": "slot1"})).unwrap();
        assert_eq!(read["values"], values, "write takes what read gives");
        // Merge adds; without merge the slot is replaced.
        rpc(
            &mut core,
            "save.write",
            json!({"slot": "slot1", "merge": true, "values": {"hp": {"type": "float", "value": 0.5}}}),
        )
        .unwrap();
        let read = rpc(&mut core, "save.read", json!({"slot": "slot1"})).unwrap();
        assert_eq!(read["values"].as_object().unwrap().len(), 5);
        rpc(
            &mut core,
            "save.write",
            json!({"slot": "slot1", "values": {}}),
        )
        .unwrap();
        let read = rpc(&mut core, "save.read", json!({"slot": "slot1"})).unwrap();
        assert_eq!(read["values"], json!({}));
        // The game sees a seeded slot.
        rpc(
            &mut core,
            "save.write",
            json!({"slot": "seed", "values": {"lvl": {"type": "int", "value": 4}}}),
        )
        .unwrap();
        rpc(
            &mut core,
            "save.write",
            json!({"store": "prefs", "values": {"vol": {"type": "float", "value": 0.25}}}),
        )
        .unwrap();
        core.start_play().unwrap();
        let saves = &mut core.play.as_mut().unwrap().sim.state.saves;
        assert!(saves.load("seed").unwrap());
        assert_eq!(saves.data.get("lvl"), Some(&SaveValue::Int(4)));
        assert_eq!(saves.prefs.get("vol"), Some(&SaveValue::Float(0.25)));
        core.stop_play();
        for bad in [
            json!({"values": {}}),
            json!({"slot": "../x", "values": {}}),
            json!({"slot": "a"}),
            json!({"slot": "a", "values": {"x": {"type": "int", "value": 1.5}}}),
            json!({"slot": "a", "values": {"x": {"type": "float", "value": "nan"}}}),
            json!({"slot": "a", "values": {"x": {"type": "vec2", "value": [1]}}}),
            json!({"slot": "a", "values": {"x": {"type": "blob", "value": 1}}}),
            json!({"slot": "a", "values": {"x": {"value": 1}}}),
            json!({"slot": "a", "values": {"": {"type": "int", "value": 1}}}),
            json!({"slot": "a", "values": {}, "meta": {"k": 1}}),
            json!({"slot": "a", "values": {}, "schema": -1}),
            json!({"slot": "other", "store": "prefs", "values": {}}),
        ] {
            assert!(rpc(&mut core, "save.write", bad.clone()).is_err(), "{bad}");
        }
        let mut deep = json!({"type": "int", "value": 1});
        for _ in 0..40 {
            deep = json!({"type": "list", "value": [deep]});
        }
        assert!(
            rpc(
                &mut core,
                "save.write",
                json!({"slot": "a", "values": {"d": deep}})
            )
            .is_err()
        );
        assert_eq!(
            rpc(&mut core, "save.delete", json!({"slot": "seed"})).unwrap()["deleted"],
            true
        );
        assert_eq!(
            rpc(&mut core, "save.delete", json!({"slot": "seed"})).unwrap()["deleted"],
            false
        );
        assert!(rpc(&mut core, "save.delete", json!({"slot": "a/b"})).is_err());
    }
}
