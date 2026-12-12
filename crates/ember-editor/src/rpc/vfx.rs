//! JSON-RPC methods for particle effects and level of detail: listing and controlling
//! emitters (edit-mode preview or the running game), stepping the preview deterministically,
//! editing an emitter's module stack (`particles.*module*`, see [`crate::core::vfx_modules`]),
//! and inspecting or forcing an entity's level of detail. Kept separate from
//! [`super::methods`] so each subsystem owns its table; `rpc.methods` and `docs/rpc.md` list
//! every table.

use ember_runtime::core::{EntityId, ParticleEmitter};
use serde_json::{Value, json};

use super::methods::MethodDoc;
use super::server::RpcError;
use crate::core::vfx_modules::{self, addable_modules, module_from_params, stage_from_id};
use crate::core::{EditorCore, EditorError, MAX_PREVIEW_STEP, ParticleAction};

/// The particle and LOD methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "particles.info",
        params: "",
        doc: "Particle emitters of the active world (edit or play) in entity order: {preview, playing, gpu, total_particles, emitters: [{id, name, active, playing, stopped, particles, max_particles, gpu}]} (gpu: a renderer may simulate emitters on the GPU; per emitter: the GPU simulates it).",
    },
    MethodDoc {
        name: "particles.control",
        params: "id: int, action: \"play\"|\"stop\"|\"clear\"|\"restart\"|\"burst\", count?: int (burst size, 10, at most 10000)",
        doc: "Drive an emitter: in edit mode its live preview, in play mode the running game (like the Spark particle methods). `play` does nothing while the emitter plays; `restart` stops, clears and plays. Returns the emitter's particles.info entry (plus emitted for bursts).",
    },
    MethodDoc {
        name: "particles.preview",
        params: "enabled?: bool, step?: float (seconds, at most 10)",
        doc: "Edit-mode particle preview: turn the real-time preview on or off (off removes previewed particles), and/or advance it deterministically by `step` seconds in 1/60 s frames. A step pauses the real-time preview (preview: false) until `enabled: true`, so consecutive steps are reproducible. Returns {preview, frames} and the particles.info fields.",
    },
    MethodDoc {
        name: "particles.modules",
        params: "id: int",
        doc: "An emitter's module stack in run order: {id, plain (the classic pipeline: every module on, no stackable module, canonical order), gpu_unsupported (why the GPU cannot simulate it, or null), modules: [{index, id, label, stage (emitter|spawn|update|events|render), description, enabled, required, stackable, settings (a stackable module's own settings; null for built-ins, whose settings are particle_emitter fields)}]}.",
    },
    MethodDoc {
        name: "particles.module_catalog",
        params: "query?: string (words, all must match), stage?: string, id?: int (leave out built-ins this emitter already has)",
        doc: "Module kinds that can be added: {modules: [{id, label, stage, description, stackable, required, settings (defaults)}]}, built-ins first in run order.",
    },
    MethodDoc {
        name: "particles.add_module",
        params: "id: int, module: string (a catalog id), settings?: object (stackable modules)",
        doc: "Add a module at the end of its stage (a built-in whose settings do nothing gets working ones, e.g. gravity -9.81). Built-ins appear once; stackable modules (add_velocity, force, attractor, vortex, turbulence_layer, speed_limit) any number of times, up to 32 modules. One undo step. Returns particles.modules.",
    },
    MethodDoc {
        name: "particles.remove_module",
        params: "id: int, index: int",
        doc: "Remove the module at `index` (required modules cannot be removed; a removed built-in's settings are reset so it does nothing). One undo step. Returns particles.modules.",
    },
    MethodDoc {
        name: "particles.move_module",
        params: "id: int, from: int, to: int",
        doc: "Move a module to another place in its stage (order matters: e.g. a speed limit holds back only the forces above it). One undo step. Returns particles.modules.",
    },
    MethodDoc {
        name: "particles.enable_module",
        params: "id: int, index: int, enabled: bool",
        doc: "Switch a module on or off; an off module keeps its settings (required modules stay on). One undo step. Returns particles.modules.",
    },
    MethodDoc {
        name: "particles.set_module",
        params: "id: int, index: int, settings: object",
        doc: "Change settings of the stackable module at `index` by key (others unchanged; unknown keys and non-finite numbers are refused). Built-in settings are particle_emitter fields (component.patch). One undo step. Returns particles.modules.",
    },
    MethodDoc {
        name: "lod.info",
        params: "id: int",
        doc: "Level-of-detail setup of an entity: {id, levels: [{level, mesh, screen_size}] (level 0 is the mesh renderer's mesh), cull_screen_size, cull_distance, hysteresis, fade_time (cross-fade seconds), force_level (authored), preview_level (editor override), camera_distance (from the editor camera)}.",
    },
    MethodDoc {
        name: "lod.preview",
        params: "id: int, level: int|null",
        doc: "Draw one level (0 = the mesh renderer's mesh) in the editor's views and screenshots to inspect it, or null for automatic selection. A transient editor override: the component's force_level is untouched, nothing is saved or undoable, and opening another scene clears it. Returns lod.info.",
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

fn req_id(p: &Value) -> Result<EntityId, RpcError> {
    param(p, "id")
        .and_then(Value::as_u64)
        .map(EntityId)
        .ok_or_else(|| RpcError::invalid_params("missing entity id parameter `id`"))
}

fn req_index(p: &Value, name: &str) -> Result<usize, RpcError> {
    param(p, name)
        .and_then(Value::as_u64)
        .and_then(|i| usize::try_from(i).ok())
        .ok_or_else(|| RpcError::invalid_params(format!("missing index parameter `{name}`")))
}

fn opt_str<'a>(p: &'a Value, name: &str) -> Result<Option<&'a str>, RpcError> {
    match param(p, name) {
        None => Ok(None),
        Some(v) => v
            .as_str()
            .map(Some)
            .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be a string"))),
    }
}

/// `particles.module_catalog`.
fn module_catalog(core: &EditorCore, p: &Value) -> Result<Value, RpcError> {
    let query = opt_str(p, "query")?.unwrap_or_default();
    let stage = opt_str(p, "stage")?
        .map(stage_from_id)
        .transpose()
        .map_err(from_editor)?;
    let emitter = match param(p, "id") {
        None => None,
        Some(_) => {
            let id = req_id(p)?;
            let e = core
                .active_world()
                .get::<ParticleEmitter>(id)
                .map(|e| (*e).clone())
                .ok_or_else(|| {
                    RpcError::invalid_params(format!("entity {id} has no particle emitter"))
                })?;
            Some(e)
        }
    };
    let modules: Vec<Value> = addable_modules(emitter.as_ref(), query, stage)
        .iter()
        .map(|m| {
            let mut v = vfx_modules::module_kind_json(m);
            v["settings"] = vfx_modules::module_settings(m);
            v
        })
        .collect();
    Ok(json!({ "modules": modules }))
}

/// Executes one particle/LOD method, or returns `None` if `method` is not one of
/// [`METHODS`].
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "particles.info" => Ok(core.particles_info()),
        "particles.control" => (|| {
            let id = req_id(p)?;
            let action = param(p, "action")
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("missing string parameter `action`"))?;
            let count = match param(p, "count") {
                None => None,
                Some(v) => Some(v.as_u64().ok_or_else(|| {
                    RpcError::invalid_params("`count` must be a non-negative integer")
                })?),
            };
            let action = ParticleAction::parse(action, count).map_err(from_editor)?;
            core.particle_control(id, action).map_err(from_editor)
        })(),
        "particles.preview" => (|| {
            let enabled = match param(p, "enabled") {
                None => None,
                Some(v) => Some(
                    v.as_bool()
                        .ok_or_else(|| RpcError::invalid_params("`enabled` must be a bool"))?,
                ),
            };
            let step = match param(p, "step") {
                None => None,
                Some(v) => Some(v.as_f64().filter(|s| s.is_finite()).ok_or_else(|| {
                    RpcError::invalid_params(format!(
                        "`step` must be a number of seconds in (0, {MAX_PREVIEW_STEP}]"
                    ))
                })?),
            };
            if let Some(e) = enabled {
                core.set_particle_preview(e);
            }
            let frames = match step {
                Some(s) => core.step_particle_preview(s).map_err(from_editor)?,
                None => 0,
            };
            let mut out = core.particles_info();
            out["frames"] = json!(frames);
            Ok(out)
        })(),
        "particles.modules" => (|| {
            let id = req_id(p)?;
            core.particle_modules(id).map_err(from_editor)
        })(),
        "particles.module_catalog" => module_catalog(core, p),
        "particles.add_module" => (|| {
            let id = req_id(p)?;
            let name = param(p, "module")
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("missing string parameter `module`"))?;
            let module = module_from_params(name, param(p, "settings")).map_err(from_editor)?;
            core.add_particle_module(id, module).map_err(from_editor)
        })(),
        "particles.remove_module" => (|| {
            let id = req_id(p)?;
            let index = req_index(p, "index")?;
            core.remove_particle_module(id, index).map_err(from_editor)
        })(),
        "particles.move_module" => (|| {
            let id = req_id(p)?;
            let (from, to) = (req_index(p, "from")?, req_index(p, "to")?);
            core.move_particle_module(id, from, to).map_err(from_editor)
        })(),
        "particles.enable_module" => (|| {
            let id = req_id(p)?;
            let index = req_index(p, "index")?;
            let enabled = param(p, "enabled")
                .and_then(Value::as_bool)
                .ok_or_else(|| RpcError::invalid_params("missing bool parameter `enabled`"))?;
            core.enable_particle_module(id, index, enabled)
                .map_err(from_editor)
        })(),
        "particles.set_module" => (|| {
            let id = req_id(p)?;
            let index = req_index(p, "index")?;
            let settings = param(p, "settings")
                .ok_or_else(|| RpcError::invalid_params("missing object parameter `settings`"))?;
            core.set_particle_module(id, index, settings)
                .map_err(from_editor)
        })(),
        "lod.info" => (|| {
            let id = req_id(p)?;
            core.lod_info(id).map_err(from_editor)
        })(),
        "lod.preview" => (|| {
            let id = req_id(p)?;
            let level = match p.get("level") {
                None => {
                    return Err(RpcError::invalid_params(
                        "missing parameter `level` (an int, or null for automatic)",
                    ));
                }
                Some(Value::Null) => None,
                Some(v) => Some(v.as_u64().and_then(|l| u32::try_from(l).ok()).ok_or_else(
                    || RpcError::invalid_params("`level` must be a non-negative int or null"),
                )?),
            };
            core.set_lod_preview(id, level).map_err(from_editor)?;
            core.lod_info(id).map_err(from_editor)
        })(),
        _ => return None,
    };
    Some(result)
}
