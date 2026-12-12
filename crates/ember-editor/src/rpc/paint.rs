//! JSON-RPC methods for mesh painting: vertex colours and texture painting with the same
//! brush as the scene view's paint tool (see [`crate::core::paint`]). A stroke is a list
//! of world-space points the brush dabs at, one undo step. Kept in their own table like
//! [`super::paths`]; `rpc.methods` and `docs/rpc.md` list it.

use ember_runtime::core::glam::Vec3;
use serde_json::{Value, json};

use super::methods::{
    MethodDoc, from_editor, id_list, opt_bool, param, req_id, req_str, vec3_param,
};
use super::server::RpcError;
use crate::core::EditorCore;
use crate::core::paint::{
    MAX_STROKE_DABS, MAX_TEXTURE_SIZE, PaintBrush, PaintMode, TEXTURE_SIZES, TextureSlot,
};

/// The paint methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "paint.stroke",
        params: "ids: [int], points: [[x,y,z]] (world; the brush dabs at each), mode?: \"vertex\" | \"texture\" (vertex), texture?: string (texture mode: a PNG the objects' materials use), brush?: {radius (m, 0.5), strength (0–1, 0.5), falloff: \"smooth\" | \"linear\" | \"constant\", color: [r,g,b,a] (0–255), erase_color, channels: [bool; 4] (R, G, B, A; default R, G, B), front_only (true)}, erase?: bool (paint erase_color), view_dir?: [x,y,z] (from the eye; with front_only only surfaces facing it are painted)",
        doc: "Paint a brush stroke onto objects: their vertex colours (saved with the scene) or a texture (the PNG is saved). One undo step (undo restores the file). Returns {changed} (vertices or texels).",
    },
    MethodDoc {
        name: "paint.fill",
        params: "ids: [int], color: [r,g,b,a], mode?: \"vertex\" | \"texture\", texture?: string, channels?: [bool; 4] (all)",
        doc: "Fill the objects' vertex colours, or a whole texture, with one colour in the given channels. One undo step. Returns {changed}.",
    },
    MethodDoc {
        name: "paint.clear",
        params: "ids: [int]",
        doc: "Remove the vertex colours painted onto the objects (they draw their mesh's own again). One undo step. Returns {cleared} (objects that had some).",
    },
    MethodDoc {
        name: "paint.sample",
        params: "id: int, at: [x,y,z], mode?: \"vertex\" | \"texture\", texture?: string",
        doc: "The colour at the point of the object's surface closest to `at`: its vertex colour, or the texel of `texture` there (the eyedropper). Returns {color: [r,g,b,a]}.",
    },
    MethodDoc {
        name: "paint.textures",
        params: "id: int",
        doc: "The PNG textures of an object's materials that can be painted: [{path, slot}] (slot: \"Base colour\", \"Occlusion\", a shader parameter name, ...).",
    },
    MethodDoc {
        name: "paint.create_texture",
        params: "id: int, slot: \"base_color\" | \"metallic_roughness\" | \"occlusion\" | \"shader:<parameter>\", size?: int (1024; 16–8192)",
        doc: "Create a square PNG in assets/textures/ named after the object, filled with the slot's neutral colour (white; black for shader masks), and assign it to the object's material (its material asset when it has one). One undo step. Returns {path}.",
    },
];

fn mode_param(p: &Value) -> Result<PaintMode, RpcError> {
    match param(p, "mode").and_then(Value::as_str) {
        None | Some("vertex") => Ok(PaintMode::Vertex),
        Some("texture") => Ok(PaintMode::Texture),
        Some(other) => Err(RpcError::invalid_params(format!(
            "unknown mode `{other}` (use \"vertex\" or \"texture\")"
        ))),
    }
}

fn color_param(p: &Value, name: &str) -> Result<Option<[u8; 4]>, RpcError> {
    match param(p, name) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => serde_json::from_value::<[u8; 4]>(v.clone())
            .map(Some)
            .map_err(|_| {
                RpcError::invalid_params(format!("`{name}` must be [r, g, b, a] (0–255)"))
            }),
    }
}

fn channels_param(p: &Value) -> Result<Option<[bool; 4]>, RpcError> {
    match param(p, "channels") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => serde_json::from_value::<[bool; 4]>(v.clone())
            .map(Some)
            .map_err(|_| RpcError::invalid_params("`channels` must be [r, g, b, a] booleans")),
    }
}

fn finite3(p: &Value, name: &str) -> Result<Option<Vec3>, RpcError> {
    match vec3_param(p, name)? {
        Some(v) if !v.is_finite() => {
            Err(RpcError::invalid_params(format!("`{name}` must be finite")))
        }
        v => Ok(v),
    }
}

/// Handles a paint method; `None` when `method` is not one.
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "paint.stroke" => (|| {
            let ids = id_list(p, "ids")?;
            let points: Vec<[f32; 3]> = param(p, "points")
                .map(|v| serde_json::from_value(v.clone()))
                .transpose()
                .map_err(|_| RpcError::invalid_params("`points` must be [[x, y, z], ...]"))?
                .ok_or_else(|| RpcError::invalid_params("missing `points`"))?;
            if points.len() > MAX_STROKE_DABS {
                return Err(RpcError::invalid_params(format!(
                    "a stroke has at most {MAX_STROKE_DABS} points"
                )));
            }
            let points: Vec<Vec3> = points.into_iter().map(Vec3::from_array).collect();
            if points.iter().any(|v| !v.is_finite()) {
                return Err(RpcError::invalid_params("`points` must be finite"));
            }
            let brush = match param(p, "brush") {
                None | Some(Value::Null) => PaintBrush::default(),
                Some(v) => serde_json::from_value(v.clone())
                    .map_err(|e| RpcError::invalid_params(format!("bad `brush`: {e}")))?,
            };
            let mode = mode_param(p)?;
            let texture = param(p, "texture").and_then(Value::as_str);
            let erase = opt_bool(p, "erase")?.unwrap_or(false);
            let view = finite3(p, "view_dir")?;
            let changed = core
                .paint_stroke(&ids, mode, texture, brush, erase, &points, view)
                .map_err(from_editor)?;
            Ok(json!({ "changed": changed }))
        })(),
        "paint.fill" => (|| {
            let ids = id_list(p, "ids")?;
            let color = color_param(p, "color")?
                .ok_or_else(|| RpcError::invalid_params("missing `color` ([r, g, b, a])"))?;
            let channels = channels_param(p)?.unwrap_or([true; 4]);
            let mode = mode_param(p)?;
            let texture = param(p, "texture").and_then(Value::as_str);
            let changed = core
                .paint_fill(&ids, mode, texture, color, channels)
                .map_err(from_editor)?;
            Ok(json!({ "changed": changed }))
        })(),
        "paint.clear" => (|| {
            let ids = id_list(p, "ids")?;
            let n = core.clear_vertex_paint(&ids).map_err(from_editor)?;
            Ok(json!({ "cleared": n }))
        })(),
        "paint.sample" => (|| {
            let id = req_id(p, "id")?;
            let at = finite3(p, "at")?
                .ok_or_else(|| RpcError::invalid_params("missing `at` ([x, y, z])"))?;
            let mode = mode_param(p)?;
            let texture = param(p, "texture").and_then(Value::as_str);
            let c = core
                .paint_sample(id, mode, texture, at)
                .map_err(from_editor)?;
            Ok(json!({ "color": c }))
        })(),
        "paint.textures" => (|| {
            let id = req_id(p, "id")?;
            let list = core.paintable_textures(id).map_err(from_editor)?;
            Ok(serde_json::to_value(list).unwrap_or(Value::Null))
        })(),
        "paint.create_texture" => (|| {
            let id = req_id(p, "id")?;
            let slot_name = req_str(p, "slot")?;
            let slot = TextureSlot::parse(slot_name).ok_or_else(|| {
                RpcError::invalid_params(format!(
                    "unknown slot `{slot_name}` (base_color, metallic_roughness, occlusion or shader:<parameter>)"
                ))
            })?;
            let size = match param(p, "size") {
                None | Some(Value::Null) => TEXTURE_SIZES[2],
                Some(v) => v
                    .as_u64()
                    .and_then(|s| u32::try_from(s).ok())
                    .filter(|s| (16..=MAX_TEXTURE_SIZE).contains(s))
                    .ok_or_else(|| {
                        RpcError::invalid_params(format!(
                            "`size` must be an integer from 16 to {MAX_TEXTURE_SIZE}"
                        ))
                    })?,
            };
            let path = core
                .create_paint_texture(id, &slot, size)
                .map_err(from_editor)?;
            Ok(json!({ "path": path }))
        })(),
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::super::methods::{Effects, dispatch as rpc};
    use super::*;

    fn call(core: &mut EditorCore, method: &str, params: Value) -> Result<Value, RpcError> {
        rpc(core, None, method, &params, &mut Effects::default())
    }

    #[test]
    fn vertex_and_texture_painting_over_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let made = call(
            &mut core,
            "entity.create",
            json!({"name": "Rock", "components": {"mesh_renderer": {"mesh": {"Primitive": "Sphere"}}}}),
        )
        .unwrap();
        let id = made["id"].as_u64().unwrap();
        // Vertex colours: paint the top red, read it back, clear.
        let done = call(
            &mut core,
            "paint.stroke",
            json!({"ids": [id], "points": [[0, 0.5, 0]], "brush": {"radius": 0.3, "strength": 1, "falloff": "constant", "color": [255, 0, 0, 255]}}),
        )
        .unwrap();
        assert!(done["changed"].as_u64().unwrap() > 0);
        let top = call(
            &mut core,
            "paint.sample",
            json!({"id": id, "at": [0, 0.5, 0]}),
        )
        .unwrap();
        assert_eq!(top["color"], json!([255, 0, 0, 255]));
        let bottom = call(
            &mut core,
            "paint.sample",
            json!({"id": id, "at": [0, -0.5, 0]}),
        )
        .unwrap();
        assert_eq!(bottom["color"], json!([255, 255, 255, 255]));
        assert_eq!(
            call(&mut core, "paint.clear", json!({"ids": [id]})).unwrap()["cleared"],
            1
        );
        // A mask texture for a shader parameter, painted and filled.
        let tex = call(
            &mut core,
            "paint.create_texture",
            json!({"id": id, "slot": "shader:mask", "size": 32}),
        )
        .unwrap();
        let path = tex["path"].as_str().unwrap().to_string();
        let listed = call(&mut core, "paint.textures", json!({"id": id})).unwrap();
        assert_eq!(listed, json!([{"path": path, "slot": "mask"}]));
        call(
            &mut core,
            "paint.fill",
            json!({"ids": [id], "mode": "texture", "texture": path, "color": [128, 128, 128, 255]}),
        )
        .unwrap();
        let s = call(
            &mut core,
            "paint.sample",
            json!({"id": id, "mode": "texture", "texture": path, "at": [0.5, 0, 0]}),
        )
        .unwrap();
        assert_eq!(s["color"], json!([128, 128, 128, 255]));
        // Bad input is refused.
        for (m, params) in [
            ("paint.stroke", json!({"ids": [id]})),
            (
                "paint.stroke",
                json!({"ids": [id], "points": [[0, 0, 0]], "mode": "oil"}),
            ),
            ("paint.fill", json!({"ids": [id], "color": [300, 0, 0, 0]})),
            (
                "paint.create_texture",
                json!({"id": id, "slot": "base_color", "size": 3}),
            ),
            ("paint.create_texture", json!({"id": id, "slot": "wood"})),
        ] {
            assert!(call(&mut core, m, params).is_err(), "{m}");
        }
    }
}
