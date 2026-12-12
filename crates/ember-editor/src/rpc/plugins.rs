//! JSON-RPC methods of editor plugins (`plugin.*`): list them, run their
//! tools, menu items and commands, enable, disable and restart them, drive
//! their inspector sections and answer their dialogs. Automation reaches
//! everything a user reaches in the Tools menu, the palette, the
//! inspector and Project Settings (see `docs/editor-plugins.md`).

use serde_json::{Value, json};

use super::methods::{MethodDoc, from_editor, param, req_bool, req_id, req_str};
use super::server::RpcError;
use crate::core::EditorCore;
use crate::core::plugins::PluginEvent;

/// The plugin methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "plugin.list",
        params: "",
        doc: "Editor plugins of the project (`.spk` files in `editor/` and `addons/<name>/`): [{path, name, status: {state: loaded|disabled|error|stopped, message?}, actions: [{label, function, menu}], tool, inspector, gizmos}].",
    },
    MethodDoc {
        name: "plugin.run",
        params: "path: string, function?: string",
        doc: "Run a plugin function without parameters (a menu item, command, or the tool's `run`, the default) in edit mode. Its scene changes are one undo step; an error undoes them, stops the plugin and is returned. Returns {path, function}.",
    },
    MethodDoc {
        name: "plugin.reload",
        params: "path?: string",
        doc: "Reload one plugin from disk (also restarts a plugin stopped by an error), or, without `path`, every plugin whose file or imports changed and new or deleted ones. Returns plugin.list.",
    },
    MethodDoc {
        name: "plugin.set_enabled",
        params: "path: string, enabled: bool",
        doc: "Enable or disable a plugin (saved per project in .ember/plugins.json; disabling runs its on_unload). Returns plugin.list.",
    },
    MethodDoc {
        name: "plugin.inspector",
        params: "id: int, events?: [{plugin, key, value?}]",
        doc: "Run the plugins' on_inspector for an entity and return the sections they draw: [{plugin, title, widgets: [{kind: label|button|checkbox|float|int|text|separator, key, label, value}]}]. `events` are what the user did since the last call (a button's key without value is a click; fields give their new value); a call with events may change the scene, as one undo step.",
    },
    MethodDoc {
        name: "plugin.dialogs",
        params: "",
        doc: "Dialogs plugins opened (editor.message, editor.confirm) that wait for an answer: [{id, plugin, title, text, on_ok}].",
    },
    MethodDoc {
        name: "plugin.answer",
        params: "id: int, ok: bool",
        doc: "Close a plugin dialog; `ok` on a confirmation runs its function (one undo step).",
    },
];

fn list(core: &EditorCore) -> Result<Value, RpcError> {
    serde_json::to_value(core.plugin_list()).map_err(|e| RpcError::app(e.to_string()))
}

/// Executes one plugin method, or returns `None` if `method` is not one of
/// [`METHODS`].
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "plugin.list" => list(core),
        "plugin.run" => (|| {
            let path = req_str(p, "path")?;
            let function = match param(p, "function") {
                None | Some(Value::Null) => "run",
                Some(v) => v
                    .as_str()
                    .ok_or_else(|| RpcError::invalid_params("`function` must be a string"))?,
            };
            core.run_plugin(path, function).map_err(from_editor)?;
            Ok(json!({"path": path, "function": function}))
        })(),
        "plugin.reload" => (|| {
            match param(p, "path").and_then(Value::as_str) {
                Some(path) => core.restart_plugin(path).map_err(from_editor)?,
                None => {
                    core.reload_changed_plugins();
                }
            }
            list(core)
        })(),
        "plugin.set_enabled" => (|| {
            let path = req_str(p, "path")?;
            let enabled = req_bool(p, "enabled")?;
            core.set_plugin_enabled(path, enabled)
                .map_err(from_editor)?;
            list(core)
        })(),
        "plugin.inspector" => (|| {
            let id = req_id(p, "id")?;
            if !core.world.contains(id) {
                return Err(RpcError::invalid_params(format!(
                    "entity {id} does not exist"
                )));
            }
            let events: Vec<PluginEvent> = match param(p, "events") {
                None | Some(Value::Null) => Vec::new(),
                Some(v) => serde_json::from_value(v.clone())
                    .map_err(|e| RpcError::invalid_params(format!("`events`: {e}")))?,
            };
            if events.len() > 256 {
                return Err(RpcError::invalid_params("too many events (at most 256)"));
            }
            let sections = core.plugin_inspector(id, &events);
            serde_json::to_value(sections).map_err(|e| RpcError::app(e.to_string()))
        })(),
        "plugin.dialogs" => {
            serde_json::to_value(core.plugin_dialogs()).map_err(|e| RpcError::app(e.to_string()))
        }
        "plugin.answer" => (|| {
            let id = param(p, "id")
                .and_then(Value::as_u64)
                .ok_or_else(|| RpcError::invalid_params("`id` must be a dialog id"))?;
            let ok = req_bool(p, "ok")?;
            core.answer_plugin_dialog(id, ok).map_err(from_editor)?;
            Ok(json!({"id": id, "ok": ok}))
        })(),
        _ => return None,
    };
    Some(result)
}
