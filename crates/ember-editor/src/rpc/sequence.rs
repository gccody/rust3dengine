//! JSON-RPC methods for sequences (`.sequence` cinematics): creating, reading and writing
//! them, keying the scene's current values at a time (transforms, component fields, scene
//! settings, camera cuts), sampling and previewing them in the editor viewport, rendering
//! them to frames, and driving Sequence Players in play mode. Kept apart from
//! [`super::methods`] so the subsystem owns its table; `rpc.methods` and `docs/rpc.md` list
//! every table.

use ember_runtime::core::EntityId;
use ember_runtime::core::sequence::{Sequence, TrackValue, numeric_fields};
use serde_json::{Value, json};

use super::methods::MethodDoc;
use super::server::RpcError;
use crate::core::{EditorCore, EditorError, SequenceAction};

/// The sequence methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "sequence.create",
        params: "path: string (ends in .sequence), sequence?: object",
        doc: "Create a sequence asset (fails if it exists): the given sequence, else an empty 5 s one at 30 fps. Undoable. Returns {path, sequence}.",
    },
    MethodDoc {
        name: "sequence.get",
        params: "path: string",
        doc: "Read a sequence: {path, sequence: {description, duration, frame_rate, loop_start, loop_end, tracks: [{name, target, muted, kind: {Transform|Property|CameraCuts|Animation|Audio|Event: ...}}]}}. Keys are {time, value, interp: Constant|Linear|Ease|Bezier, in_tangent, out_tangent}.",
    },
    MethodDoc {
        name: "sequence.set",
        params: "path: string, sequence: object, label?: string",
        doc: "Write a whole sequence (same JSON as sequence.get; unknown fields and non-finite numbers are errors; keys are sorted). One undo step. Returns {path, changed}.",
    },
    MethodDoc {
        name: "sequence.key_transform",
        params: "path: string, entity: int, time: float",
        doc: "Key the entity's local position, rotation (Euler degrees) and scale at `time` (snapped to a frame) into its transform track, creating the track (targets are entity paths: the entity needs a name its siblings do not share). Undoable. Returns {track}.",
    },
    MethodDoc {
        name: "sequence.key_property",
        params: "path: string, entity: int, component: string, field: string, time: float",
        doc: "Key a number or vector field (dot path, e.g. point_light.intensity, mesh_renderer.material.base_color) of the entity's component at `time` with its current value, creating the property track. Undoable. Returns {track}.",
    },
    MethodDoc {
        name: "sequence.key_setting",
        params: "path: string, field: string, time: float",
        doc: "Key a numeric scene setting (dot path into scene.settings, e.g. environment.exposure_ev) at `time`. Undoable. Returns {track}.",
    },
    MethodDoc {
        name: "sequence.add_camera_cut",
        params: "path: string, camera: int, time: float, blend?: float",
        doc: "Cut to a camera entity at `time` (blending from the previous cut over `blend` seconds), creating the Camera Cuts track. Undoable. Returns {track}.",
    },
    MethodDoc {
        name: "sequence.fields",
        params: "entity: int",
        doc: "What sequences can key on an entity: [{component, field, channels, value}] for every number and vector of 2–4 numbers of its components.",
    },
    MethodDoc {
        name: "sequence.sample",
        params: "path: string, time: float",
        doc: "The sequence's values at `time`: {tracks: [{index, name, target, value}], camera: {from, to, blend}|null, events: [names firing in (time-1/fps, time]]}.",
    },
    MethodDoc {
        name: "sequence.preview",
        params: "path: string, time: float, playing?: bool (false)",
        doc: "Show the sequence at `time` in the editor viewport (edit mode; the scene itself is not changed) and play its sounds as the timeline does: with `playing`, the sections the playhead crossed since the last call (all under it after a stop or jump, part-way through); without, a short scrub grain of each section under the playhead when `time` moved. Returns {time, camera (whether it has a camera cut there), warnings, sounds: [{clip, position, grain}]}.",
    },
    MethodDoc {
        name: "sequence.end_preview",
        params: "",
        doc: "Stop previewing: the viewport shows the scene again.",
    },
    MethodDoc {
        name: "sequence.render",
        params: "path: string, out: string (folder), width?: int, height?: int, fps?: int, encode?: bool",
        doc: "Render the sequence in the edited scene (unsaved edits included) to numbered PNG frames in `out` (default size: the project window, fps: the sequence's frame rate); with encode, also movie.mp4 through ffmpeg. Needs a GPU. Returns {frames, folder, video, encode_error}.",
    },
    MethodDoc {
        name: "sequence.control",
        params: "entity: int, action: \"play\"|\"pause\"|\"stop\"|\"seek\"|\"status\", time?: float",
        doc: "Play mode: drive the Sequence Player on the entity. Returns {time, duration, playing}.",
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

fn req_entity(p: &Value, name: &str) -> Result<EntityId, RpcError> {
    param(p, name)
        .and_then(Value::as_u64)
        .map(EntityId)
        .ok_or_else(|| RpcError::invalid_params(format!("missing entity id parameter `{name}`")))
}

fn req_time(p: &Value) -> Result<f32, RpcError> {
    super::methods::finite_param(p, "time")?
        .ok_or_else(|| RpcError::invalid_params("missing number parameter `time`"))
}

fn opt_u32(p: &Value, name: &str) -> Result<Option<u32>, RpcError> {
    match param(p, name) {
        None => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be a whole number"))),
    }
}

fn sequence_param(p: &Value) -> Result<Sequence, RpcError> {
    let v = param(p, "sequence")
        .cloned()
        .ok_or_else(|| RpcError::invalid_params("missing object parameter `sequence`"))?;
    let seq: Sequence = serde_json::from_value(v).map_err(|e| {
        RpcError::invalid_params(format!("`sequence` is not a valid sequence: {e}"))
    })?;
    seq.check()
        .map_err(|e| RpcError::invalid_params(e.to_string()))?;
    Ok(seq)
}

fn value_json(v: &TrackValue) -> Value {
    match v {
        TrackValue::Transform {
            position,
            rotation,
            scale,
        } => json!({"position": position, "rotation": rotation, "scale": scale}),
        TrackValue::Property(values) => json!(values),
        TrackValue::Camera(shot) => {
            json!({"from": shot.from, "to": shot.to, "blend": shot.blend})
        }
        TrackValue::Animation { clip, time } => json!({"clip": clip, "time": time}),
    }
}

/// Executes one sequence method, or returns `None` if `method` is not one of [`METHODS`].
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "sequence.create" => (|| {
            let path = req_str(p, "path")?;
            let seq = if param(p, "sequence").is_some() {
                Some(sequence_param(p)?)
            } else {
                None
            };
            let path = core
                .create_sequence(path, seq.as_ref())
                .map_err(from_editor)?;
            let seq = core.read_sequence(&path).map_err(from_editor)?;
            Ok(json!({"path": path, "sequence": seq}))
        })(),
        "sequence.get" => (|| {
            let path = req_str(p, "path")?;
            let seq = core.read_sequence(path).map_err(from_editor)?;
            Ok(json!({"path": path, "sequence": seq}))
        })(),
        "sequence.set" => (|| {
            let path = req_str(p, "path")?;
            let seq = sequence_param(p)?;
            let label = param(p, "label").and_then(Value::as_str).unwrap_or("");
            let w = core
                .write_sequence(path, &seq, label)
                .map_err(from_editor)?;
            Ok(serde_json::to_value(w).unwrap_or(Value::Null))
        })(),
        "sequence.key_transform" => (|| {
            let path = req_str(p, "path")?;
            let id = req_entity(p, "entity")?;
            let time = req_time(p)?;
            let track = core
                .edit_sequence(path, "Key transform", |seq, core| {
                    crate::core::key_transform(seq, core.active_world(), id, time)
                })
                .map_err(from_editor)?;
            Ok(json!({"track": track}))
        })(),
        "sequence.key_property" => (|| {
            let path = req_str(p, "path")?;
            let id = req_entity(p, "entity")?;
            let component = req_str(p, "component")?.to_string();
            let field = req_str(p, "field")?.to_string();
            let time = req_time(p)?;
            let label = format!("Key {component}.{field}");
            let track = core
                .edit_sequence(path, &label, |seq, core| {
                    crate::core::key_property(
                        seq,
                        core.active_world(),
                        id,
                        &component,
                        &field,
                        time,
                    )
                })
                .map_err(from_editor)?;
            Ok(json!({"track": track}))
        })(),
        "sequence.key_setting" => (|| {
            let path = req_str(p, "path")?;
            let field = req_str(p, "field")?.to_string();
            let time = req_time(p)?;
            let label = format!("Key scene {field}");
            let track = core
                .edit_sequence(path, &label, |seq, core| {
                    crate::core::key_setting(seq, &core.settings, &field, time)
                })
                .map_err(from_editor)?;
            Ok(json!({"track": track}))
        })(),
        "sequence.add_camera_cut" => (|| {
            let path = req_str(p, "path")?;
            let camera = req_entity(p, "camera")?;
            let time = req_time(p)?;
            let blend = super::methods::finite_param(p, "blend")?.unwrap_or(0.0);
            let track = core
                .edit_sequence(path, "Add camera cut", |seq, core| {
                    crate::core::add_camera_cut(seq, core.active_world(), camera, time, blend)
                })
                .map_err(from_editor)?;
            Ok(json!({"track": track}))
        })(),
        "sequence.fields" => (|| {
            let id = req_entity(p, "entity")?;
            let world = core.active_world();
            if !world.contains(id) {
                return Err(RpcError::invalid_params(format!(
                    "entity {id} does not exist"
                )));
            }
            let mut out = Vec::new();
            for kind in world.component_kinds(id).unwrap_or_default() {
                let Ok(j) = world.get_component_json(id, kind) else {
                    continue;
                };
                for (field, channels) in numeric_fields(&j) {
                    let value = ember_runtime::core::sequence::field_values(&j, &field);
                    out.push(json!({
                        "component": kind.name(),
                        "field": field,
                        "channels": channels,
                        "value": value,
                    }));
                }
            }
            Ok(Value::Array(out))
        })(),
        "sequence.sample" => (|| {
            let path = req_str(p, "path")?;
            let time = req_time(p)?;
            let seq = core.read_sequence(path).map_err(from_editor)?;
            let tracks: Vec<Value> = seq
                .tracks
                .iter()
                .enumerate()
                .filter_map(|(i, t)| {
                    let v = t.sample(time)?;
                    Some(json!({
                        "index": i,
                        "name": crate::core::track_title(t),
                        "target": t.target,
                        "value": value_json(&v),
                    }))
                })
                .collect();
            let camera = seq
                .camera_at(time)
                .map(|s| json!({"from": s.from, "to": s.to, "blend": s.blend}));
            let frame = 1.0 / seq.frame_rate.max(1.0);
            let events: Vec<&str> = seq
                .events_between(time - frame, time)
                .into_iter()
                .map(|(_, e)| e.name.as_str())
                .collect();
            Ok(json!({"tracks": tracks, "camera": camera, "events": events}))
        })(),
        "sequence.preview" => (|| {
            let path = req_str(p, "path")?;
            let time = req_time(p)?;
            let seq = core.read_sequence(path).map_err(from_editor)?;
            let playing = match param(p, "playing") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err(RpcError::invalid_params("`playing` must be a boolean")),
            };
            core.preview_sequence(path, &seq, time)
                .map_err(from_editor)?;
            if let Some(shown) = core.sequence_preview().map(|p| (p.path.clone(), p.time)) {
                core.sequence_audio(&shown.0, &seq, shown.1, playing);
            }
            let preview = core.sequence_preview();
            Ok(json!({
                "time": preview.map(|p| p.time),
                "camera": preview.is_some_and(|p| p.camera.is_some()),
                "warnings": preview.map(|p| p.warnings.clone()).unwrap_or_default(),
                "sounds": core.sequence_sounds(),
            }))
        })(),
        "sequence.end_preview" => {
            core.end_sequence_preview();
            Ok(json!({}))
        }
        "sequence.render" => (|| {
            let path = req_str(p, "path")?;
            let out = req_str(p, "out")?;
            let seq = core.read_sequence(path).map_err(from_editor)?;
            let width = opt_u32(p, "width")?.unwrap_or(core.manifest.window.width);
            let height = opt_u32(p, "height")?.unwrap_or(core.manifest.window.height);
            let fps = opt_u32(p, "fps")?.unwrap_or(seq.frame_rate.round() as u32);
            let encode = param(p, "encode").and_then(Value::as_bool).unwrap_or(false);
            if out.trim().is_empty() {
                return Err(RpcError::invalid_params("`out` must name a folder"));
            }
            // Relative folders are inside the project, as in File → Render Sequence….
            let out = core.project_dir.join(out.trim());
            let job = core
                .sequence_render_job(path, out, (width, height), fps, encode)
                .map_err(from_editor)?;
            let report = job.run(&mut |_| true).map_err(RpcError::app)?;
            Ok(serde_json::to_value(report).unwrap_or(Value::Null))
        })(),
        "sequence.control" => (|| {
            let id = req_entity(p, "entity")?;
            let action = match req_str(p, "action")? {
                "play" => SequenceAction::Play,
                "pause" => SequenceAction::Pause,
                "stop" => SequenceAction::Stop,
                "seek" => SequenceAction::Seek(req_time(p)?),
                "status" => SequenceAction::Status,
                other => {
                    return Err(RpcError::invalid_params(format!(
                        "unknown action `{other}` (play, pause, stop, seek or status)"
                    )));
                }
            };
            let (time, duration, playing) =
                core.sequence_control(id, action).map_err(from_editor)?;
            Ok(json!({"time": time, "duration": duration, "playing": playing}))
        })(),
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::glam::Vec3;
    use ember_runtime::core::{Camera, PointLight, Transform};

    fn core() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        (dir, core)
    }

    fn call(core: &mut EditorCore, method: &str, p: Value) -> Result<Value, RpcError> {
        dispatch(core, method, &p).expect("a sequence method")
    }

    #[test]
    fn every_method_is_dispatched() {
        let (_d, mut core) = core();
        for m in METHODS {
            assert!(
                dispatch(&mut core, m.name, &json!({})).is_some(),
                "{} is not dispatched",
                m.name
            );
        }
        assert!(dispatch(&mut core, "sequence.nope", &json!({})).is_none());
    }

    #[test]
    fn an_agent_keys_a_cinematic_and_previews_it() {
        let (_d, mut core) = core();
        let cube = core
            .create_entity("Hero Box", None, Some(Transform::default()))
            .unwrap();
        let lamp = core
            .create_entity("Key Lamp", None, Some(Transform::default()))
            .unwrap();
        let cam = core
            .create_entity("Shot Cam", None, Some(Transform::default()))
            .unwrap();
        core.edit("setup", |w, _| {
            w.insert(lamp, PointLight::default()).unwrap();
            w.insert(cam, Camera::default()).unwrap();
            w.insert(cam, Transform::from_translation(Vec3::new(0.0, 2.0, 8.0)))
                .unwrap();
            Ok(())
        })
        .unwrap();
        let path = "cinematics/intro.sequence";
        let r = call(&mut core, "sequence.create", json!({"path": path})).unwrap();
        assert_eq!(r["path"], path);
        assert_eq!(r["sequence"]["duration"], 5.0);
        // Key the cube at 0 s, move it, key it at 2 s.
        call(
            &mut core,
            "sequence.key_transform",
            json!({"path": path, "entity": cube.0, "time": 0.0}),
        )
        .unwrap();
        core.edit("move", |w, _| {
            w.insert(cube, Transform::from_translation(Vec3::new(4.0, 0.0, 0.0)))
                .unwrap();
            Ok(())
        })
        .unwrap();
        let r = call(
            &mut core,
            "sequence.key_transform",
            json!({"path": path, "entity": cube.0, "time": 2.0}),
        )
        .unwrap();
        assert_eq!(r["track"], 0);
        // The lamp's intensity, a scene setting and a camera cut.
        let fields = call(&mut core, "sequence.fields", json!({"entity": lamp.0})).unwrap();
        assert!(
            fields
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["component"] == "point_light" && f["field"] == "intensity")
        );
        let r = call(
            &mut core,
            "sequence.key_property",
            json!({"path": path, "entity": lamp.0, "component": "point_light", "field": "intensity", "time": 1.0}),
        )
        .unwrap();
        assert_eq!(r["track"], 1);
        call(
            &mut core,
            "sequence.key_setting",
            json!({"path": path, "field": "environment.exposure_ev", "time": 0.0}),
        )
        .unwrap();
        call(
            &mut core,
            "sequence.add_camera_cut",
            json!({"path": path, "camera": cam.0, "time": 0.0}),
        )
        .unwrap();
        let seq = call(&mut core, "sequence.get", json!({"path": path})).unwrap();
        assert_eq!(seq["sequence"]["tracks"].as_array().unwrap().len(), 4);
        // Halfway between the keys the cube is halfway (ease is symmetric).
        let s = call(
            &mut core,
            "sequence.sample",
            json!({"path": path, "time": 1.0}),
        )
        .unwrap();
        let x = s["tracks"][0]["value"]["position"][0].as_f64().unwrap();
        assert!((x - 2.0).abs() < 1e-4, "{x}");
        assert_eq!(s["camera"]["to"], "Shot Cam");
        // The preview moves the cube in its own copy of the scene, not in the scene.
        let r = call(
            &mut core,
            "sequence.preview",
            json!({"path": path, "time": 0.0}),
        )
        .unwrap();
        assert_eq!(r["camera"], true);
        assert_eq!(r["warnings"], json!([]));
        let shown = core
            .sequence_preview()
            .unwrap()
            .world()
            .get::<Transform>(cube)
            .map(|t| t.translation)
            .unwrap();
        assert!(shown.abs_diff_eq(Vec3::ZERO, 1e-4), "{shown}");
        let edited = core
            .world
            .get::<Transform>(cube)
            .map(|t| t.translation)
            .unwrap();
        assert!(edited.abs_diff_eq(Vec3::new(4.0, 0.0, 0.0), 1e-4));
        call(&mut core, "sequence.end_preview", json!({})).unwrap();
        assert!(core.sequence_preview().is_none());
        // Every key was one undo step.
        let before = core.read_sequence(path).unwrap();
        core.undo().unwrap();
        let after = core.read_sequence(path).unwrap();
        assert_eq!(after.tracks.len(), before.tracks.len() - 1);
    }

    #[test]
    fn previews_play_the_sequences_sounds() {
        let (d, mut core) = core();
        // A 2 s silent 8 kHz WAV said at 1 s.
        let samples = 16000u32;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + samples * 2).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        for v in [16u32, 0x0001_0001, 8000, 16000, 0x0010_0002] {
            wav.extend_from_slice(&v.to_le_bytes());
        }
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(samples * 2).to_le_bytes());
        wav.resize(wav.len() + samples as usize * 2, 0);
        std::fs::write(d.path().join("line.wav"), wav).unwrap();
        let path = "talk.sequence";
        call(&mut core, "sequence.create", json!({"path": path})).unwrap();
        let seq = json!({"duration": 4.0, "tracks": [{"name": "Voice", "kind": {"Audio": {
            "sections": [{"start": 1.0, "clip": "line.wav", "volume": 1.0}]}}}]});
        call(
            &mut core,
            "sequence.set",
            json!({"path": path, "sequence": seq}),
        )
        .unwrap();
        let preview = |core: &mut EditorCore, time: f32, playing: bool| {
            call(
                core,
                "sequence.preview",
                json!({"path": path, "time": time, "playing": playing}),
            )
            .unwrap()["sounds"]
                .clone()
        };
        // The first look is not a scrub; moving the playhead plays a grain from it.
        assert_eq!(preview(&mut core, 1.2, false), json!([]));
        let s = preview(&mut core, 1.5, false);
        assert_eq!(s[0]["clip"], "line.wav");
        assert_eq!(s[0]["grain"], true);
        assert!(
            (s[0]["position"].as_f64().unwrap() - 0.5).abs() < 1e-3,
            "{s}"
        );
        // Playing joins the line part-way through.
        core.tick(0.2);
        let s = preview(&mut core, 1.75, true);
        let playing: Vec<&Value> = s
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["grain"] == false)
            .collect();
        assert_eq!(playing.len(), 1, "{s}");
        assert!(
            (playing[0]["position"].as_f64().unwrap() - 0.75).abs() < 1e-3,
            "{s}"
        );
        let bad = call(
            &mut core,
            "sequence.preview",
            json!({"path": path, "time": 1.0, "playing": 1}),
        );
        assert!(bad.is_err());
        call(&mut core, "sequence.end_preview", json!({})).unwrap();
        assert!(core.sequence_sounds().is_empty());
    }

    #[test]
    fn bad_requests_are_refused_with_reasons() {
        let (_d, mut core) = core();
        let path = "a.sequence";
        call(&mut core, "sequence.create", json!({"path": path})).unwrap();
        let err = |r: Result<Value, RpcError>| r.unwrap_err().message;
        assert!(err(call(&mut core, "sequence.create", json!({"path": path}))).contains("exists"));
        assert!(
            err(call(&mut core, "sequence.get", json!({"path": "a.txt"})))
                .contains("not a sequence path")
        );
        let unnamed = core
            .create_entity("", None, Some(Transform::default()))
            .unwrap();
        assert!(
            err(call(
                &mut core,
                "sequence.key_transform",
                json!({"path": path, "entity": unnamed.0, "time": 0.0}),
            ))
            .contains("name")
        );
        let e = core
            .create_entity("Thing", None, Some(Transform::default()))
            .unwrap();
        assert!(
            err(call(
                &mut core,
                "sequence.key_property",
                json!({"path": path, "entity": e.0, "component": "point_light", "field": "intensity", "time": 0.0}),
            ))
            .contains("point_light")
        );
        assert!(
            err(call(
                &mut core,
                "sequence.add_camera_cut",
                json!({"path": path, "camera": e.0, "time": 0.0}),
            ))
            .contains("Camera")
        );
        assert!(
            err(call(
                &mut core,
                "sequence.set",
                json!({"path": path, "sequence": {"duration": -1.0}}),
            ))
            .contains("duration")
        );
        assert!(
            err(call(
                &mut core,
                "sequence.control",
                json!({"entity": e.0, "action": "play"}),
            ))
            .contains("play mode")
        );
        assert!(
            err(call(
                &mut core,
                "sequence.control",
                json!({"entity": e.0, "action": "dance"}),
            ))
            .contains("unknown action")
        );
        // An empty folder would put the frames in the project's root.
        assert!(
            err(call(
                &mut core,
                "sequence.render",
                json!({"path": path, "out": " "}),
            ))
            .contains("folder")
        );
        assert!(
            err(call(
                &mut core,
                "sequence.render",
                json!({"path": path, "out": "renders/a", "fps": 0}),
            ))
            .contains("frame rate")
        );
    }
}
