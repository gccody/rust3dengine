//! JSON-RPC methods of the animation retargeting tool (see [`crate::core::retarget`]): the
//! side-by-side preview, baking retargeted clips to a file of their own and storing a
//! source in the target's import settings. Kept in their own table like [`super::paint`];
//! `rpc.methods` and `docs/rpc.md` list it.

use std::collections::BTreeMap;

use ember_runtime::core::import_settings::AnimationSource;
use serde_json::{Value, json};

use super::methods::{MethodDoc, finite_param, from_editor, opt_bool, param, req_str};
use super::server::RpcError;
use crate::core::EditorCore;

/// The retarget methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "retarget.preview",
        params: "target: string, source: string, clips?: [string] (the clips taken; all when empty), bone_map?: {<target bone>: <source bone>|\"\"}, clip?: string, time?: number (scrub; pauses), playing?: bool, speed?: number (0–4), step?: number (advance this many seconds)",
        doc: "Open or update the retarget preview: model `source` playing a clip on the left and, retargeted with `bone_map` (unsaved), model `target` playing it on the right, in lockstep. Returns {target, source, clip, time, duration, playing, speed, clips, retargeted (the clips that retarget), matched, bones: [[bone, source bone|null]], source_bones, warnings}.",
    },
    MethodDoc {
        name: "retarget.close",
        params: "",
        doc: "Close the retarget preview. Returns {closed}.",
    },
    MethodDoc {
        name: "retarget.bake",
        params: "target: string, source: string, clips?: [string], bone_map?: {..}, out?: string (.glb; default <target>_from_<source>.glb next to the target)",
        doc: "Write `source`'s clips retargeted onto `target` to a .glb of their own: the target's skeleton (no meshes) and the clips, which play on the target, and on models built like it, by borrowing them (every bone matches by name) without the source model. An existing file is replaced. One undo step. Returns {path, clips, warnings}.",
    },
    MethodDoc {
        name: "retarget.apply",
        params: "target: string, source: string, clips?: [string], bone_map?: {..}, replacing?: string (a source model this one takes the place of)",
        doc: "Make `target` play `source`'s clips everywhere: store the source in its import settings (`animation_sources`; an entry for the same model, or for `replacing`, is replaced). Returns the stored import settings (see model.import_settings).",
    },
];

/// The animation source in `p` (`source`, `clips`, `bone_map`).
fn source_param(p: &Value) -> Result<AnimationSource, RpcError> {
    let clips: Vec<String> = match param(p, "clips") {
        None | Some(Value::Null) => Vec::new(),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|_| RpcError::invalid_params("`clips` must be a list of clip names"))?,
    };
    let bone_map: BTreeMap<String, String> = match param(p, "bone_map") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
            RpcError::invalid_params(format!("`bone_map` must map names to names: {e}"))
        })?,
    };
    Ok(AnimationSource {
        model: req_str(p, "source")?.to_string(),
        clips,
        bone_map,
    })
}

/// Handles a retarget method; `None` when `method` is not one.
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "retarget.preview" => (|| {
            let target = req_str(p, "target")?;
            let source = source_param(p)?;
            let clip = param(p, "clip").and_then(Value::as_str);
            let preview = core
                .open_retarget(target, &source, clip)
                .map_err(from_editor)?;
            if let Some(speed) = finite_param(p, "speed")? {
                preview.set_speed(speed);
            }
            if let Some(playing) = opt_bool(p, "playing")? {
                preview.playing = playing;
            }
            if let Some(time) = finite_param(p, "time")? {
                preview.seek(time).map_err(from_editor)?;
            }
            if let Some(step) = finite_param(p, "step")? {
                // Whole steps of the preview's longest, like editor frames.
                let mut left = step.clamp(0.0, 600.0);
                while left > 0.0 {
                    let dt = left.min(crate::core::anim_preview::MAX_STEP);
                    preview.step(dt);
                    left -= dt;
                }
            }
            serde_json::to_value(preview.info()).map_err(|e| RpcError::app(e.to_string()))
        })(),
        "retarget.close" => Ok(json!({ "closed": core.close_retarget() })),
        "retarget.bake" => (|| {
            let target = req_str(p, "target")?;
            let source = source_param(p)?;
            let out = param(p, "out").and_then(Value::as_str);
            let bake = core
                .bake_retargeted_clips(target, &source, out)
                .map_err(from_editor)?;
            serde_json::to_value(bake).map_err(|e| RpcError::app(e.to_string()))
        })(),
        "retarget.apply" => (|| {
            let target = req_str(p, "target")?;
            let source = source_param(p)?;
            let replacing = param(p, "replacing").and_then(Value::as_str);
            let stored = core
                .use_animation_source(target, &source, replacing)
                .map_err(from_editor)?;
            serde_json::to_value(stored).map_err(|e| RpcError::app(e.to_string()))
        })(),
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
mod tests {
    use ember_runtime::renderer::samples::{BipedStyle, biped_glb};

    use super::super::methods::{Effects, dispatch as rpc};
    use super::*;

    fn call(core: &mut EditorCore, method: &str, params: Value) -> Result<Value, RpcError> {
        rpc(core, None, method, &params, &mut Effects::default())
    }

    #[test]
    fn retargeting_over_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_asset_bytes("hero.glb", &biped_glb(BipedStyle::Hero).unwrap())
            .unwrap();
        core.write_asset_bytes("man.glb", &biped_glb(BipedStyle::Mannequin).unwrap())
            .unwrap();
        let shown = call(
            &mut core,
            "retarget.preview",
            json!({"target": "hero.glb", "source": "man.glb", "clip": "Wave", "time": 0.25}),
        )
        .unwrap();
        assert_eq!(shown["clip"], "Wave");
        assert_eq!(shown["playing"], false);
        assert_eq!(shown["matched"], 12);
        let time = shown["time"].as_f64().unwrap();
        assert!((time - 0.25).abs() < 1e-6, "{shown}");
        // Playing on, two tenths of a second later; a bone matched by hand.
        let shown = call(
            &mut core,
            "retarget.preview",
            json!({"target": "hero.glb", "source": "man.glb", "playing": true, "step": 0.2,
                   "bone_map": {"spine_01": "mixamorig:Spine"}}),
        )
        .unwrap();
        assert_eq!(shown["matched"], 13);
        let time = shown["time"].as_f64().unwrap();
        assert!((time - 0.45).abs() < 1e-4, "{shown}");
        assert!(
            call(
                &mut core,
                "retarget.preview",
                json!({"target": "hero.glb", "source": "man.glb", "bone_map": 3}),
            )
            .is_err()
        );
        assert_eq!(
            call(&mut core, "retarget.close", json!({})).unwrap()["closed"],
            true
        );

        let bake = call(
            &mut core,
            "retarget.bake",
            json!({"target": "hero.glb", "source": "man.glb", "clips": ["Walk"], "out": "anims/hero_walk.glb"}),
        )
        .unwrap();
        assert_eq!(bake["path"], "anims/hero_walk.glb");
        assert_eq!(bake["clips"], json!(["Walk"]));
        let stored = call(
            &mut core,
            "retarget.apply",
            json!({"target": "hero.glb", "source": "anims/hero_walk.glb"}),
        )
        .unwrap();
        assert_eq!(
            stored["animation_sources"],
            json!([{"model": "anims/hero_walk.glb"}])
        );
        assert!(
            call(
                &mut core,
                "retarget.apply",
                json!({"target": "hero.glb", "source": "hero.glb"}),
            )
            .is_err()
        );
    }
}
