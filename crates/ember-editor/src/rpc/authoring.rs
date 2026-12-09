//! JSON-RPC methods for the beginner authoring shortcuts: ready-made particle
//! effects (**Create → Effects**), putting a model on a player character, and
//! the trigger checks (triggers nothing can touch, flat pads made to reach up).
//! Kept separate from [`super::methods`] so each subsystem owns its table;
//! `rpc.methods` and `docs/rpc.md` list both.

use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{EffectPreset, EntityId};
use serde_json::{Value, json};

use super::methods::MethodDoc;
use super::server::RpcError;
use crate::core::{EditorCore, EditorError};

/// The authoring methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "effects.presets",
        params: "",
        doc: "The ready-made particle effects of Create > Effects: [{name, emitter}] (emitter: the particle_emitter component it creates).",
    },
    MethodDoc {
        name: "effects.create",
        params: "preset: string, position?: [x, y, z] ([0, 0, 0]), parent?: int",
        doc: "Create an entity named after a preset (Sparkles, Sparkle Burst, Fire, Smoke, Dust; case and spaces ignored) with its particle emitter at a world position, under `parent` if given. Undoable. Returns {id}.",
    },
    MethodDoc {
        name: "character.set_model",
        params: "id: int, model: string",
        doc: "Put a glTF/GLB model on a character (an entity with a character controller, or a moving rigid body tagged `player`, like a rolling ball), in edit mode: the model becomes its visual child, standing on the collider's feet (or the entity's mesh's, without a collider), scaled to its height and keeping its proportions on a stretched character, the entity's own mesh is removed, a previous model is replaced, and an animated model gets the Character animation script with its idle/walk/run/jump/fall clips picked by name. One undo step. Returns {model, clips: {idle, walk, run, jump, fall}, scale (the model's uniform world scale), script}.",
    },
    MethodDoc {
        name: "script.attach",
        params: "id: int, path: string",
        doc: "Attach the script at `path` to an entity (replacing its script; field overrides are kept when it is the same script). A script made from the Player controller or Rolling ball template also tags the entity `player`, which hazards, pickups and the follow camera look for. One undo step. Returns {tags_added}.",
    },
    MethodDoc {
        name: "triggers.check",
        params: "",
        doc: "Triggers of the active world that can never fire, in id order: [{id, name, kind, never_fires, fixable, message}]. Kinds: no_size (scaled flat), no_layers, buried (deep inside a solid box, ball, capsule or cylinder), under_feet (its top within a character controller's skin of the floor it lies on, or sunk into it: a character walking on the floor never touches it; fixable with triggers.reach_up), no_target (its script reacts to a tag that no entity, prefab or script has). Play mode logs the same list when it starts.",
    },
    MethodDoc {
        name: "triggers.reach_up",
        params: "id: int, height?: number (0.25)",
        doc: "Stretch a trigger so it reaches `height` metres above the floor it lies on at its highest (its lower end stays; the mesh is unchanged): a box, turned or tilted any way, along its axis closest to vertical; a capsule or cylinder along its own axis (refused when it leans more than 55° from vertical); a ball becomes an upright capsule of the same radius, so characters walking over it touch it. One undo step. Returns {changed} (false: it already reached that high).",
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

fn entity(p: &Value, name: &str) -> Result<Option<EntityId>, RpcError> {
    match param(p, name) {
        None => Ok(None),
        Some(v) => v
            .as_u64()
            .map(|n| Some(EntityId(n)))
            .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be an entity id"))),
    }
}

fn vec3(p: &Value, name: &str) -> Result<Option<Vec3>, RpcError> {
    let Some(v) = param(p, name) else {
        return Ok(None);
    };
    let bad = || RpcError::invalid_params(format!("`{name}` must be [x, y, z] of finite numbers"));
    let a = v.as_array().filter(|a| a.len() == 3).ok_or_else(bad)?;
    let mut out = [0.0_f32; 3];
    for (o, x) in out.iter_mut().zip(a) {
        *o = x
            .as_f64()
            .map(|f| f as f32)
            .filter(|f| f.is_finite())
            .ok_or_else(bad)?;
    }
    Ok(Some(Vec3::from_array(out)))
}

/// Executes one authoring method, or returns `None` if `method` is not one
/// of [`METHODS`].
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    Some(match method {
        "effects.presets" => Ok(Value::Array(
            EffectPreset::ALL
                .iter()
                .map(|e| {
                    json!({
                        "name": e.label(),
                        "emitter": serde_json::to_value(e.emitter()).unwrap_or(Value::Null),
                    })
                })
                .collect(),
        )),
        "effects.create" => (|| {
            let name = req_str(p, "preset")?;
            let preset = EffectPreset::from_label(name).ok_or_else(|| {
                RpcError::invalid_params(format!(
                    "unknown effect preset `{name}`; expected one of {}",
                    EffectPreset::ALL
                        .iter()
                        .map(|e| e.label())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })?;
            let position = vec3(p, "position")?.unwrap_or(Vec3::ZERO);
            let parent = entity(p, "parent")?;
            let id = core
                .create_effect(preset, position, parent)
                .map_err(from_editor)?;
            Ok(json!({"id": id.0}))
        })(),
        "character.set_model" => (|| {
            let id = entity(p, "id")?
                .ok_or_else(|| RpcError::invalid_params("missing entity parameter `id`"))?;
            let model = req_str(p, "model")?;
            let result = core.set_character_model(id, model).map_err(from_editor)?;
            Ok(result.to_json())
        })(),
        "script.attach" => (|| {
            let id = entity(p, "id")?
                .ok_or_else(|| RpcError::invalid_params("missing entity parameter `id`"))?;
            let path = req_str(p, "path")?;
            let added = core.attach_script(id, path).map_err(from_editor)?;
            Ok(json!({"tags_added": added}))
        })(),
        "triggers.check" => {
            let world = core.active_world();
            Ok(Value::Array(
                core.trigger_problems()
                    .iter()
                    .map(|t| t.to_json(world))
                    .collect(),
            ))
        }
        "triggers.reach_up" => (|| {
            let id = entity(p, "id")?
                .ok_or_else(|| RpcError::invalid_params("missing entity parameter `id`"))?;
            let height = match param(p, "height") {
                None => crate::core::trigger_check::DEFAULT_REACH,
                Some(v) => v
                    .as_f64()
                    .map(|h| h as f32)
                    .filter(|h| h.is_finite() && *h > 0.0)
                    .ok_or_else(|| {
                        RpcError::invalid_params("`height` must be a positive number of metres")
                    })?,
            };
            let changed = core.trigger_reach_up(id, height).map_err(from_editor)?;
            Ok(json!({"changed": changed}))
        })(),
        _ => return None,
    })
}
