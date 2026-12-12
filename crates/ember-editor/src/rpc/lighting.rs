//! JSON-RPC methods for the lighting features: baking irradiance volumes (queued, run by
//! the editor's renderer a few probes per frame, polled with `lighting.bake_status`) and
//! the scene's volumetric fog, screen-space reflections and screen-space GI. The `irradiance_volume` and
//! `area_light` components are edited with the generic component methods. Kept separate
//! from [`super::methods`] so each subsystem owns its table; `rpc.methods` and
//! `docs/rpc.md` list every table.

use ember_runtime::core::EntityId;
use ember_runtime::core::lighting::{
    ScreenSpaceGiSettings, ScreenSpaceReflectionSettings, VolumetricFogSettings,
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
        doc: "Bake the irradiance volume entity `id`, or every active irradiance_volume of the scene (in entity order). Replaces a bake in progress. The editor's renderer (viewport or headless screenshot renderer) captures a few probes per frame; poll lighting.bake_status. Each finished volume is written atomically to its `data` path (or `<scene>.<id>.irradiance` next to the scene, which then becomes its `data`, one undo step). Not while playing. Returns {queued: [ids]} and the lighting.bake_status fields.",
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
        "lighting.environment" => environment(core),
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
