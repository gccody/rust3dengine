//! JSON-RPC methods for the editor preferences: the per-user settings file
//! (keymap, external script editor, recent projects, camera and snapping
//! settings, …) that the Preferences window edits.
//!
//! Preferences are not project state, so these methods work on the user's
//! preferences file ([`EditorCore::prefs_path`]) rather than on the open
//! project. Changes are merged into the file as it is on disk (only the
//! settings a call changes are written, see [`crate::gui::prefs_file`]), and
//! a running editor window takes them over at once (the methods report the
//! changed settings in [`Effects::prefs_changed`]).

use egui::KeyboardShortcut;
use serde_json::{Value, json};

use super::methods::{Effects, MethodDoc};
use super::server::RpcError;
use crate::core::EditorCore;
use crate::gui::commands::Command;
use crate::gui::external_editor::{self, PRESETS};
use crate::gui::keymap::{
    self, Keymap, KeymapPreset, MAX_BINDINGS, clipboard_chord, command_by_id, command_id,
    fixed_key, format_binding, game_key_warning, parse_binding,
};
use crate::gui::prefs_file::{PrefsFile, apply_values};
use crate::gui::state::Prefs;

/// The preference methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "prefs.get",
        params: "key?: string",
        doc: "The editor preferences (per user, not per project): {path, prefs: {ui_scale, camera_speed, …, recent_projects, keymap: {preset, overrides}, external_editor: {enabled, command}}}, or {key, value} for one setting. Errors when the editor has no preferences file (no user config directory).",
    },
    MethodDoc {
        name: "prefs.set",
        params: "values: object",
        doc: "Change preferences by name ({\"ui_scale\": 1.25, \"recent_projects\": [...]}, values as prefs.get shows them). Every value is checked first (unknown settings and wrong types are errors and change nothing); values are clamped into range. Only the given settings are written into the file as it is on disk, and a running editor window takes them over. Returns {changed: [keys], adjusted: [keys stored differently from what was given], prefs}.",
    },
    MethodDoc {
        name: "prefs.keymap",
        params: "",
        doc: "The effective keyboard shortcuts: {preset, presets: [names], commands: [{id, label, bindings: [\"Ctrl+S\", …], overridden}], plugins: [{plugin, function, bindings}] (keys given to editor plugins' menu items and commands), conflicts: [{key, first, second}], warnings: [text]} (warnings: bindings that use a fixed key, that take a plain key from a running game, such as a letter on Debug Pause, or that a plugin action shares with another action).",
    },
    MethodDoc {
        name: "prefs.bind",
        params: "command?: string, plugin?: string, function?: string, keys?: [string], preset?: string",
        doc: "Remap a command (id from prefs.keymap) to `keys` (binding texts such as \"Ctrl+Shift+S\", \"F6\"; [] unbinds; omitted or null restores the preset's keys), or give an editor plugin's menu item or command (`plugin` file and `function`, as plugins.list shows them) `keys` ([] or null removes them), and/or switch the keymap `preset` (Ember, Unity, Godot; each preset keeps its own remaps). Clipboard chords (Ctrl+C/X/V) and fixed keys are refused. Returns prefs.keymap.",
    },
    MethodDoc {
        name: "prefs.external_editors",
        params: "",
        doc: "Code editors for opening scripts externally: {current: {enabled, command}, detected: [{name, command, program}] (installed editors found on PATH; terminal editors inside the first terminal emulator found), presets: [{name, command}]}. Choose one with prefs.set {\"external_editor\": {\"enabled\": true, \"command\": ...}}.",
    },
];

fn from_io(e: std::io::Error) -> RpcError {
    RpcError::app(format!("cannot save the editor preferences: {e}"))
}

/// The preferences file as it is now, or an error when there is none or it
/// could not be read (saving would destroy it).
fn open(core: &EditorCore) -> Result<(Prefs, PrefsFile), RpcError> {
    let Some(path) = core.prefs_path.clone() else {
        return Err(RpcError::app(
            "this editor has no preferences file (no user configuration folder)",
        ));
    };
    let (prefs, file) = PrefsFile::load(Some(path));
    if prefs.save_blocked {
        return Err(RpcError::app(
            "the preferences file could not be read and could not be backed up; fix or remove it first",
        ));
    }
    Ok((prefs, file))
}

fn prefs_json(prefs: &Prefs) -> Result<Value, RpcError> {
    serde_json::to_value(prefs).map_err(|e| RpcError::app(e.to_string()))
}

/// The `prefs.keymap` result for `prefs`.
fn keymap_json(prefs: &Prefs) -> Value {
    let map = Keymap::new(&prefs.keymap);
    let commands: Vec<Value> = Command::ALL
        .iter()
        .map(|&cmd| {
            json!({
                "id": command_id(cmd),
                "label": cmd.label(),
                "bindings": map.bindings(cmd).iter().map(format_binding).collect::<Vec<_>>(),
                "overridden": prefs.keymap.is_overridden(cmd),
            })
        })
        .collect();
    let conflicts: Vec<Value> = map
        .conflicts()
        .iter()
        .map(|c| {
            json!({
                "key": format_binding(&c.shortcut),
                "first": command_id(c.first),
                "second": command_id(c.second),
            })
        })
        .collect();
    let mut warnings: Vec<String> = map
        .fixed_conflicts()
        .into_iter()
        .map(|(cmd, s, what)| {
            format!(
                "{} of {} is a fixed key ({what}); both would act",
                format_binding(&s),
                cmd.label()
            )
        })
        .collect();
    warnings.extend(map.game_key_warnings().into_iter().map(|(_, _, w)| w));
    warnings.extend(map.plugin_conflicts().into_iter().map(|(id, s)| {
        format!(
            "{} of {id} is also bound to another action",
            format_binding(&s)
        )
    }));
    let plugins: Vec<Value> = map
        .plugin_entries()
        .iter()
        .filter_map(|(id, keys)| {
            let (plugin, function) = id.rsplit_once("::")?;
            Some(json!({
                "plugin": plugin,
                "function": function,
                "bindings": keys.iter().map(format_binding).collect::<Vec<_>>(),
            }))
        })
        .collect();
    json!({
        "preset": prefs.keymap.preset.name(),
        "presets": KeymapPreset::ALL.iter().map(|p| p.name()).collect::<Vec<_>>(),
        "commands": commands,
        "plugins": plugins,
        "conflicts": conflicts,
        "warnings": warnings,
    })
}

/// Applies `prefs.bind` to `prefs`.
fn bind(prefs: &mut Prefs, p: &Value) -> Result<(), RpcError> {
    let preset = p.get("preset").filter(|v| !v.is_null());
    let command = p.get("command").filter(|v| !v.is_null());
    let plugin = p.get("plugin").filter(|v| !v.is_null());
    if preset.is_none() && command.is_none() && plugin.is_none() {
        return Err(RpcError::invalid_params(
            "give `command`, `plugin` and `function`, and/or `preset`",
        ));
    }
    if command.is_some() && plugin.is_some() {
        return Err(RpcError::invalid_params(
            "give either `command` or `plugin`, not both",
        ));
    }
    if let Some(v) = preset {
        let name = v
            .as_str()
            .ok_or_else(|| RpcError::invalid_params("`preset` must be a string"))?;
        let preset = KeymapPreset::from_name(name).ok_or_else(|| {
            RpcError::invalid_params(format!(
                "unknown keymap preset `{name}` (Ember, Unity, Godot)"
            ))
        })?;
        prefs.keymap.switch_preset(preset);
    }
    if let Some(v) = plugin {
        let plugin = v
            .as_str()
            .ok_or_else(|| RpcError::invalid_params("`plugin` must be a string"))?;
        let function = p.get("function").and_then(Value::as_str).ok_or_else(|| {
            RpcError::invalid_params("`function` (a string) names the plugin's function")
        })?;
        if plugin.is_empty() || function.is_empty() || function.contains(':') {
            return Err(RpcError::invalid_params(
                "`plugin` and `function` must name a plugin function",
            ));
        }
        let keys = match p.get("keys") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(a)) => parse_keys(a, None)?,
            Some(_) => {
                return Err(RpcError::invalid_params(
                    "`keys` must be an array of strings",
                ));
            }
        };
        let id = keymap::plugin_action_id(plugin, function);
        prefs.keymap.set_plugin(&id, &keys);
        return Ok(());
    }
    let Some(v) = command else {
        return Ok(());
    };
    let id = v
        .as_str()
        .ok_or_else(|| RpcError::invalid_params("`command` must be a string"))?;
    let cmd = command_by_id(id).ok_or_else(|| {
        RpcError::invalid_params(format!("unknown command `{id}` (see prefs.keymap)"))
    })?;
    let keys = match p.get("keys") {
        None | Some(Value::Null) => {
            prefs.keymap.reset(cmd);
            return Ok(());
        }
        Some(Value::Array(a)) => a,
        Some(_) => {
            return Err(RpcError::invalid_params(
                "`keys` must be an array of strings",
            ));
        }
    };
    let parsed = parse_keys(keys, Some(cmd))?;
    prefs.keymap.set(cmd, &parsed);
    Ok(())
}

/// Parses binding texts for `prefs.bind`, refusing clipboard chords and
/// fixed keys (`cmd`, when given, gets the running-game key warning).
fn parse_keys(keys: &[Value], cmd: Option<Command>) -> Result<Vec<KeyboardShortcut>, RpcError> {
    if keys.len() > MAX_BINDINGS {
        return Err(RpcError::invalid_params(format!(
            "an action has at most {MAX_BINDINGS} bindings"
        )));
    }
    let mut parsed = Vec::with_capacity(keys.len());
    for k in keys {
        let text = k
            .as_str()
            .ok_or_else(|| RpcError::invalid_params("`keys` must be an array of strings"))?;
        let s = parse_binding(text).ok_or_else(|| {
            RpcError::invalid_params(format!(
                "`{text}` is not a key binding (write it like \"Ctrl+Shift+S\" or \"F6\")"
            ))
        })?;
        if keymap::is_modifier_key(s.logical_key) {
            return Err(RpcError::invalid_params(format!("`{text}` has no key")));
        }
        if let Some(op) = clipboard_chord(&s) {
            return Err(RpcError::invalid_params(format!(
                "`{text}` is a system clipboard key ({op:?}) and cannot be bound"
            )));
        }
        if let Some(what) = fixed_key(&s) {
            return Err(RpcError::invalid_params(format!(
                "`{text}` is fixed ({what}) and cannot be bound"
            )));
        }
        // Logged so an agent's remap that takes a key from the game shows
        // up in the editor console too.
        if let Some(w) = cmd.and_then(|c| game_key_warning(c, &s)) {
            log::warn!("{w}");
        }
        parsed.push(s);
    }
    Ok(parsed)
}

/// Saves `prefs` (changed by this call) and reports `keys` as changed.
fn save(
    prefs: &mut Prefs,
    file: &mut PrefsFile,
    keys: Vec<String>,
    effects: &mut Effects,
) -> Result<(), RpcError> {
    file.save(prefs).map_err(from_io)?;
    for k in keys {
        if !effects.prefs_changed.contains(&k) {
            effects.prefs_changed.push(k);
        }
    }
    Ok(())
}

/// Executes a preference method; `None` when `method` is not one.
pub fn dispatch(
    core: &mut EditorCore,
    method: &str,
    p: &Value,
    effects: &mut Effects,
) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "prefs.get" => (|| {
            let (prefs, file) = open(core)?;
            let all = prefs_json(&prefs)?;
            match p.get("key").filter(|v| !v.is_null()) {
                None => Ok(json!({
                    "path": file.path().map(|p| p.display().to_string()),
                    "prefs": all,
                })),
                Some(Value::String(k)) => match all.get(k) {
                    Some(v) => Ok(json!({"key": k, "value": v})),
                    None => Err(RpcError::invalid_params(format!("unknown setting `{k}`"))),
                },
                Some(_) => Err(RpcError::invalid_params("`key` must be a string")),
            }
        })(),
        "prefs.set" => (|| {
            let values = p
                .get("values")
                .and_then(Value::as_object)
                .ok_or_else(|| RpcError::invalid_params("`values` must be an object"))?;
            let (mut prefs, mut file) = open(core)?;
            let (changed, adjusted) =
                apply_values(&mut prefs, values).map_err(RpcError::invalid_params)?;
            save(&mut prefs, &mut file, changed.clone(), effects)?;
            Ok(json!({
                "changed": changed,
                "adjusted": adjusted,
                "prefs": prefs_json(&prefs)?,
            }))
        })(),
        "prefs.keymap" => open(core).map(|(prefs, _)| keymap_json(&prefs)),
        "prefs.bind" => (|| {
            let (mut prefs, mut file) = open(core)?;
            bind(&mut prefs, p)?;
            save(&mut prefs, &mut file, vec!["keymap".into()], effects)?;
            Ok(keymap_json(&prefs))
        })(),
        "prefs.external_editors" => (|| {
            let (prefs, _) = open(core)?;
            let detected: Vec<Value> = external_editor::detect(std::env::var_os("PATH").as_deref())
                .into_iter()
                .map(|d| {
                    json!({
                        "name": d.name,
                        "command": d.command,
                        "program": d.program.display().to_string(),
                    })
                })
                .collect();
            Ok(json!({
                "current": prefs_json(&prefs)?.get("external_editor").cloned(),
                "detected": detected,
                "presets": PRESETS
                    .iter()
                    .map(|(n, c)| json!({"name": n, "command": c}))
                    .collect::<Vec<_>>(),
            }))
        })(),
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core_with_prefs(dir: &std::path::Path) -> EditorCore {
        let mut core = EditorCore::open(&dir.join("game"), true).unwrap();
        core.prefs_path = Some(dir.join("config/editor_prefs.json"));
        core
    }

    fn call(core: &mut EditorCore, method: &str, p: Value) -> (Result<Value, RpcError>, Effects) {
        let mut effects = Effects::default();
        let r = dispatch(core, method, &p, &mut effects).expect("a prefs method");
        (r, effects)
    }

    #[test]
    fn preferences_are_read_and_changed_over_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = core_with_prefs(dir.path());
        let (r, _) = call(&mut core, "prefs.get", json!({}));
        let r = r.unwrap();
        assert_eq!(r["prefs"]["ui_scale"], json!(1.0));
        let (r, fx) = call(
            &mut core,
            "prefs.set",
            json!({"values": {"ui_scale": 1.5, "recent_projects": ["/a", "/b"]}}),
        );
        let r = r.unwrap();
        assert_eq!(r["changed"], json!(["recent_projects", "ui_scale"]));
        assert_eq!(fx.prefs_changed, vec!["recent_projects", "ui_scale"]);
        let (r, _) = call(&mut core, "prefs.get", json!({"key": "recent_projects"}));
        assert_eq!(r.unwrap()["value"], json!(["/a", "/b"]));
        // The beginner's Simple inspector is a preference too.
        let (r, _) = call(&mut core, "prefs.get", json!({"key": "inspector_simple"}));
        assert_eq!(r.unwrap()["value"], json!(false));
        let (r, fx) = call(
            &mut core,
            "prefs.set",
            json!({"values": {"inspector_simple": true}}),
        );
        assert_eq!(r.unwrap()["changed"], json!(["inspector_simple"]));
        assert_eq!(fx.prefs_changed, vec!["inspector_simple"]);
        // Errors change nothing.
        let (r, fx) = call(
            &mut core,
            "prefs.set",
            json!({"values": {"ui_scale": "big"}}),
        );
        assert!(r.is_err() && fx.prefs_changed.is_empty());
        assert!(
            call(&mut core, "prefs.get", json!({"key": "nope"}))
                .0
                .is_err()
        );
        // Without a preferences file, the methods say so.
        core.prefs_path = None;
        let e = call(&mut core, "prefs.get", json!({})).0.unwrap_err();
        assert!(e.message.contains("no preferences file"), "{}", e.message);
    }

    #[test]
    fn shortcuts_are_remapped_and_checked_over_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = core_with_prefs(dir.path());
        let (r, fx) = call(
            &mut core,
            "prefs.bind",
            json!({"command": "debug_pause", "keys": ["P", "Ctrl+Alt+P"]}),
        );
        let r = r.unwrap();
        assert_eq!(fx.prefs_changed, vec!["keymap"]);
        let pause = r["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "debug_pause")
            .unwrap()
            .clone();
        assert_eq!(pause["bindings"], json!(["P", "Ctrl+Alt+P"]));
        assert_eq!(pause["overridden"], json!(true));
        let warnings = r["warnings"].as_array().unwrap();
        assert!(
            warnings
                .iter()
                .any(|w| w.as_str().unwrap().contains("Pause Scripts")),
            "{warnings:?}"
        );
        // Saved: a fresh read sees it.
        let saved = crate::gui::load_prefs(core.prefs_path.as_deref());
        assert!(saved.keymap.is_overridden(Command::DebugPause));
        // Refused keys and unknown commands.
        for bad in [
            json!({"command": "debug_pause", "keys": ["Ctrl+C"]}),
            json!({"command": "debug_pause", "keys": ["Ctrl+Space"]}),
            json!({"command": "debug_pause", "keys": ["Hyper+Q"]}),
            json!({"command": "no_such_command", "keys": []}),
            json!({"preset": "Blender"}),
            json!({}),
        ] {
            let (r, fx) = call(&mut core, "prefs.bind", bad.clone());
            assert!(r.is_err(), "{bad} was accepted");
            assert!(fx.prefs_changed.is_empty());
        }
        // Null keys restore the preset; presets switch.
        let (r, _) = call(
            &mut core,
            "prefs.bind",
            json!({"command": "debug_pause", "preset": "Godot"}),
        );
        let r = r.unwrap();
        assert_eq!(r["preset"], json!("Godot"));
        assert!(r["warnings"].as_array().unwrap().is_empty(), "{r}");
        // Editor plugins' menu items take keys too.
        let ring = json!({"plugin": "editor/ring_tool.spk", "function": "spawn_ring", "keys": ["Ctrl+Alt+R"]});
        let (r, fx) = call(&mut core, "prefs.bind", ring);
        let r = r.unwrap();
        assert_eq!(fx.prefs_changed, vec!["keymap"]);
        assert_eq!(
            r["plugins"],
            json!([{"plugin": "editor/ring_tool.spk", "function": "spawn_ring", "bindings": ["Ctrl+Alt+R"]}])
        );
        for bad in [
            json!({"plugin": "editor/ring_tool.spk", "keys": ["F2"]}),
            json!({"plugin": "editor/ring_tool.spk", "function": "x", "keys": ["Ctrl+V"]}),
            json!({"plugin": "p.spk", "function": "x", "command": "debug_pause"}),
        ] {
            let (r, _) = call(&mut core, "prefs.bind", bad.clone());
            assert!(r.is_err(), "{bad} was accepted");
        }
        let (r, _) = call(
            &mut core,
            "prefs.bind",
            json!({"plugin": "editor/ring_tool.spk", "function": "spawn_ring", "keys": null}),
        );
        assert_eq!(r.unwrap()["plugins"], json!([]));
    }

    #[test]
    fn external_editors_list_presets() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = core_with_prefs(dir.path());
        let r = call(&mut core, "prefs.external_editors", json!({}))
            .0
            .unwrap();
        assert_eq!(r["current"]["enabled"], json!(false));
        assert!(r["detected"].is_array());
        assert_eq!(r["presets"][0]["name"], json!("Visual Studio Code"));
    }
}
