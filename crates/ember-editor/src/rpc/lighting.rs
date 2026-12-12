//! JSON-RPC methods for the lighting features: baking irradiance volumes (queued, run by
//! the editor's renderer a few probes per frame, polled with `lighting.bake_status`),
//! baking lightmaps (worker threads, polled with `lighting.lightmap_status`) and
//! the scene's volumetric fog, screen-space reflections and screen-space GI. The `irradiance_volume` and
//! `area_light` components are edited with the generic component methods. Kept separate
//! from [`super::methods`] so each subsystem owns its table; `rpc.methods` and
//! `docs/rpc.md` list every table.

use ember_runtime::core::EntityId;
use ember_runtime::core::lighting::{
    LightmapSettings, ScreenSpaceGiSettings, ScreenSpaceReflectionSettings, VolumetricFogSettings,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::methods::MethodDoc;
use super::server::RpcError;
use crate::core::lighting::LightingEnvironmentEdit;
use crate::core::{EditorCore, EditorError};

/// The lighting methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "lighting.bake",
        params: "id?: int",
        doc: "Bake the irradiance volume entity `id`, or every active irradiance_volume of the scene (in entity order). Replaces a bake in progress. The editor's renderer (viewport or headless screenshot renderer) captures a few probes per frame; poll lighting.bake_status. Each finished volume is written atomically to its own file next to the scene (`<scene>.<id>.irradiance`; `<scene>.<scenario>.<id>.irradiance` while a lighting scenario is active), which then becomes its `data` (one undo step). Not while playing. Returns {queued: [ids]} and the lighting.bake_status fields.",
    },
    MethodDoc {
        name: "lighting.bake_status",
        params: "",
        doc: "The irradiance bake status: {state: \"idle\"|\"queued\"|\"running\"|\"finished\"|\"failed\"|\"cancelled\", entity?, done?, total? (probe captures, running), fraction?, path? (finished), message? (failed), waiting: [ids] (queued after the current one)}.",
    },
    MethodDoc {
        name: "lighting.cancel_bake",
        params: "",
        doc: "Cancel the running irradiance bake and the queue (files already written stay). Returns {cancelled: bool} and the lighting.bake_status fields.",
    },
    MethodDoc {
        name: "lighting.bake_lightmaps",
        params: "",
        doc: "Bake the scene's lightmaps: every active, visible, rigid mesh whose mesh_renderer has `lightmap.enabled` (no skinned or LOD meshes) gets indirect light (sky, bounced sun/point/spot light, glow) path-traced on worker threads with the scene's lightmap settings. The editor's renderer starts it on the next frame; poll lighting.lightmap_status. The result is written atomically to the scene's own `<scene>.lightmap` next to it, which becomes `environment.lightmaps.data` (one undo step). Replaces a bake in progress; not while playing (play mode cancels it). Returns {objects} and the lighting.lightmap_status fields.",
    },
    MethodDoc {
        name: "lighting.lightmap_status",
        params: "",
        doc: "The lightmap bake status: {state: \"idle\"|\"queued\"|\"running\"|\"finished\"|\"failed\"|\"cancelled\", meshes?, done?, total? (texel rows, running), fraction?, eta_seconds?, path?, pages?, seconds? (finished), message? (failed)}.",
    },
    MethodDoc {
        name: "lighting.cancel_lightmap_bake",
        params: "",
        doc: "Cancel the queued or running lightmap bake (the scene keeps the lightmaps it had). Returns {cancelled: bool} and the lighting.lightmap_status fields.",
    },
    MethodDoc {
        name: "lighting.lightmaps",
        params: "",
        doc: "The scene's lightmaps: {settings (environment.lightmaps), bake_path (the file the next bake writes), lightmapped: [ids] (entities a bake covers), path?, error? (file missing or damaged), pages, page_size, meshes, texels, bytes, stale: [ids] (lightmapped entities the file has no up-to-date lightmap for: moved, mesh changed, new)}.",
    },
    MethodDoc {
        name: "lighting.set_lightmap_settings",
        params: "data?: string|null, texels_per_meter?: number, page_size?: int, samples?: int, bounces?: int, denoise?: bool",
        doc: "Change the scene's lightmap settings (`environment.lightmaps`): fields given replace the current ones, values are clamped (page size to a power of two), `data` must be a project `.lightmap` file or null (draw without lightmaps). One undo step. Returns lighting.lightmaps.",
    },
    MethodDoc {
        name: "lighting.clear_lightmaps",
        params: "",
        doc: "Stop the scene from loading lightmaps (`environment.lightmaps.data` = null, one undo step; the file stays). Returns {cleared: bool} and lighting.lightmaps.",
    },
    MethodDoc {
        name: "lighting.environment",
        params: "",
        doc: "The scene's (or the running game's) volumetric fog, screen-space reflection and screen-space GI settings: {volumetric_fog, ssr, ssgi}.",
    },
    MethodDoc {
        name: "lighting.set_environment",
        params: "volumetric_fog?: object, ssr?: object, ssgi?: object",
        doc: "Change volumetric fog, screen-space reflection and/or screen-space GI settings: each object's fields replace the current ones (fields not given are kept); values are clamped to their ranges, unknown fields are errors. One undo step. Returns lighting.environment.",
    },
    MethodDoc {
        name: "lighting.scenarios",
        params: "",
        doc: "The scene's lighting scenarios (named lightings over one layout: environment, lights, baked files; see docs/renderer.md \"Lighting scenarios\"): {active (name or null), scenarios: [{name, active, lights (count), volumes: {id: file|null}, lightmaps (file|null)}], note (baked lighting the active scenario still shares with another, or null)}. The running game's while playing.",
    },
    MethodDoc {
        name: "lighting.scenario_add",
        params: "name: string",
        doc: "Record the current lighting as scenario `name` (1-48 letters, digits, spaces, `-`, `_`; unique, also as a file name) and make it active: with a scenario active this duplicates it, and later lighting edits belong to the new one. One undo step. Returns lighting.scenarios.",
    },
    MethodDoc {
        name: "lighting.scenario_switch",
        params: "name: string",
        doc: "Make scenario `name` active: the lighting so far is recorded into the scenario left, then `name`'s environment (anti-aliasing stays shared), lights (components, on/off, directional lights' rotation) and irradiance volume files are applied, and reflection probes recapture. Bakes made next go to files named after it (`<scene>.<scenario>.<id>.irradiance`, `<scene>.<scenario>.lightmap`). One undo step (while playing: the game only). Returns lighting.scenarios.",
    },
    MethodDoc {
        name: "lighting.scenario_rename",
        params: "name: string, new_name: string",
        doc: "Rename a scenario (files it baked keep their names; the next bake uses the new one). One undo step. Returns lighting.scenarios.",
    },
    MethodDoc {
        name: "lighting.scenario_remove",
        params: "name: string",
        doc: "Remove a scenario; the active one only when it is the last (the scene keeps its lighting). Baked files stay on disk. One undo step. Returns lighting.scenarios.",
    },
    MethodDoc {
        name: "lighting.dynamic_gi",
        params: "quality?: \"low\"|\"medium\"|\"high\", add_volume?: bool",
        doc: "Dynamic GI (bounce light from off screen that follows moving lights and objects: irradiance volumes relit on the GPU while the game runs). `quality` applies a preset: the scene's relight budget and every dynamic volume's bounces, capture size and update mode (Low: OnLightChange; Medium, High: Realtime) (one undo step). `add_volume` adds a dynamic volume fitted to the scene's bounds at that quality (default: the current preset, else medium; one undo step, not while playing). Returns {quality (\"low\"|\"medium\"|\"high\"|\"custom\"), settings (environment.dynamic_gi), volumes: [{id, name}], added (id or null)}.",
    },
    MethodDoc {
        name: "lighting.new_light_intensity",
        params: "kind?: \"directional\"|\"point\"|\"spot\"|\"area\", distance?: number",
        doc: "The intensity the editor gives a new light (Create menu, Add Component) in the scene (or the running game) at its exposure: a sun the illuminance the exposure renders like the noon sun at 0 EV, a lamp half of that on what it lights `distance` m away (default: the Create menu's 2 m point, 3 m spot, 2.5 m area light), rounded to a readable value. Returns {exposure_ev, lights: [{kind, distance, intensity (Ember units), value, unit (\"lux\" or \"lm\")}]} for `kind` or every kind.",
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

fn to_json(v: impl Serialize) -> Result<Value, RpcError> {
    serde_json::to_value(v).map_err(|e| RpcError::app(e.to_string()))
}

fn status(core: &EditorCore) -> Result<Value, RpcError> {
    let state = core.irradiance_bake_state();
    let mut out = to_json(state)?;
    if let Some(f) = state.fraction() {
        out["fraction"] = json!(f);
    }
    out["waiting"] = to_json(core.queued_irradiance_bakes())?;
    Ok(out)
}

fn lightmap_status(core: &EditorCore) -> Result<Value, RpcError> {
    let state = core.lightmap_bake_state();
    let mut out = to_json(state)?;
    if let Some(f) = state.fraction() {
        out["fraction"] = json!(f);
    }
    if let Some(eta) = core.lightmap_bake_eta() {
        out["eta_seconds"] = json!(eta.as_secs_f64());
    }
    Ok(out)
}

fn lightmaps(core: &EditorCore) -> Result<Value, RpcError> {
    to_json(core.lightmaps_report())
}

fn environment(core: &EditorCore) -> Result<Value, RpcError> {
    to_json(core.lighting_environment())
}

/// `current` with the fields of the JSON object `patch` replaced (unknown fields are
/// errors).
fn merged<T: Serialize + DeserializeOwned>(
    current: &T,
    patch: &Value,
    name: &str,
) -> Result<T, RpcError> {
    let Some(fields) = patch.as_object() else {
        return Err(RpcError::invalid_params(format!(
            "`{name}` must be an object"
        )));
    };
    let mut value = to_json(current)?;
    for (key, v) in fields {
        let Some(slot) = value.get_mut(key) else {
            return Err(RpcError::invalid_params(format!(
                "`{name}` has no field `{key}`"
            )));
        };
        *slot = v.clone();
    }
    serde_json::from_value(value).map_err(|e| RpcError::invalid_params(format!("`{name}`: {e}")))
}

/// A required string parameter.
fn str_param<'a>(p: &'a Value, name: &str) -> Result<&'a str, RpcError> {
    param(p, name)
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be a string")))
}

/// `lighting.scenarios`' answer.
fn scenarios(core: &EditorCore) -> Value {
    let s = core.lighting_scenarios();
    let active = s.active_name();
    let list: Vec<Value> = s
        .list
        .iter()
        .map(|sc| {
            let volumes: serde_json::Map<String, Value> = sc
                .volumes
                .iter()
                .map(|(id, file)| (id.0.to_string(), json!(file)))
                .collect();
            json!({
                "name": sc.name,
                "active": Some(sc.name.as_str()) == active,
                "lights": sc.lights.len(),
                "volumes": volumes,
                "lightmaps": sc.environment.lightmaps.data,
            })
        })
        .collect();
    json!({
        "active": active,
        "scenarios": list,
        "note": core.scenario_bake_note(),
    })
}

/// Executes one lighting method, or returns `None` if `method` is not one of [`METHODS`].
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "lighting.bake" => (|| {
            let id = match param(p, "id") {
                None => None,
                Some(v) => {
                    Some(EntityId(v.as_u64().ok_or_else(|| {
                        RpcError::invalid_params("`id` must be an entity id")
                    })?))
                }
            };
            let queued = core.bake_irradiance_volumes(id).map_err(from_editor)?;
            let mut out = status(core)?;
            out["queued"] = to_json(queued)?;
            Ok(out)
        })(),
        "lighting.bake_status" => status(core),
        "lighting.cancel_bake" => {
            let cancelled = core.cancel_irradiance_bake();
            status(core).map(|mut out| {
                out["cancelled"] = json!(cancelled);
                out
            })
        }
        "lighting.bake_lightmaps" => (|| {
            let objects = core.bake_lightmaps().map_err(from_editor)?;
            let mut out = lightmap_status(core)?;
            out["objects"] = json!(objects);
            Ok(out)
        })(),
        "lighting.lightmap_status" => lightmap_status(core),
        "lighting.cancel_lightmap_bake" => {
            let cancelled = core.cancel_lightmap_bake();
            lightmap_status(core).map(|mut out| {
                out["cancelled"] = json!(cancelled);
                out
            })
        }
        "lighting.lightmaps" => lightmaps(core),
        "lighting.set_lightmap_settings" => (|| {
            if p.as_object().is_none_or(|o| o.is_empty()) {
                return Err(RpcError::invalid_params(
                    "give the lightmap settings to change (texels_per_meter, page_size, samples, bounces, denoise, data)",
                ));
            }
            let current = core.settings.environment.lightmaps.clone();
            let settings = merged::<LightmapSettings>(&current, p, "params")?;
            core.set_lightmap_settings(settings).map_err(from_editor)?;
            lightmaps(core)
        })(),
        "lighting.clear_lightmaps" => (|| {
            let cleared = core.clear_lightmaps().map_err(from_editor)?;
            let mut out = lightmaps(core)?;
            out["cleared"] = json!(cleared);
            Ok(out)
        })(),
        "lighting.environment" => environment(core),
        "lighting.scenarios" => Ok(scenarios(core)),
        "lighting.dynamic_gi" => (|| {
            use ember_runtime::core::lighting::LightingQuality;
            let quality = match param(p, "quality") {
                None => None,
                Some(v) => Some(v.as_str().and_then(LightingQuality::from_name).ok_or_else(
                    || {
                        RpcError::invalid_params(
                            "`quality` must be \"low\", \"medium\" or \"high\"",
                        )
                    },
                )?),
            };
            let add = match param(p, "add_volume") {
                None => false,
                Some(v) => v.as_bool().ok_or_else(|| {
                    RpcError::invalid_params("`add_volume` must be true or false")
                })?,
            };
            let added = if add {
                let q = quality
                    .or_else(|| core.dynamic_gi_quality())
                    .unwrap_or_default();
                Some(core.add_dynamic_gi(q).map_err(from_editor)?)
            } else {
                if let Some(q) = quality {
                    core.set_dynamic_gi_quality(q).map_err(from_editor)?;
                }
                None
            };
            let settings = match &core.play {
                Some(p) => p.sim.state.settings.environment.dynamic_gi,
                None => core.settings.environment.dynamic_gi,
            };
            let volumes: Vec<Value> = core
                .dynamic_gi_volumes()
                .into_iter()
                .map(|(id, name)| json!({"id": id.0, "name": name}))
                .collect();
            Ok(json!({
                "quality": core.dynamic_gi_quality().map_or("custom", |q| q.name()),
                "settings": to_json(settings)?,
                "volumes": volumes,
                "added": added.map(|id| id.0),
            }))
        })(),
        "lighting.scenario_add" => (|| {
            core.add_lighting_scenario(str_param(p, "name")?)
                .map_err(from_editor)?;
            Ok(scenarios(core))
        })(),
        "lighting.scenario_switch" => (|| {
            core.switch_lighting_scenario(str_param(p, "name")?)
                .map_err(from_editor)?;
            Ok(scenarios(core))
        })(),
        "lighting.scenario_rename" => (|| {
            core.rename_lighting_scenario(str_param(p, "name")?, str_param(p, "new_name")?)
                .map_err(from_editor)?;
            Ok(scenarios(core))
        })(),
        "lighting.scenario_remove" => (|| {
            core.remove_lighting_scenario(str_param(p, "name")?)
                .map_err(from_editor)?;
            Ok(scenarios(core))
        })(),
        "lighting.new_light_intensity" => (|| {
            use crate::core::light_defaults::NewLightKind;
            let kinds = match param(p, "kind") {
                None => NewLightKind::ALL.to_vec(),
                Some(v) => {
                    let kind = v
                        .as_str()
                        .and_then(NewLightKind::from_name)
                        .ok_or_else(|| {
                            RpcError::invalid_params(
                                "`kind` must be directional, point, spot or area",
                            )
                        })?;
                    vec![kind]
                }
            };
            let distance = match param(p, "distance") {
                None => None,
                Some(v) => Some(
                    v.as_f64()
                        .map(|d| d as f32)
                        .filter(|d| d.is_finite() && *d > 0.0)
                        .ok_or_else(|| {
                            RpcError::invalid_params("`distance` must be a positive number")
                        })?,
                ),
            };
            let lights: Vec<Value> = kinds
                .into_iter()
                .map(|kind| {
                    let d = distance.unwrap_or(kind.default_distance());
                    let intensity = core.new_light_intensity(kind, d);
                    let unit = if kind == NewLightKind::Directional {
                        "lux"
                    } else {
                        "lm"
                    };
                    json!({
                        "kind": kind.name(),
                        "distance": d,
                        "intensity": intensity,
                        "value": intensity * kind.display_per_unit(),
                        "unit": unit,
                    })
                })
                .collect();
            Ok(json!({"exposure_ev": core.scene_exposure_ev(), "lights": lights}))
        })(),
        "lighting.set_environment" => (|| {
            let env = core.lighting_environment();
            let edit = LightingEnvironmentEdit {
                volumetric_fog: param(p, "volumetric_fog")
                    .map(|v| {
                        merged::<VolumetricFogSettings>(&env.volumetric_fog, v, "volumetric_fog")
                    })
                    .transpose()?,
                ssr: param(p, "ssr")
                    .map(|v| merged::<ScreenSpaceReflectionSettings>(&env.ssr, v, "ssr"))
                    .transpose()?,
                ssgi: param(p, "ssgi")
                    .map(|v| merged::<ScreenSpaceGiSettings>(&env.ssgi, v, "ssgi"))
                    .transpose()?,
            };
            if edit == LightingEnvironmentEdit::default() {
                return Err(RpcError::invalid_params(
                    "give `volumetric_fog`, `ssr` and/or `ssgi`",
                ));
            }
            core.set_lighting_environment(edit).map_err(from_editor)?;
            environment(core)
        })(),
        _ => return None,
    };
    Some(result)
}
