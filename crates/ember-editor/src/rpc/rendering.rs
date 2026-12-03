//! JSON-RPC methods for the stylised and lens rendering features: baking reflection probes
//! and authoring color gradings (built-in presets, `.grading.ron` profiles) for the scene,
//! post-process volumes and cameras. The components themselves (`reflection_probe`,
//! `post_process_volume`, a camera's `depth_of_field`, a material's `stylized`) are edited
//! with the generic component methods. Kept separate from [`super::methods`] so each
//! subsystem owns its table; `rpc.methods` and `docs/rpc.md` list every table.

use ember_runtime::core::EntityId;
use ember_runtime::core::render_features::{GradingField, GradingOverrides, GradingPreset};
use serde_json::{Value, json};

use super::methods::MethodDoc;
use super::server::RpcError;
use crate::core::{EditorCore, EditorError, GradingTarget};

/// The rendering methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "render.bake_probes",
        params: "",
        doc: "Recapture every reflection probe of the shown world in the editor's renderers (viewport and screenshots) on their next frame, after the surroundings changed. Probes also capture by themselves when they appear or move. Returns {probes} (active probes) and {generation} (bake request count).",
    },
    MethodDoc {
        name: "render.grading_presets",
        params: "",
        doc: "The built-in color grading presets: {presets: [{name, grading}]}.",
    },
    MethodDoc {
        name: "render.grading",
        params: "id?: int",
        doc: "A color grading: the scene's, or with `id` that entity's post_process_volume grading (else its camera grading). Returns {grading}, plus {overrides} (the fields the volume blends) for a post_process_volume.",
    },
    MethodDoc {
        name: "render.apply_grading",
        params: "preset?: string, profile?: string (.grading.ron path), grading?: object, id?: int",
        doc: "Set a color grading from exactly one of a built-in preset name, a saved profile or a grading object (missing fields are neutral) on the scene, or with `id` on that entity's post_process_volume (else its camera, turning its override_grading on). On a volume a preset or profile overrides every field and a grading object overrides exactly the fields it names. One undo step. Returns what render.grading returns.",
    },
    MethodDoc {
        name: "render.save_grading",
        params: "path: string (.grading.ron), id?: int",
        doc: "Save the scene's (or the entity's, see render.grading) color grading as a profile file, written atomically. Returns {path}.",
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

fn target(p: &Value) -> Result<GradingTarget, RpcError> {
    match param(p, "id") {
        None => Ok(GradingTarget::Scene),
        Some(v) => v
            .as_u64()
            .map(|id| GradingTarget::Entity(EntityId(id)))
            .ok_or_else(|| RpcError::invalid_params("`id` must be an entity id")),
    }
}

fn str_param<'a>(p: &'a Value, name: &str) -> Result<Option<&'a str>, RpcError> {
    match param(p, name) {
        None => Ok(None),
        Some(v) => v
            .as_str()
            .map(Some)
            .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be a string"))),
    }
}

fn grading_json(core: &EditorCore, target: GradingTarget) -> Result<Value, RpcError> {
    let g = core.grading(target).map_err(from_editor)?;
    let mut out =
        json!({ "grading": serde_json::to_value(g).map_err(|e| RpcError::app(e.to_string()))? });
    if let Some(overrides) = core.grading_overrides(target) {
        out["overrides"] =
            serde_json::to_value(overrides).map_err(|e| RpcError::app(e.to_string()))?;
    }
    Ok(out)
}

/// The grading fields a JSON grading object names (the fields a volume then overrides).
fn named_fields(grading: &Value) -> GradingOverrides {
    let mut fields = GradingOverrides::default();
    for field in GradingField::ALL {
        if grading.get(field.name()).is_some() {
            fields.set(field, true);
        }
    }
    fields
}

/// Executes one rendering method, or returns `None` if `method` is not one of [`METHODS`].
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "render.bake_probes" => {
            let probes = core.bake_reflection_probes();
            Ok(json!({ "probes": probes, "generation": core.probe_bake_generation() }))
        }
        "render.grading_presets" => Ok(json!({
            "presets": GradingPreset::ALL
                .iter()
                .map(|p| json!({
                    "name": p.label(),
                    "grading": serde_json::to_value(p.grading()).unwrap_or(Value::Null),
                }))
                .collect::<Vec<_>>()
        })),
        "render.grading" => target(p).and_then(|t| grading_json(core, t)),
        "render.apply_grading" => (|| {
            let target = target(p)?;
            let preset = str_param(p, "preset")?;
            let profile = str_param(p, "profile")?;
            let grading = param(p, "grading");
            let given = [preset.is_some(), profile.is_some(), grading.is_some()];
            if given.iter().filter(|g| **g).count() != 1 {
                return Err(RpcError::invalid_params(
                    "give exactly one of `preset`, `profile` or `grading`",
                ));
            }
            if let Some(name) = preset {
                let preset = GradingPreset::from_name(name).ok_or_else(|| {
                    RpcError::invalid_params(format!(
                        "unknown preset `{name}` (see render.grading_presets)"
                    ))
                })?;
                core.apply_grading_preset(target, preset)
                    .map_err(from_editor)?;
            } else if let Some(path) = profile {
                core.load_grading_profile(path, target)
                    .map_err(from_editor)?;
            } else if let Some(value) = grading {
                let g = serde_json::from_value(value.clone())
                    .map_err(|e| RpcError::invalid_params(format!("`grading`: {e}")))?;
                core.set_grading_fields(target, g, named_fields(value))
                    .map_err(from_editor)?;
            }
            grading_json(core, target)
        })(),
        "render.save_grading" => (|| {
            let path = str_param(p, "path")?
                .ok_or_else(|| RpcError::invalid_params("missing string parameter `path`"))?;
            let path = core
                .save_grading_profile(path, target(p)?)
                .map_err(from_editor)?;
            Ok(json!({ "path": path }))
        })(),
        _ => return None,
    };
    Some(result)
}
