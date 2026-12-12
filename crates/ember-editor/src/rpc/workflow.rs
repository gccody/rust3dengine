//! JSON-RPC methods behind the editor's workflow tools: find usages of an
//! asset, sound preview, find and replace in files, type-aware script completion,
//! grouped console messages, grouping entities and organising the hierarchy
//! (folders, pick locks). Each mirrors a GUI
//! feature (asset browser, script editor, console, hierarchy) so agents and
//! tests can use them without a window. Kept separate from
//! [`super::methods`] so each area owns its table.

use std::collections::{BTreeMap, HashMap};

use ember_runtime::core::EntityId;
use serde_json::{Value, json};

use super::methods::MethodDoc;
use super::server::RpcError;
use crate::core::{
    EditorCore, EditorError, MAX_FIND_RESULTS, MAX_REPLACE_FILES, ReplaceFile, SearchOptions,
};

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
        params: "query: string, case_sensitive?: bool (false), whole_word?: bool (false), limit?: int (1000, 1 to 5000)",
        doc: "Find text in every script of the project. Returns {matches: [{path, line, col, len, text, text_col, hash}], truncated}; `hash` is the file's content hash when searched (pass it to script.replace).",
    },
    MethodDoc {
        name: "script.replace",
        params: "query: string, replacement: string, case_sensitive?: bool (false), whole_word?: bool (false), paths?: [string | {path, hash}] (every script)",
        doc: "Replace every match of `query` (as `script.find` finds them) in the scripts `paths` (the files kept from a `script.find` preview, each optionally with the `hash` script.find returned: a file changed since is refused with a conflict and nothing is written), or in every script. Every file is checked before any is written. Files are saved like `script.write` with force (also when they no longer compile) and the whole replacement is one undo step (`history.undo`; a file edited since is kept). Returns {replaced, files: [{path, count, errors}], unchanged: [path]} (`unchanged`: named files without a match).",
    },
    MethodDoc {
        name: "script.members",
        params: "path: string, offset: int, source?: string (the file on disk)",
        doc: "Type-aware completion: the members available after the `.` that ends right before byte `offset` of the script (fields, properties, methods of the value's static type; functions of a module; variants of an enum). Returns {known, receiver, members: [{name, kind, detail}]} (known: false when the type cannot be determined).",
    },
    MethodDoc {
        name: "script.symbol",
        params: "path: string, offset?: int | line+col?: int (1-based), source?: string (the file on disk)",
        doc: "What the name at a position is (hover / go to definition), resolved by the type checker. Returns {found, symbol: {kind, name, qualified, detail, doc, definition: {path, line, col, start, end} | null, engine, renamable}, at: {path, line, col, start, end}}; engine symbols have no definition (see `script.api`).",
    },
    MethodDoc {
        name: "script.references",
        params: "path: string, offset?: int | line+col?: int, source?: string",
        doc: "Every reference to the symbol at a position in the project's scripts (a local's stay in its file), the declaration included: calls through script handles (`h.take_hit()`) too, and, for a `pub fn`, signal or `export var`, the scene and prefab signal connections and field values naming it. Returns {found, symbol, references: [{path, line, col, start, end, text, declaration, site?: {document, open, entity, entity_path, what}}]} (`site` marks a reference in a scene or prefab; `open`: in the open document, from memory).",
    },
    MethodDoc {
        name: "script.rename",
        params: "path: string, offset?: int | line+col?: int, new_name: string, source?: string, preview?: bool (false)",
        doc: "Rename the symbol at a position everywhere it is used (only the occurrences the checker resolves to it, including calls through script handles), and the signal connections and field values in scenes and prefabs that name it. Refuses engine symbols, modules, keywords and non-names. With `preview` nothing is written: returns {count, files: [{path, count, lines}], documents: [{path, sites: [what]}], open_sites: [what], skipped, errors} (`errors`: what the rename would break; errors the files already had are not listed). Otherwise the scripts and documents are saved, and the open document changed in memory, as one undo step; returns {count, files: [path], errors}.",
    },
    MethodDoc {
        name: "log.groups",
        params: "since?: int",
        doc: "The log as the console's collapse mode shows it: repeated messages (also from different entities; warnings/errors also with other numbers, `varies`) grouped. Returns {groups: [{level, source, message, varies, count, entities, first_seq, last_seq}]}.",
    },
    MethodDoc {
        name: "entity.group",
        params: "ids: [int], name?: string (\"Group\"), snap?: number (round the pivot to this step, as Ctrl+G does with snapping on)",
        doc: "Group entities under a new entity placed at the centre of their world positions (rounded to `snap` in the parent's space when given), under the first entity's parent (one undo step). Returns {id}.",
    },
    MethodDoc {
        name: "entity.create_folder",
        params: "name?: string (\"Folder\", numbered), parent?: int (a folder; scene root when omitted), ids?: [int] (moved in, keeping their world placement)",
        doc: "Create a hierarchy folder: an organisational entity with no position or components that moves nothing (one undo step); selects it. Returns {id}.",
    },
    MethodDoc {
        name: "entity.active_folder",
        params: "id?: int | null (a shown folder; null clears; omitted: only read)",
        doc: "Get or set the active folder new objects go into (Create, the Place bar, prefabs and models dropped into the scene view), whatever is selected (Blender's active collection). Returns {id: int | null}.",
    },
    MethodDoc {
        name: "entity.set_flags",
        params: "ids: [int], locked?: bool, select_as_group?: bool",
        doc: "Set editor flags (one undo step): `locked` keeps the scene view from picking the entities and everything under them; `select_as_group` makes a click on a part select the entity first. Omitted flags are unchanged. Returns {flags: [{id, folder, locked, select_as_group}]}.",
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
            let limit = opt_uint(p, "limit", 1000)?;
            if limit == 0 {
                return Err(RpcError::invalid_params("`limit` must be at least 1"));
            }
            let limit = limit.min(MAX_FIND_RESULTS as u64) as usize;
            let (matches, truncated) = core
                .find_in_scripts(query, opts, &BTreeMap::new(), limit)
                .map_err(from_editor)?;
            Ok(json!({"matches": matches, "truncated": truncated}))
        })(),
        "script.replace" => (|| {
            let query = req_str(p, "query")?;
            let replacement = req_str(p, "replacement")?;
            let opts = SearchOptions {
                case_sensitive: opt_bool(p, "case_sensitive")?,
                whole_word: opt_bool(p, "whole_word")?,
            };
            let paths = match param(p, "paths") {
                None => None,
                Some(v) => {
                    let arr = v.as_array().ok_or_else(|| {
                        RpcError::invalid_params("`paths` must be an array of strings")
                    })?;
                    if arr.len() > MAX_REPLACE_FILES {
                        return Err(RpcError::invalid_params(format!(
                            "`paths` lists more than {MAX_REPLACE_FILES} files"
                        )));
                    }
                    let bad = || {
                        RpcError::invalid_params(
                            "`paths` must hold strings or {path: string, hash?: string}",
                        )
                    };
                    let list = arr
                        .iter()
                        .map(|v| match v {
                            Value::String(s) => Ok(ReplaceFile::any(s.as_str())),
                            Value::Object(o) => Ok(ReplaceFile {
                                path: o
                                    .get("path")
                                    .and_then(Value::as_str)
                                    .ok_or_else(bad)?
                                    .into(),
                                hash: match o.get("hash") {
                                    None | Some(Value::Null) => None,
                                    Some(h) => Some(h.as_str().ok_or_else(bad)?.to_string()),
                                },
                            }),
                            _ => Err(bad()),
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    Some(list)
                }
            };
            let report = core
                .replace_in_scripts(query, replacement, opts, paths.as_deref())
                .map_err(from_editor)?;
            Ok(json!(report))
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
                None => core.read_script_bounded(path).map_err(from_editor)?,
            };
            let offset = usize::try_from(offset)
                .map_err(|_| RpcError::invalid_params("`offset` is out of range"))?;
            let list = core
                .script_members_at(path, &source, offset, &HashMap::new())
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
        "script.symbol" | "script.references" | "script.rename" => (|| {
            let path = req_str(p, "path")?;
            let source = match param(p, "source") {
                Some(v) => v
                    .as_str()
                    .ok_or_else(|| RpcError::invalid_params("`source` must be a string"))?
                    .to_string(),
                None => core.read_script_bounded(path).map_err(from_editor)?,
            };
            let offset = source_offset(p, &source)?;
            let none = HashMap::new();
            match method {
                "script.symbol" => {
                    let hit = core
                        .script_symbol_at(path, &source, offset, &none)
                        .map_err(from_editor)?;
                    Ok(match hit {
                        Some(h) => json!({"found": true, "symbol": h.info.to_json(), "at": h.at}),
                        None => json!({"found": false, "symbol": null, "at": null}),
                    })
                }
                "script.references" => {
                    let found = core
                        .script_references(path, &source, offset, &none)
                        .map_err(from_editor)?;
                    Ok(match found {
                        Some((h, refs)) => {
                            json!({"found": true, "symbol": h.info.to_json(), "references": refs})
                        }
                        None => json!({"found": false, "symbol": null, "references": []}),
                    })
                }
                _ => {
                    let new_name = req_str(p, "new_name")?;
                    let preview = param(p, "preview")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let plan = core
                        .plan_rename(path, &source, offset, new_name, &none)
                        .map_err(from_editor)?;
                    if preview {
                        return Ok(json!({
                            "count": plan.count(),
                            "files": plan.files.iter().map(|f| json!({
                                "path": f.path,
                                "count": f.references.len(),
                                "lines": f.references.iter().map(|r| r.location.line).collect::<Vec<_>>(),
                            })).collect::<Vec<_>>(),
                            "documents": plan.documents.iter().map(|d| json!({
                                "path": d.path,
                                "sites": d.sites.iter().map(|s| format!("{} ({})", s.what, s.entity_path)).collect::<Vec<_>>(),
                            })).collect::<Vec<_>>(),
                            "open_sites": plan.open_sites.iter().map(|s| format!("{} ({})", s.what, s.entity_path)).collect::<Vec<_>>(),
                            "skipped": plan.skipped,
                            "errors": plan.errors,
                        }));
                    }
                    let disk: Vec<String> = plan.files.iter().map(|f| f.path.clone()).collect();
                    let written = core.apply_rename(&plan, &disk).map_err(from_editor)?;
                    Ok(json!({"count": plan.count(), "files": written, "errors": plan.errors}))
                }
            }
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
            let snap = match param(p, "snap") {
                None => 0.0,
                Some(v) => v
                    .as_f64()
                    .filter(|s| s.is_finite() && (0.0..=1000.0).contains(s))
                    .ok_or_else(|| {
                        RpcError::invalid_params("`snap` must be a step from 0 to 1000")
                    })? as f32,
            };
            let id = core
                .group_entities_on_grid(&list, name, snap)
                .map_err(from_editor)?;
            core.selection.set(Some(id));
            Ok(json!({"id": id.0}))
        })(),
        "entity.create_folder" => (|| {
            let name = match param(p, "name") {
                None => "",
                Some(v) => v
                    .as_str()
                    .ok_or_else(|| RpcError::invalid_params("`name` must be a string"))?,
            };
            let parent = match param(p, "parent") {
                None => None,
                Some(v) => Some(EntityId(v.as_u64().ok_or_else(|| {
                    RpcError::invalid_params("`parent` must be an entity id")
                })?)),
            };
            let contents = match param(p, "ids") {
                None => Vec::new(),
                Some(_) => ids(p, "ids")?,
            };
            let id = core
                .create_scene_folder(name, parent, &contents)
                .map_err(from_editor)?;
            core.selection.set(Some(id));
            Ok(json!({"id": id.0}))
        })(),
        "entity.active_folder" => (|| {
            if let Some(v) = p.get("id") {
                let id = if v.is_null() {
                    None
                } else {
                    Some(EntityId(v.as_u64().ok_or_else(|| {
                        RpcError::invalid_params("`id` must be a folder's entity id or null")
                    })?))
                };
                core.set_active_folder(id).map_err(from_editor)?;
            }
            Ok(json!({"id": core.active_folder().map(|f| f.0)}))
        })(),
        "entity.set_flags" => (|| {
            let list = ids(p, "ids")?;
            let flag = |name: &str| -> Result<Option<bool>, RpcError> {
                match param(p, name) {
                    None => Ok(None),
                    Some(v) => v.as_bool().map(Some).ok_or_else(|| {
                        RpcError::invalid_params(format!("`{name}` must be a boolean"))
                    }),
                }
            };
            let locked = flag("locked")?;
            let group = flag("select_as_group")?;
            let label = match (locked, group) {
                (Some(true), _) => "Lock Picking",
                (Some(false), _) => "Unlock Picking",
                (None, Some(_)) => "Select as Group",
                (None, None) => "Set Editor Flags",
            };
            core.set_editor_flags(&list, label, |f| {
                if let Some(l) = locked {
                    f.locked = l;
                }
                if let Some(g) = group {
                    f.select_as_group = g;
                }
            })
            .map_err(from_editor)?;
            let world = core.active_world();
            let flags: Vec<Value> = list
                .iter()
                .map(|&id| {
                    let f = world.editor_flags(id);
                    json!({
                        "id": id.0,
                        "folder": f.folder,
                        "locked": f.locked,
                        "select_as_group": f.select_as_group,
                    })
                })
                .collect();
            Ok(json!({"flags": flags}))
        })(),
        _ => return None,
    };
    Some(result)
}

/// The byte offset a request names: `offset`, or `line` and `col`
/// (1-based, columns in characters).
fn source_offset(p: &Value, source: &str) -> Result<usize, RpcError> {
    if let Some(o) = param(p, "offset") {
        let o = o
            .as_u64()
            .and_then(|o| usize::try_from(o).ok())
            .ok_or_else(|| RpcError::invalid_params("`offset` must be a byte offset"))?;
        return Ok(o);
    }
    let line = param(p, "line").and_then(Value::as_u64);
    let col = param(p, "col").and_then(Value::as_u64);
    match (line, col) {
        (Some(l), Some(c)) if l >= 1 && c >= 1 => {
            let (l, c) = (
                usize::try_from(l).unwrap_or(usize::MAX),
                usize::try_from(c).unwrap_or(usize::MAX),
            );
            if l > source.split('\n').count() {
                return Err(RpcError::invalid_params(format!(
                    "line {l} is past the end of the script"
                )));
            }
            // Byte offset of the column (clamped to the line's end).
            let start: usize = source.split('\n').take(l - 1).map(|x| x.len() + 1).sum();
            let line_text = source[start..].split('\n').next().unwrap_or("");
            let within = line_text
                .char_indices()
                .nth(c - 1)
                .map_or(line_text.len(), |(i, _)| i);
            Ok(start + within)
        }
        _ => Err(RpcError::invalid_params(
            "give `offset`, or `line` and `col` (1-based)",
        )),
    }
}
