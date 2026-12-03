//! JSON-RPC methods behind the editor's data-safety features: cut (a move
//! that keeps entity ids), comparing the open document with its file and
//! reloading it, prefabs whose file went missing, and autosave with crash
//! recovery. Each mirrors a GUI flow (Edit > Cut, the "changed on disk"
//! banner, the missing-prefab banner, the recovery prompt) so agents and
//! tests reach the same behaviour without a window. Kept separate from
//! [`super::methods`] so each area owns its table.

use serde_json::{Value, json};

use super::methods::{MethodDoc, from_editor, id_list, param};
use super::server::RpcError;
use crate::core::EditorCore;

/// The data-safety methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "entity.cut",
        params: "ids: [int]",
        doc: "Cut entity subtrees: like entity.copy followed by deleting them (one undo step), but the text also remembers the entities' ids, so the first entity.paste of it into the same scene moves them back with their ids and every reference to them stays valid. Returns {text}.",
    },
    MethodDoc {
        name: "scene.disk_diff",
        params: "",
        doc: "Compare the open document (scene, or prefab open for editing) with its file on disk, by entity. Returns {path, changed_on_disk, unsaved, only_on_disk: [name], only_in_editor: [name], different: [name], settings_differ, details_differ (name or leading comments), text_differs (any difference, formatting and comments included), overwrites_reloaded (a \"Reload from disk\" was undone: saving replaces the file's version), more} (each list holds at most 50 names; `more` counts the rest).",
    },
    MethodDoc {
        name: "scene.reload",
        params: "",
        doc: "Replace the open document with its file on disk as one undo step (undo brings the editor's version back); the document is clean afterwards. Returns {path}.",
    },
    MethodDoc {
        name: "prefab.problems",
        params: "",
        doc: "Linked instances whose prefab file is missing (moved or deleted outside the editor) or unusable. They keep their last version until relinked or unpacked. Returns {problems: [{root, path, missing, message}]}.",
    },
    MethodDoc {
        name: "prefab.relink_candidates",
        params: "path: string",
        doc: "Prefabs an instance of the lost prefab `path` could be relinked to: files with the same name first, then the others (at most 200). Returns {paths}.",
    },
    MethodDoc {
        name: "prefab.relink_all",
        params: "from: string, to: string",
        doc: "Relink every instance that links directly to `from` to the prefab `to`, as one undo step. Returns {ids}.",
    },
    MethodDoc {
        name: "editor.autosave",
        params: "",
        doc: "Write recovery copies of the unsaved scene or prefab to `.ember/recovery/<session>/` now (the GUI does this every 30 seconds, with its unsaved script tabs). Never writes the documents' own files; with nothing unsaved the session's copies are removed. Returns {documents, session}.",
    },
    MethodDoc {
        name: "recovery.list",
        params: "",
        doc: "Sessions that ended without cleaning up (a crash) and left copies of unsaved work, newest first. Running editors are not listed. Returns {sessions: [{id, updated, entries: [{kind (scene|prefab|script), path, file, base_hash}]}]}.",
    },
    MethodDoc {
        name: "recovery.restore",
        params: "id: string",
        doc: "Restore a crashed session: its scene opens at its own path as an unsaved document (saving over a file changed since asks first); prefabs and further scenes are written next to their file as `name (recovered).prefab.ron`; script buffers are returned, not written, and kept in this session's autosave until the script is saved (a GUI opens them as unsaved tabs). Refuses while the open document has unsaved changes. Returns {scene, copies: [[original, copy]], scripts: [{path, text, changed_on_disk}], skipped}.",
    },
    MethodDoc {
        name: "recovery.discard",
        params: "id: string",
        doc: "Delete a crashed session's recovery copies. Returns {}.",
    },
];

fn req_str<'a>(p: &'a Value, name: &str) -> Result<&'a str, RpcError> {
    param(p, name)
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params(format!("missing string parameter `{name}`")))
}

/// Handles a data-safety method; `None` if `method` is not one of them.
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "entity.cut" => (|| {
            let ids = id_list(p, "ids")?;
            if ids.is_empty() {
                return Err(RpcError::invalid_params("nothing to cut"));
            }
            for &id in &ids {
                if !core.active_world().contains(id) {
                    return Err(RpcError::invalid_params(format!(
                        "entity {id} does not exist"
                    )));
                }
            }
            let text = core.cut_entities(&ids).map_err(from_editor)?;
            Ok(json!({"text": text}))
        })(),
        "scene.disk_diff" => core.disk_diff().map(|d| json!(d)).map_err(from_editor),
        "scene.reload" => core
            .reload_from_disk()
            .map(|path| json!({"path": path}))
            .map_err(from_editor),
        "prefab.problems" => {
            let problems: Vec<_> = core.prefab_problems().values().cloned().collect();
            Ok(json!({"problems": problems}))
        }
        "prefab.relink_candidates" => (|| {
            let path = req_str(p, "path")?;
            Ok(json!({"paths": core.relink_candidates(path)}))
        })(),
        "prefab.relink_all" => (|| {
            let from = req_str(p, "from")?;
            let to = req_str(p, "to")?;
            let ids = core.relink_prefab_all(from, to).map_err(from_editor)?;
            Ok(json!({"ids": ids.iter().map(|i| i.0).collect::<Vec<_>>()}))
        })(),
        "editor.autosave" => core
            .autosave(&[])
            .map(|n| json!({"documents": n, "session": core.recovery_session_id()}))
            .map_err(from_editor),
        "recovery.list" => Ok(json!({"sessions": core.recovery_sessions()})),
        "recovery.restore" => (|| {
            let id = req_str(p, "id")?;
            let report = core.restore_recovery(id).map_err(from_editor)?;
            Ok(json!(report))
        })(),
        "recovery.discard" => (|| {
            let id = req_str(p, "id")?;
            core.discard_recovery(id).map_err(from_editor)?;
            Ok(json!({}))
        })(),
        _ => return None,
    };
    Some(result)
}
