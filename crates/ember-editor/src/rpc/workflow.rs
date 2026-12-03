//! JSON-RPC methods behind the editor's workflow tools: find usages of an
//! asset, sound preview, find in files, type-aware script completion,
//! grouped console messages and grouping entities. Each mirrors a GUI
//! feature (asset browser, script editor, console, hierarchy) so agents and
//! tests can use them without a window. Kept separate from
//! [`super::methods`] so each area owns its table.

use std::collections::BTreeMap;

use ember_runtime::core::EntityId;
use ember_runtime::core::assets::{AssetSource, normalize_path};
use serde_json::{Value, json};

use super::methods::MethodDoc;
use super::server::RpcError;
use crate::core::{EditorCore, EditorError, MAX_FIND_RESULTS, SearchOptions};

/// The workflow methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "asset.usages",
        params: "path: string",
        doc: "Where an asset (or anything in a folder) is referenced: scenes (the open one as edited), prefabs, scripts, materials and other project files. Returns {path, count, usages: [{file, kind (scene|prefab|script|material|other), line, col, target, text, unsaved}]}.",
    },
    MethodDoc {
        name: "asset.preview_sound",
        params: "path: string",
        doc: "Play a sound file (wav, ogg, mp3, flac) from the project without entering play mode, stopping any other preview. Returns {path, duration}.",
    },
    MethodDoc {
        name: "asset.stop_preview",
        params: "",
        doc: "Stop the sound preview. Returns {stopped} (false if nothing was playing).",
    },
    MethodDoc {
        name: "asset.preview_state",
        params: "",
        doc: "The sound preview: {playing, path, position, duration} (seconds).",
    },
    MethodDoc {
        name: "script.find",
        params: "query: string, case_sensitive?: bool (false), whole_word?: bool (false), limit?: int (1000, at most 5000)",
        doc: "Find text in every script of the project. Returns {matches: [{path, line, col, len, text, text_col}], truncated}.",
    },
    MethodDoc {
        name: "script.members",
        params: "path: string, offset: int, source?: string (the file on disk)",
        doc: "Type-aware completion: the members available after the `.` that ends right before byte `offset` of the script (fields, properties, methods of the value's static type; functions of a module; variants of an enum). Returns {known, receiver, members: [{name, kind, detail}]} (known: false when the type cannot be determined).",
    },
    MethodDoc {
        name: "log.groups",
        params: "since?: int",
        doc: "The log as the console's collapse mode shows it: identical messages (also from different entities) grouped. Returns {groups: [{level, source, message, count, entities, first_seq, last_seq}]}.",
    },
    MethodDoc {
        name: "entity.group",
        params: "ids: [int], name?: string (\"Group\")",
        doc: "Group entities under a new entity placed at the centre of their world positions, under the first entity's parent (one undo step). Returns {id}.",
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

fn opt_bool(p: &Value, name: &str) -> Result<bool, RpcError> {
    match param(p, name) {
        None => Ok(false),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be a boolean"))),
    }
}

fn opt_uint(p: &Value, name: &str, default: u64) -> Result<u64, RpcError> {
    match param(p, name) {
        None => Ok(default),
        Some(v) => v.as_u64().ok_or_else(|| {
            RpcError::invalid_params(format!("`{name}` must be a non-negative integer"))
        }),
    }
}

fn ids(p: &Value, name: &str) -> Result<Vec<EntityId>, RpcError> {
    let arr = param(p, name)
        .and_then(Value::as_array)
        .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be an array of ids")))?;
    if arr.len() > 100_000 {
        return Err(RpcError::invalid_params(format!("`{name}` is too long")));
    }
    arr.iter()
        .map(|v| {
            v.as_u64().map(EntityId).ok_or_else(|| {
                RpcError::invalid_params(format!("`{name}` must contain entity ids"))
            })
        })
        .collect()
}

/// Executes one workflow method, or returns `None` if `method` is not one
/// of [`METHODS`].
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "asset.usages" => (|| {
            let path = req_str(p, "path")?;
            let usages = core.asset_usages(path).map_err(from_editor)?;
            Ok(json!({"path": path, "count": usages.len(), "usages": usages}))
        })(),
        "asset.preview_sound" => (|| {
            let path = req_str(p, "path")?;
            let duration = core.preview_sound(path).map_err(from_editor)?;
            Ok(json!({"path": path, "duration": duration}))
        })(),
        "asset.stop_preview" => Ok(json!({"stopped": core.stop_sound_preview()})),
        "asset.preview_state" => Ok(match core.sound_preview_state() {
            Some(s) => json!({
                "playing": true,
                "path": s.path,
                "position": s.position,
                "duration": s.duration,
            }),
            None => json!({"playing": false}),
        }),
        "script.find" => (|| {
            let query = req_str(p, "query")?;
            let opts = SearchOptions {
                case_sensitive: opt_bool(p, "case_sensitive")?,
                whole_word: opt_bool(p, "whole_word")?,
            };
            let limit = opt_uint(p, "limit", 1000)?.min(MAX_FIND_RESULTS as u64) as usize;
            let (matches, truncated) = core
                .find_in_scripts(query, opts, &BTreeMap::new(), limit)
                .map_err(from_editor)?;
            Ok(json!({"matches": matches, "truncated": truncated}))
        })(),
        "script.members" => (|| {
            let path = req_str(p, "path")?;
            let offset = param(p, "offset")
                .and_then(Value::as_u64)
                .ok_or_else(|| RpcError::invalid_params("missing byte offset `offset`"))?;
            let source = match param(p, "source") {
                Some(v) => v
                    .as_str()
                    .ok_or_else(|| RpcError::invalid_params("`source` must be a string"))?
                    .to_string(),
                None => {
                    let path = normalize_path(path)
                        .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                    core.assets
                        .read_string(&path)
                        .map_err(|e| RpcError::app(format!("{path}: {e}")))?
                }
            };
            let offset = usize::try_from(offset)
                .map_err(|_| RpcError::invalid_params("`offset` is out of range"))?;
            let list = core
                .script_members_at(path, &source, offset)
                .map_err(from_editor)?;
            Ok(match list {
                Some(l) => json!({
                    "known": true,
                    "receiver": l.receiver_name,
                    "members": l.members.iter().map(|m| json!({
                        "name": m.name,
                        "kind": m.kind.name(),
                        "detail": m.detail,
                    })).collect::<Vec<_>>(),
                }),
                None => json!({"known": false, "receiver": null, "members": []}),
            })
        })(),
        "log.groups" => {
            let since = param(p, "since").and_then(Value::as_u64).unwrap_or(0);
            Ok(json!({"groups": core.log_groups(since)}))
        }
        "entity.group" => (|| {
            let list = ids(p, "ids")?;
            let name = match param(p, "name") {
                None => "Group",
                Some(v) => v
                    .as_str()
                    .ok_or_else(|| RpcError::invalid_params("`name` must be a string"))?,
            };
            let id = core.group_entities(&list, name).map_err(from_editor)?;
            core.selection.set(Some(id));
            Ok(json!({"id": id.0}))
        })(),
        _ => return None,
    };
    Some(result)
}
