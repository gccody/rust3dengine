//! JSON-RPC methods for gameplay services: simulated gamepads and typed
//! text for headless tests, input action inspection, and the play-mode save
//! store. Kept separate from [`super::methods`] so each subsystem owns its
//! table; `rpc.methods` and `docs/rpc.md` list both.

use ember_runtime::core::input::{GamepadAxis, GamepadButton, MAX_GAMEPADS};
use ember_runtime::core::save::{SaveValue, StoreKind};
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
        params: "name: string",
        doc: "State of an input action at the last frame: {down, pressed, released, value, vector, bindings}.",
    },
    MethodDoc {
        name: "save.mode",
        params: "mode?: \"memory\"|\"project\"|\"user\"",
        doc: "Where play mode keeps saves and prefs (default memory: never touches real saves; project: <project>/.ember/saves; user: the shipped game's per-user directory). Sets it when given; applies from the next play.start. Returns {mode}.",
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
    };
    json!({"type": v.type_name(), "value": value})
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
            let play = core
                .play
                .as_ref()
                .ok_or_else(|| RpcError::app("not in play mode"))?;
            let actions = &play.sim.state.actions;
            let sample = actions
                .sample(name, false)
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
                core.set_play_save_mode(mode);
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
    }
}
