//! End-to-end: an automated client builds and plays a tiny game through the
//! JSON-RPC server, exactly as an AI agent would.

use std::time::Duration;

use ember_editor::core::EditorCore;
use ember_editor::host::{
    HeadlessCapture, pump_requests, remove_session, session_file, start_server,
};
use ember_editor::rpc::methods::FrameCapture;
use ember_editor::rpc::{RpcClient, SessionInfo, codes};
use serde_json::{Value, json};

/// Runs `client` on a thread while this thread serves requests for `core`
/// (without a GPU: `render.screenshot` fails; see [`serve_with_gpu`]).
fn serve<T: Send + 'static>(
    core: &mut EditorCore,
    client: impl FnOnce(SessionInfo) -> T + Send + 'static,
) -> T {
    serve_inner(core, false, client)
}

/// [`serve`] with a headless GPU renderer (a device of its own) for
/// screenshots; the other tests need none. Devices created and destroyed by
/// parallel tests used to deadlock inside the NVIDIA driver; `GpuContext`
/// now serialises creation and teardown process-wide.
fn serve_with_gpu<T: Send + 'static>(
    core: &mut EditorCore,
    client: impl FnOnce(SessionInfo) -> T + Send + 'static,
) -> T {
    serve_inner(core, true, client)
}

fn serve_inner<T: Send + 'static>(
    core: &mut EditorCore,
    gpu: bool,
    client: impl FnOnce(SessionInfo) -> T + Send + 'static,
) -> T {
    let server = start_server(&core.project_dir, 0, true).unwrap();
    let info: SessionInfo =
        serde_json::from_str(&std::fs::read_to_string(session_file(&core.project_dir)).unwrap())
            .unwrap();
    assert_eq!(info.port, server.addr().port());
    let mut capture = if gpu {
        HeadlessCapture::new().ok()
    } else {
        None
    };
    let handle = std::thread::spawn(move || client(info));
    while !handle.is_finished() {
        pump_requests(
            core,
            &server,
            capture.as_mut().map(|c| c as &mut dyn FrameCapture),
        );
        // Like the headless editor's loop: lighting bakes advance between requests.
        if let Some(c) = capture.as_mut() {
            c.drive_bake(core, ember_editor::lighting_bake::HEADLESS_STEP_BUDGET);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    pump_requests(core, &server, None);
    remove_session(&core.project_dir);
    handle.join().unwrap()
}

fn call(c: &mut RpcClient, method: &str, params: Value) -> Value {
    match c.call(method, params.clone()).unwrap() {
        Ok(v) => v,
        Err(e) => panic!("{method}({params}) failed: {e:?}"),
    }
}

#[test]
fn agent_imports_and_animates_a_rigged_model() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    let glb = ember_runtime::renderer::samples::rigged_arm_glb().unwrap();
    let b64 = ember_runtime::renderer::glb::encode_base64(&glb);
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));
        call(
            &mut c,
            "asset.write",
            json!({"path": "assets/models/arm.glb", "base64": b64}),
        );
        let root = call(
            &mut c,
            "model.import",
            json!({"path": "assets/models/arm.glb", "position": [0.0, 0.0, -2.0]}),
        )["id"]
            .as_u64()
            .unwrap();
        let clips = call(&mut c, "animation.clips", json!({"id": root}));
        assert_eq!(clips["clips"].as_array().unwrap().len(), 3);
        // Event markers and autoplay are plain component edits.
        call(
            &mut c,
            "component.patch",
            json!({"id": root, "component": "animator", "value": {
                "autoplay": "wave",
                "events": [{"clip": "wave", "name": "peak", "time": 1.0}],
            }}),
        );
        let clips = call(&mut c, "animation.clips", json!({"id": root}));
        assert_eq!(clips["clips"][0]["events"][0]["name"], "peak");
        // Edit-mode preview, undone.
        let r = call(
            &mut c,
            "animation.preview",
            json!({"id": root, "clip": "wave", "time": 1.0}),
        );
        assert_eq!(r["playing"], false);
        assert!(
            call(&mut c, "history.undo", json!({}))["undone"]
                .as_str()
                .unwrap()
                .starts_with("Preview wave")
        );
        // Errors are reported as RPC errors.
        let err = c
            .call("animation.preview", json!({"id": root, "clip": "nope"}))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, codes::INVALID_PARAMS);
        assert!(
            err.message.contains("available: wave, bend, walk"),
            "{err:?}"
        );
        let err = c
            .call("animation.preview", json!({"id": root, "time": "soon"}))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, codes::INVALID_PARAMS);
        let err = c
            .call("animation.state", json!({"id": root}))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, codes::APP_ERROR, "not playing yet");

        // Play mode: autoplay runs, play.step advances deterministically.
        call(&mut c, "play.start", json!({}));
        call(&mut c, "play.step", json!({"frames": 30}));
        let state = call(&mut c, "animation.state", json!({"id": root}));
        assert_eq!(state["playing"], true);
        let clip = &state["layers"][0]["clips"][0];
        assert_eq!(clip["clip"], "wave");
        assert!((clip["time"].as_f64().unwrap() - 0.5).abs() < 1e-3);
        call(
            &mut c,
            "animation.preview",
            json!({"id": root, "clip": "walk", "time": 0.25}),
        );
        let state = call(&mut c, "animation.state", json!({"id": root}));
        assert_eq!(state["layers"][0]["clips"][0]["clip"], "walk");
        call(&mut c, "play.stop", json!({}));
    });
}

#[test]
fn agent_builds_an_animation_graph_and_drives_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    let glb = ember_runtime::renderer::samples::rigged_arm_glb().unwrap();
    let b64 = ember_runtime::renderer::glb::encode_base64(&glb);
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));
        call(
            &mut c,
            "asset.write",
            json!({"path": "models/arm.glb", "base64": b64}),
        );
        let root = call(&mut c, "model.import", json!({"path": "models/arm.glb"}))["id"]
            .as_u64()
            .unwrap();
        let clips = call(
            &mut c,
            "animgraph.clips",
            json!({"model": "models/arm.glb"}),
        );
        assert_eq!(clips["clips"][1]["name"], "bend");
        // The arm has a walk but no run: one state per clip, the first is the entry.
        let created = call(
            &mut c,
            "animgraph.create",
            json!({"path": "anim/arm.animgraph.ron", "model": "models/arm.glb"}),
        );
        let mut graph = created["graph"].clone();
        assert_eq!(graph["layers"][0]["states"].as_array().unwrap().len(), 3);
        // Add a trigger and an any-state transition into "bend", written whole.
        graph["parameters"] = json!([{"name": "bow", "kind": "Trigger", "default": 0.0}]);
        graph["layers"][0]["entry"] = json!("wave");
        graph["layers"][0]["transitions"] = json!([
            {"from": "Any State", "to": "bend", "duration": 0.1,
             "conditions": [{"parameter": "bow", "op": "IsTrue", "value": 0.0}]}
        ]);
        let w = call(
            &mut c,
            "animgraph.set",
            json!({"path": "anim/arm.animgraph.ron", "graph": graph, "label": "Add bow"}),
        );
        assert_eq!(w["changed"], true);
        assert_eq!(w["issues"].as_array().unwrap().len(), 0, "{w}");
        // Problems come back; typos in field names are refused.
        let mut broken = graph.clone();
        broken["layers"][0]["transitions"][0]["to"] = json!("fly");
        let w = call(
            &mut c,
            "animgraph.set",
            json!({"path": "anim/broken.animgraph.ron", "graph": broken}),
        );
        assert!(
            w["issues"][0]["message"]
                .as_str()
                .unwrap()
                .contains("\"fly\"")
        );
        let mut typo = graph.clone();
        typo["layers"][0]["statez"] = json!([]);
        let err = c
            .call(
                "animgraph.set",
                json!({"path": "anim/t.animgraph.ron", "graph": typo}),
            )
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, codes::INVALID_PARAMS);
        let checked = call(
            &mut c,
            "animgraph.check",
            json!({"path": "anim/arm.animgraph.ron"}),
        );
        assert_eq!(checked["issues"], json!([]));

        call(
            &mut c,
            "animgraph.assign",
            json!({"id": root, "path": "anim/arm.animgraph.ron"}),
        );
        let users = call(
            &mut c,
            "animgraph.users",
            json!({"path": "anim/arm.animgraph.ron"}),
        );
        assert_eq!(users["ids"], json!([root]));
        let err = c
            .call("animgraph.state", json!({"id": root}))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, codes::APP_ERROR, "not playing yet");

        // The preview runs the graph without play mode: fire the trigger and the arm bows.
        let pv = call(
            &mut c,
            "animgraph.preview",
            json!({"path": "anim/arm.animgraph.ron", "step": 0.1}),
        );
        assert_eq!(pv["model"], "models/arm.glb");
        assert_eq!(pv["state"]["layers"][0]["state"], "wave");
        let pv = call(
            &mut c,
            "animgraph.preview",
            json!({"path": "anim/arm.animgraph.ron", "parameters": {"bow": true}, "step": 0.5}),
        );
        assert_eq!(pv["state"]["layers"][0]["state"], "bend", "{pv}");
        let pv = call(
            &mut c,
            "animgraph.preview",
            json!({"path": "anim/arm.animgraph.ron", "motion": "bend", "seek": 0.25}),
        );
        assert_eq!(pv["playing"], false);
        assert_eq!(pv["motion"], json!({"kind": "clip", "clip": "bend"}));
        let closed = call(
            &mut c,
            "animgraph.preview",
            json!({"path": "anim/arm.animgraph.ron", "close": true}),
        );
        assert_eq!(closed["closed"], true);

        call(&mut c, "play.start", json!({}));
        call(&mut c, "play.step", json!({"frames": 5}));
        let s = call(&mut c, "animgraph.state", json!({"id": root}));
        assert_eq!(s["layers"][0]["state"], "wave");
        let s = call(
            &mut c,
            "animgraph.set_parameter",
            json!({"id": root, "name": "bow", "value": true}),
        );
        assert_eq!(s["parameters"][0]["value"], 1.0);
        call(&mut c, "play.step", json!({"frames": 2}));
        let s = call(&mut c, "animgraph.state", json!({"id": root}));
        assert_eq!(s["layers"][0]["state"], "bend");
        assert_eq!(s["layers"][0]["transition"]["to"], "bend");
        assert_eq!(s["parameters"][0]["value"], 0.0, "the trigger was consumed");
        let err = c
            .call(
                "animgraph.set_parameter",
                json!({"id": root, "name": "nope", "value": 1}),
            )
            .unwrap()
            .unwrap_err();
        assert!(err.message.contains("bow"), "{err:?}");
        call(&mut c, "play.stop", json!({}));
    });
}

#[test]
fn agent_builds_and_plays_a_game() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    let project = dir.path().to_path_buf();

    let screenshot_ok = serve_with_gpu(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        // Unauthenticated calls are rejected.
        assert_eq!(
            c.call("editor.info", json!({})).unwrap().unwrap_err().code,
            codes::UNAUTHORIZED
        );
        call(&mut c, "session.auth", json!({"token": info.token}));

        let methods = call(&mut c, "rpc.methods", json!({}));
        assert!(methods.as_array().unwrap().len() > 40);
        let info = call(&mut c, "editor.info", json!({}));
        assert_eq!(info["playing"], false);

        // Build: a paddle that moves right while the Right key is held.
        let paddle = call(
            &mut c,
            "entity.create",
            json!({
                "name": "Paddle",
                "components": {
                    "transform": {"translation": [0.0, 1.0, 0.0], "scale": [3.0, 0.3, 0.5]},
                    "mesh_renderer": {"mesh": {"Primitive": "Cube"}, "material": {"base_color": [0.2, 0.6, 1.0, 1.0]}},
                    "tags": ["paddle"],
                }
            }),
        )["id"]
            .as_u64()
            .unwrap();
        let bad = c
            .call("script.write", json!({"path": "scripts/paddle.spk", "source": "fn on_update(dt: float) { nope() }"}))
            .unwrap()
            .unwrap_err();
        assert!(bad.data.unwrap()["diagnostics"][0]["line"].as_u64() == Some(1));
        call(
            &mut c,
            "script.write",
            json!({
                "path": "scripts/paddle.spk",
                "source": "export var speed: float = 6.0\nexport var moved: float = 0.0\nfn on_update(dt: float) {\n    let dx = input.axis(\"Left\", \"Right\") * speed * dt\n    self.position.x += dx\n    moved += dx\n}\n"
            }),
        );
        call(
            &mut c,
            "component.set",
            json!({"id": paddle, "component": "script", "value": {"path": "scripts/paddle.spk"}}),
        );
        assert_eq!(call(&mut c, "script.check", json!({}))["ok"], true);
        // A misspelt name: the error says what was probably meant, which
        // columns to replace and with what.
        let typo = call(
            &mut c,
            "script.check",
            json!({"source": "fn on_start() {\n    self.positon.x = 1.0\n}\n"}),
        );
        assert_eq!(typo["ok"], false);
        let d = &typo["diagnostics"][0];
        assert_eq!(d["severity"], "error");
        assert_eq!(
            (d["line"].as_u64(), d["col"].as_u64(), d["end_col"].as_u64()),
            (Some(2), Some(10), Some(17))
        );
        assert_eq!(d["suggestion"], "position");
        assert_eq!(d["help"][0], "did you mean `position`?");
        // A misspelt hook compiles but is never called: a warning.
        let hook = call(
            &mut c,
            "script.check",
            json!({"source": "fn on_updte(dt: float) { }\n"}),
        );
        assert_eq!(hook["ok"], true);
        assert_eq!(hook["diagnostics"][0]["severity"], "warning");
        assert_eq!(hook["diagnostics"][0]["suggestion"], "on_update");
        // A misspelt field of another script, read by name: a warning with
        // the field the project's scripts do export.
        let field = call(
            &mut c,
            "script.check",
            json!({"source": "fn speed_of(other: entity) -> float {\n    return other.get_float(\"sped\")\n}\n"}),
        );
        assert_eq!(field["ok"], true);
        let d = &field["diagnostics"][0];
        assert_eq!(d["severity"], "warning", "{field}");
        assert_eq!(d["line"], 2);
        assert_eq!(d["suggestion"], "\"speed\"");
        let listed = call(&mut c, "entity.list", json!({"tag": "paddle"}));
        assert_eq!(listed.as_array().unwrap().len(), 1);
        assert_eq!(
            call(&mut c, "entity.find", json!({"name": "Paddle"})),
            json!([paddle])
        );
        call(&mut c, "scene.save", json!({}));

        // Play: hold Right for half a second.
        call(&mut c, "play.start", json!({}));
        call(&mut c, "input.key", json!({"key": "Right", "down": true}));
        let state = call(&mut c, "play.step", json!({"frames": 30}));
        assert_eq!(state["frame"], 30);
        call(&mut c, "input.key", json!({"key": "Right", "down": false}));
        call(&mut c, "play.step", json!({"frames": 5}));
        let e = call(&mut c, "entity.get", json!({"id": paddle}));
        let x = e["transform"]["translation"][0].as_f64().unwrap();
        assert!((x - 3.0).abs() < 0.05, "moved 6 m/s for 0.5 s: x = {x}");
        let fields = call(&mut c, "script.fields", json!({"id": paddle}));
        assert!((fields["moved"].as_f64().unwrap() - 3.0).abs() < 0.05);
        // Every variable of the running script, with what it is.
        let vars = call(&mut c, "script.variables", json!({"id": paddle}));
        let names: Vec<&str> = vars
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["speed", "moved"]);
        assert_eq!(vars[0]["type"], "float");
        assert_eq!(vars[0]["exported"], true);
        assert_eq!(vars[1]["mutable"], true);
        assert!((vars[1]["value"].as_f64().unwrap() - 3.0).abs() < 0.05);

        // Live fields can be set to stage a situation (typed by the field).
        call(
            &mut c,
            "script.set_field",
            json!({"id": paddle, "name": "speed", "value": 2}),
        );
        call(&mut c, "input.key", json!({"key": "Right", "down": true}));
        call(&mut c, "play.step", json!({"frames": 30}));
        call(&mut c, "input.key", json!({"key": "Right", "down": false}));
        let fields = call(&mut c, "script.fields", json!({"id": paddle}));
        assert_eq!(fields["speed"], 2.0);
        assert!((fields["moved"].as_f64().unwrap() - 4.0).abs() < 0.05);
        call(
            &mut c,
            "script.set_field",
            json!({"id": paddle, "name": "moved", "value": 3.0}),
        );
        for bad in [
            json!({"id": paddle, "name": "speed", "value": "fast"}),
            json!({"id": paddle, "name": "nope", "value": 1}),
        ] {
            let err = c.call("script.set_field", bad).unwrap().unwrap_err();
            assert_eq!(err.code, -32602, "{}", err.message);
        }

        // Relative mouse motion (mouse-look) and the wheel reach scripts.
        call(
            &mut c,
            "script.write",
            json!({
                "path": "scripts/look.spk",
                "source": "export var look: vec2 = vec2(0, 0)\nexport var wheel: float = 0.0\nfn on_update(dt: float) {\n    look += input.mouse_delta()\n    wheel += input.scroll().y\n}\n"
            }),
        );
        let looker = call(
            &mut c,
            "entity.create",
            json!({"name": "Looker", "components": {"script": {"path": "scripts/look.spk"}}}),
        )["id"]
            .as_u64()
            .unwrap();
        call(&mut c, "play.step", json!({"frames": 1}));
        call(&mut c, "input.mouse_motion", json!({"dx": 12.5, "dy": -3}));
        call(&mut c, "input.scroll", json!({"y": -1}));
        call(&mut c, "play.step", json!({"frames": 1}));
        call(&mut c, "play.step", json!({"frames": 1}));
        let fields = call(&mut c, "script.fields", json!({"id": looker}));
        assert_eq!(fields["look"], json!([12.5, -3.0]), "delta counted once");
        assert_eq!(fields["wheel"], -1.0);
        let err = c
            .call("input.mouse_motion", json!({"dx": 1}))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, -32602);

        // Hot reload while playing keeps the state.
        call(
            &mut c,
            "script.write",
            json!({"path": "scripts/paddle.spk", "source": "export var speed: float = 6.0\nexport var moved: float = 0.0\nfn on_update(dt: float) { self.position.y = 5.0 }\n"}),
        );
        call(&mut c, "play.step", json!({"frames": 1}));
        let e = call(&mut c, "entity.get", json!({"id": paddle}));
        assert_eq!(e["transform"]["translation"][1], 5.0);
        assert!((e["script_fields"]["moved"].as_f64().unwrap() - 3.0).abs() < 0.05);

        let shot = c
            .call(
                "render.screenshot",
                json!({"path": "shots/play.png", "width": 320, "height": 180}),
            )
            .unwrap();
        let screenshot_ok = shot.is_ok();
        if let Ok(v) = &shot {
            assert!(std::path::Path::new(v["path"].as_str().unwrap()).is_file());
            // What that frame cost.
            let stats = call(&mut c, "render.stats", json!({}));
            assert!(stats["draw_calls"].as_u64().unwrap() > 0, "{stats}");
            assert!(stats["triangles"].as_u64().unwrap() > 0, "{stats}");
            assert!(stats["gpu_passes"].is_null() || stats["gpu_passes"].is_array());
            assert!(
                stats["gpu_draws"].is_null(),
                "draws only when asked: {stats}"
            );
            // Per-draw timings start with the request; later frames report them
            // (where the GPU times inside passes).
            call(&mut c, "render.stats", json!({"draws": true}));
            for _ in 0..2 {
                call(
                    &mut c,
                    "render.screenshot",
                    json!({"path": "shots/draws.png", "width": 64, "height": 64}),
                );
            }
            let stats = call(&mut c, "render.stats", json!({"draws": true}));
            if let Some(draws) = stats["gpu_draws"].as_array() {
                assert!(!draws.is_empty(), "{stats}");
                assert!(draws.len() <= 32);
                let ms: Vec<f64> = draws.iter().map(|d| d["ms"].as_f64().unwrap()).collect();
                assert!(
                    ms.windows(2).all(|w| w[0] >= w[1]),
                    "costliest first: {stats}"
                );
                assert!(draws.iter().all(|d| d["mesh"].is_string()
                    && d["instances"].as_u64().unwrap() >= 1
                    && d["transparent"].is_boolean()));
            }
            // The exposure meter reads the view like a light meter.
            let meter = call(&mut c, "render.exposure_meter", json!({"camera": "editor"}));
            let scene = meter["scene_ev100"].as_f64().unwrap();
            let camera = meter["camera_ev100"].as_f64().unwrap();
            assert!(scene.is_finite() && (camera - 15.0).abs() < 1e-3, "{meter}");
            assert!((meter["stops_over"].as_f64().unwrap() - (scene - camera)).abs() < 1e-3);
            assert!(
                meter["target_ev100"].is_null(),
                "auto exposure is off: {meter}"
            );
            let shares: f64 = meter["histogram"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b["share"].as_f64().unwrap())
                .sum();
            assert!((shares - 1.0).abs() < 0.02, "{shares}");
            let bad = c
                .call("render.exposure_meter", json!({"camera": "drone"}))
                .unwrap();
            assert!(bad.is_err());
            // Every debug view renders through the headless host.
            let views = call(&mut c, "render.debug_views", json!({}));
            for view in views["views"].as_array().unwrap() {
                let shot = call(
                    &mut c,
                    "render.screenshot",
                    json!({"path": format!("shots/{}.png", view.as_str().unwrap()), "width": 96, "height": 64, "camera": "editor", "view": view}),
                );
                assert!(std::path::Path::new(shot["path"].as_str().unwrap()).is_file());
            }
        }

        call(&mut c, "play.stop", json!({}));
        let e = call(&mut c, "entity.get", json!({"id": paddle}));
        assert_eq!(
            e["transform"]["translation"][0], 0.0,
            "edit scene restored after play"
        );

        // Editing + undo.
        call(
            &mut c,
            "component.patch",
            json!({"id": paddle, "component": "transform", "value": {"translation": [9.0, 1.0, 0.0]}}),
        );
        assert_eq!(
            call(
                &mut c,
                "component.get",
                json!({"id": paddle, "component": "transform"})
            )["translation"][0],
            9.0
        );
        call(&mut c, "history.undo", json!({}));
        assert_eq!(
            call(
                &mut c,
                "component.get",
                json!({"id": paddle, "component": "transform"})
            )["translation"][0],
            0.0
        );

        // Prefabs.
        call(
            &mut c,
            "prefab.create",
            json!({"id": paddle, "path": "prefabs/paddle.prefab.ron"}),
        );
        let copy = call(
            &mut c,
            "prefab.instantiate",
            json!({"path": "prefabs/paddle.prefab.ron", "position": [0, 0, 5]}),
        )["id"]
            .as_u64()
            .unwrap();
        assert_ne!(copy, paddle);

        // Errors are structured.
        assert_eq!(
            c.call("nope.nope", json!({})).unwrap().unwrap_err().code,
            codes::METHOD_NOT_FOUND
        );
        assert_eq!(
            c.call("entity.get", json!({})).unwrap().unwrap_err().code,
            codes::INVALID_PARAMS
        );
        assert_eq!(
            c.call(
                "component.get",
                json!({"id": paddle, "component": "warp_drive"})
            )
            .unwrap()
            .unwrap_err()
            .code,
            codes::INVALID_PARAMS
        );
        assert_eq!(
            c.call("entity.get", json!({"id": 99999}))
                .unwrap()
                .unwrap_err()
                .code,
            codes::INVALID_PARAMS
        );

        let log = call(&mut c, "log.read", json!({"since": 0}));
        assert!(!log["entries"].as_array().unwrap().is_empty());
        assert!(
            call(&mut c, "script.api", json!({}))["markdown"]
                .as_str()
                .unwrap()
                .contains("world.spawn")
        );
        assert!(
            call(&mut c, "component.list", json!({}))
                .as_array()
                .unwrap()
                .len()
                >= 14
        );
        let files = call(&mut c, "project.files", json!({"prefix": "scripts/"}));
        assert_eq!(files, json!(["scripts/look.spk", "scripts/paddle.spk"]));
        call(
            &mut c,
            "asset.write",
            json!({"path": "data/level.txt", "text": "1 2 3"}),
        );
        assert_eq!(
            call(&mut c, "asset.read", json!({"path": "data/level.txt"}))["text"],
            "1 2 3"
        );
        call(
            &mut c,
            "asset.write",
            json!({"path": "data/bin.dat", "base64": "AAEC"}),
        );
        assert!(project.join("data/bin.dat").is_file());

        // With a GPU, an irradiance volume bakes over the host's frames.
        if screenshot_ok {
            let volume = call(
                &mut c,
                "entity.create",
                json!({"name": "Room GI", "components": {
                    "transform": {"translation": [0.0, 2.0, 0.0]},
                    "irradiance_volume": {"size": [6.0, 3.0, 6.0], "probe_counts": [3, 2, 3], "resolution": 8},
                }}),
            )["id"]
                .as_u64()
                .unwrap();
            let queued = call(&mut c, "lighting.bake", json!({}));
            assert_eq!(queued["queued"], json!([volume]));
            let mut status = queued;
            for _ in 0..10_000 {
                if !matches!(status["state"].as_str(), Some("queued" | "running")) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
                status = call(&mut c, "lighting.bake_status", json!({}));
            }
            assert_eq!(status["state"], "finished", "{status}");
            let path = format!("scenes/main.{volume}.irradiance");
            assert_eq!(status["path"], path.as_str());
            assert!(project.join(&path).is_file());
            let component = call(
                &mut c,
                "component.get",
                json!({"id": volume, "component": "irradiance_volume"}),
            );
            assert_eq!(component["data"], path.as_str());

            // Lightmaps bake on worker threads the host's renderer starts.
            let floor = call(
                &mut c,
                "entity.create",
                json!({"name": "Lit floor", "components": {
                    "transform": {"scale": [4.0, 1.0, 4.0]},
                    "mesh_renderer": {"mesh": {"Primitive": "Plane"}, "lightmap": {"enabled": true}},
                }}),
            )["id"]
                .as_u64()
                .unwrap();
            call(
                &mut c,
                "lighting.set_lightmap_settings",
                json!({"texels_per_meter": 2.0, "page_size": 64, "samples": 16, "bounces": 1}),
            );
            let queued = call(&mut c, "lighting.bake_lightmaps", json!({}));
            assert_eq!(queued["objects"], 1);
            let mut status = queued;
            for _ in 0..10_000 {
                if !matches!(status["state"].as_str(), Some("queued" | "running")) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
                status = call(&mut c, "lighting.lightmap_status", json!({}));
            }
            assert_eq!(status["state"], "finished", "{status}");
            assert_eq!(status["path"], "scenes/main.lightmap");
            assert!(project.join("scenes/main.lightmap").is_file());
            let report = call(&mut c, "lighting.lightmaps", json!({}));
            assert_eq!(report["path"], "scenes/main.lightmap");
            assert_eq!(report["meshes"], 1);
            assert_eq!(report["lightmapped"], json!([floor]));
            assert_eq!(report["stale"], json!([]));
            call(
                &mut c,
                "component.set",
                json!({"id": floor, "component": "transform", "value": {"translation": [0.0, 1.0, 0.0], "scale": [4.0, 1.0, 4.0]}}),
            );
            let report = call(&mut c, "lighting.lightmaps", json!({}));
            assert_eq!(report["stale"], json!([floor]), "moved since the bake");
        }
        screenshot_ok
    });
    // The scene on disk contains the paddle with its script.
    let text = std::fs::read_to_string(dir.path().join("scenes/main.scene.ron")).unwrap();
    assert!(text.contains("Paddle") && text.contains("scripts/paddle.spk"));
    if !screenshot_ok {
        eprintln!("note: no GPU adapter, screenshot path not exercised");
    }
}

#[test]
fn agent_organises_the_hierarchy_and_assets() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));
        let id = |v: &Value| v["id"].as_u64().unwrap();
        let group = id(&call(&mut c, "entity.create", json!({"name": "Group"})));
        let a = id(&call(&mut c, "entity.create", json!({"name": "A"})));
        let b = id(&call(&mut c, "entity.create", json!({"name": "B"})));

        // Multi-selection.
        let sel = call(&mut c, "selection.set", json!({"ids": [a, b]}));
        assert_eq!(sel["id"], json!(b));
        assert_eq!(sel["ids"], json!([a, b]));
        assert_eq!(
            call(&mut c, "selection.get", json!({}))["ids"],
            json!([a, b])
        );
        // Unknown ids are rejected and leave the selection alone.
        assert!(
            c.call("selection.set", json!({"ids": [a, 999_999]}))
                .unwrap()
                .is_err()
        );

        // Move both under the group, B first.
        call(
            &mut c,
            "entity.move",
            json!({"ids": [b, a], "parent": group, "index": 0}),
        );
        assert_eq!(
            call(&mut c, "entity.children", json!({"id": group}))["ids"],
            json!([b, a])
        );
        // Moving a parent into its own child is refused.
        assert!(
            c.call("entity.move", json!({"ids": [group], "parent": a}))
                .unwrap()
                .is_err()
        );

        // Rename, copy, paste, duplicate, delete.
        call(&mut c, "entity.rename", json!({"id": a, "name": "Alpha"}));
        assert_eq!(
            call(&mut c, "entity.get", json!({"id": a}))["name"],
            json!("Alpha")
        );
        let text = call(&mut c, "entity.copy", json!({"ids": [group]}))["text"]
            .as_str()
            .unwrap()
            .to_string();
        let pasted = call(&mut c, "entity.paste", json!({"text": text}))["ids"].clone();
        assert_eq!(pasted.as_array().unwrap().len(), 1);
        assert!(
            c.call("entity.paste", json!({"text": "garbage"}))
                .unwrap()
                .is_err()
        );
        let dups = call(&mut c, "entity.duplicate_many", json!({"ids": [a, b]}))["ids"].clone();
        assert_eq!(dups.as_array().unwrap().len(), 2);
        let removed = call(&mut c, "entity.delete_many", json!({"ids": dups}))["removed"].clone();
        assert_eq!(removed.as_array().unwrap().len(), 2);
        call(&mut c, "history.undo", json!({}));

        // Asset folders and renames update scene references.
        call(&mut c, "asset.mkdir", json!({"path": "scripts/ai"}));
        assert!(
            call(&mut c, "asset.dirs", json!({}))["dirs"]
                .as_array()
                .unwrap()
                .contains(&json!("scripts/ai"))
        );
        call(
            &mut c,
            "script.write",
            json!({"path": "scripts/mover.spk", "source": "fn on_start() {\n}\n"}),
        );
        call(
            &mut c,
            "component.set",
            json!({"id": a, "component": "script", "value": {"path": "scripts/mover.spk"}}),
        );
        let renamed = call(
            &mut c,
            "asset.rename",
            json!({"from": "scripts/mover.spk", "to": "scripts/ai/mover.spk"}),
        );
        assert_eq!(renamed["path"], json!("scripts/ai/mover.spk"));
        assert_eq!(
            call(
                &mut c,
                "component.get",
                json!({"id": a, "component": "script"})
            )["path"],
            json!("scripts/ai/mover.spk")
        );
        assert!(
            c.call(
                "asset.rename",
                json!({"from": "scripts/ai", "to": "scripts/ai/inner"})
            )
            .unwrap()
            .is_err()
        );
        assert!(
            c.call("asset.delete", json!({"path": "../outside"}))
                .unwrap()
                .is_err()
        );
        assert!(
            c.call("asset.mkdir", json!({"path": ".git/hooks"}))
                .unwrap()
                .is_err()
        );
        // The folder holds a script the scene still uses: deleting it needs
        // `force`, and the result lists the references now broken.
        let refused = c
            .call("asset.delete", json!({"path": "scripts/ai"}))
            .unwrap()
            .unwrap_err();
        assert!(refused.message.contains("force"), "{}", refused.message);
        assert!(
            refused.message.contains("still used in"),
            "{}",
            refused.message
        );
        let deleted = call(
            &mut c,
            "asset.delete",
            json!({"path": "scripts/ai", "force": true}),
        );
        assert_eq!(deleted["deleted"], json!("scripts/ai"));
        assert!(!deleted["usages"].as_array().unwrap().is_empty());
        assert!(
            !call(&mut c, "asset.dirs", json!({}))["dirs"]
                .as_array()
                .unwrap()
                .contains(&json!("scripts/ai"))
        );
        // The delete went to the project trash: undo brings the folder back.
        call(&mut c, "history.undo", json!({}));
        assert!(
            call(&mut c, "asset.dirs", json!({}))["dirs"]
                .as_array()
                .unwrap()
                .contains(&json!("scripts/ai"))
        );
        call(&mut c, "history.redo", json!({}));
        assert!(
            !call(&mut c, "asset.dirs", json!({}))["dirs"]
                .as_array()
                .unwrap()
                .contains(&json!("scripts/ai"))
        );
    });
}

#[test]
fn agent_builds_and_plays_a_ui_menu() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));
        let presets = call(&mut c, "ui.presets", json!({}));
        assert!(
            presets
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["label"] == "Button")
        );
        // A button without a canvas creates the canvas too.
        let button = call(&mut c, "ui.create", json!({"preset": "button"}))["id"]
            .as_u64()
            .unwrap();
        let canvas = call(&mut c, "entity.get", json!({"id": button}))["parent"]
            .as_u64()
            .unwrap();
        let canvas_info = call(&mut c, "entity.get", json!({"id": canvas}));
        assert!(canvas_info["ui_canvas"].is_object(), "{canvas_info}");
        let field = call(
            &mut c,
            "ui.create",
            json!({"preset": "text_field", "parent": canvas}),
        )["id"]
            .as_u64()
            .unwrap();
        // Move the field with a screen rect, and pin the button to the top-left corner.
        call(
            &mut c,
            "ui.set_rect",
            json!({"id": field, "rect": [800.0, 700.0, 320.0, 52.0], "width": 1920, "height": 1080}),
        );
        call(
            &mut c,
            "ui.anchor_preset",
            json!({"id": button, "preset": "top_left", "pivot": true, "snap": true, "width": 1920, "height": 1080}),
        );
        let layout = call(&mut c, "ui.layout", json!({"width": 1920, "height": 1080}));
        assert_eq!(layout["canvases"][0]["id"], canvas);
        let el = |layout: &Value, id: u64| {
            layout["elements"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["id"] == id)
                .cloned()
                .unwrap()
        };
        let rect = |layout: &Value, id: u64| -> Vec<f64> {
            el(layout, id)["rect"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_f64().unwrap())
                .collect()
        };
        let f = rect(&layout, field);
        assert!(
            (f[0] - 800.0).abs() < 0.01 && (f[1] - 700.0).abs() < 0.01,
            "{f:?}"
        );
        assert_eq!(rect(&layout, button)[..2], [0.0, 0.0]);
        assert_eq!(el(&layout, button)["anchor_min"], json!([0.0, 0.0]));
        // Half the resolution: the reference-scaled canvas halves every rect.
        let small = call(&mut c, "ui.layout", json!({"width": 960, "height": 540}));
        assert!((rect(&small, field)[0] - 400.0).abs() < 0.01);
        // Hit testing finds the button's label first, then the button.
        let hit = call(
            &mut c,
            "ui.hit",
            json!({"x": 20.0, "y": 20.0, "width": 1920, "height": 1080}),
        );
        assert_eq!(hit["chain"][1], button, "{hit}");
        let hit = call(
            &mut c,
            "ui.hit",
            json!({"x": 20.0, "y": 20.0, "width": 1920, "height": 1080, "interactive": true}),
        );
        assert_eq!(hit["id"], button, "labels do not receive hits");
        let miss = call(
            &mut c,
            "ui.hit",
            json!({"x": 1900.0, "y": 1000.0, "width": 1920, "height": 1080}),
        );
        assert!(miss["id"].is_null());
        // Bad requests are errors.
        assert!(
            c.call("ui.create", json!({"preset": "spaceship"}))
                .unwrap()
                .is_err()
        );
        assert!(
            c.call(
                "ui.anchor_preset",
                json!({"id": button, "preset": "middle_earth"})
            )
            .unwrap()
            .is_err()
        );
        assert!(
            c.call(
                "ui.set_rect",
                json!({"id": button, "rect": [0.0, 0.0, -1.0, 1.0]})
            )
            .unwrap()
            .is_err()
        );
        assert!(c.call("ui.layout", json!({"width": 0})).unwrap().is_err());
        // Undo restores the anchors.
        call(&mut c, "history.undo", json!({}));
        let rect_c = call(
            &mut c,
            "component.get",
            json!({"id": button, "component": "ui_rect"}),
        );
        assert_eq!(rect_c["anchor_min"], json!([0.5, 0.5]));

        // Play: click the field with simulated input and type into it.
        call(&mut c, "play.start", json!({}));
        call(&mut c, "play.step", json!({"frames": 2}));
        let state = call(&mut c, "ui.state", json!({}));
        assert!(state["focused"].is_null());
        // The game view defaults to 1280×720: scale the 1920×1080 position.
        let k = 1280.0 / 1920.0;
        let (fx, fy) = ((f[0] + 100.0) * k, (f[1] + 20.0) * k);
        call(&mut c, "input.mouse_move", json!({"x": fx, "y": fy}));
        call(&mut c, "play.step", json!({"frames": 1}));
        let state = call(&mut c, "ui.state", json!({}));
        assert_eq!(state["pointer_over_ui"], true, "{state}");
        call(
            &mut c,
            "input.mouse_button",
            json!({"button": 0, "down": true}),
        );
        call(&mut c, "play.step", json!({"frames": 1}));
        call(
            &mut c,
            "input.mouse_button",
            json!({"button": 0, "down": false}),
        );
        call(&mut c, "play.step", json!({"frames": 1}));
        let state = call(&mut c, "ui.state", json!({}));
        assert_eq!(state["focused"], field, "{state}");
        assert_eq!(state["keyboard_captured"], true);
        call(&mut c, "input.text", json!({"text": "hello"}));
        call(&mut c, "play.step", json!({"frames": 1}));
        let tf = call(
            &mut c,
            "component.get",
            json!({"id": field, "component": "ui_text_field"}),
        );
        assert_eq!(tf["text"], "hello");
        call(&mut c, "ui.focus", json!({"id": button}));
        call(&mut c, "play.step", json!({"frames": 1}));
        assert_eq!(call(&mut c, "ui.state", json!({}))["focused"], button);
        assert!(
            c.call("ui.focus", json!({"id": canvas})).unwrap().is_err(),
            "a canvas cannot be focused"
        );
        call(&mut c, "play.stop", json!({}));
        assert!(
            c.call("ui.state", json!({})).unwrap().is_err(),
            "needs play mode"
        );
        assert!(c.call("input.text", json!({"text": "x"})).unwrap().is_err());
    });
}

#[test]
fn agent_works_with_linked_prefabs() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    let project = dir.path().to_path_buf();
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));
        let id = |v: &Value| v["id"].as_u64().unwrap();
        let err = |c: &mut RpcClient, method: &str, params: Value| -> i64 {
            c.call(method, params).unwrap().unwrap_err().code
        };
        let tower = id(&call(
            &mut c,
            "entity.create",
            json!({"name": "Tower", "components": {"mesh_renderer": {}}}),
        ));
        let flag = id(&call(
            &mut c,
            "entity.create",
            json!({"name": "Flag", "parent": tower, "components": {"point_light": {"range": 2.0}}}),
        ));

        // Create: the tower becomes a linked instance of the new prefab.
        let path = call(
            &mut c,
            "prefab.create",
            json!({"id": tower, "path": "prefabs/tower.prefab.ron"}),
        )["path"]
            .as_str()
            .unwrap()
            .to_string();
        let info_root = call(&mut c, "prefab.info", json!({"id": tower}));
        assert_eq!(info_root["linked"], true);
        assert_eq!(info_root["is_root"], true);
        assert_eq!(info_root["path"], json!(path));
        assert_eq!(info_root["overrides"], 0);
        let info_flag = call(&mut c, "prefab.info", json!({"id": flag}));
        assert_eq!(info_flag["root"], json!(tower));
        assert_eq!(info_flag["key"], "2");
        assert_eq!(info_flag["children_locked"], false);
        // Editable Children off and on again (through a part), undoable.
        call(
            &mut c,
            "prefab.lock_children",
            json!({"id": flag, "locked": true}),
        );
        assert_eq!(
            call(&mut c, "prefab.info", json!({"id": tower}))["children_locked"],
            true
        );
        assert_eq!(
            call(&mut c, "prefab.info", json!({"id": tower}))["overrides"],
            0,
            "not an override"
        );
        call(&mut c, "history.undo", json!({}));
        assert_eq!(
            call(&mut c, "prefab.info", json!({"id": tower}))["children_locked"],
            false
        );
        assert_eq!(
            err(&mut c, "prefab.lock_children", json!({"id": flag})),
            codes::INVALID_PARAMS
        );
        assert_eq!(
            err(
                &mut c,
                "prefab.create",
                json!({"id": tower, "path": "prefabs/t.txt"})
            ),
            codes::INVALID_PARAMS
        );

        // A second, linked instance.
        let copy = id(&call(
            &mut c,
            "prefab.instantiate",
            json!({"path": path, "position": [6, 0, 0]}),
        ));
        let instances = call(&mut c, "prefab.instances", json!({"path": path}));
        assert_eq!(
            instances,
            json!([{"id": tower, "direct": true}, {"id": copy, "direct": true}])
        );

        // Override the flag's range on the tower; list it.
        call(
            &mut c,
            "component.patch",
            json!({"id": flag, "component": "point_light", "value": {"range": 9.0}}),
        );
        // The root's name is the instance's own (not an override); a
        // part's name is one.
        call(
            &mut c,
            "component.patch",
            json!({"id": tower, "component": "name", "value": "Tall Tower"}),
        );
        call(
            &mut c,
            "component.patch",
            json!({"id": flag, "component": "name", "value": "Banner"}),
        );
        let overrides = call(&mut c, "prefab.overrides", json!({"id": flag}));
        let list = overrides.as_array().unwrap();
        assert!(list.iter().any(|o| o["component"] == "point_light"
            && o["kind"] == "modified"
            && o["fields"] == json!(["range"])));
        assert!(
            list.iter()
                .any(|o| o["component"] == "name" && o["key"] == "2")
        );
        assert!(
            !list
                .iter()
                .any(|o| o["component"] == "name" && o["key"] != "2"),
            "{list:?}"
        );

        // Apply only the point light: the copy follows, the name does not.
        let applied = call(
            &mut c,
            "prefab.apply",
            json!({"id": tower, "key": "2", "component": "point_light"}),
        );
        assert_eq!(applied["applied"], 1);
        let copy_flag = call(&mut c, "entity.children", json!({"id": copy}))["ids"][0]
            .as_u64()
            .unwrap();
        let range = |c: &mut RpcClient, e: u64| {
            call(
                c,
                "component.get",
                json!({"id": e, "component": "point_light"}),
            )["range"]
                .as_f64()
                .unwrap()
        };
        assert_eq!(range(&mut c, copy_flag), 9.0);
        let prefab_text = std::fs::read_to_string(project.join(&path)).unwrap();
        assert!(prefab_text.contains("range: 9.0"), "{prefab_text}");
        // Undo restores the prefab file and the copy.
        call(&mut c, "history.undo", json!({}));
        assert_eq!(range(&mut c, copy_flag), 2.0);
        assert!(
            std::fs::read_to_string(project.join(&path))
                .unwrap()
                .contains("range: 2.0")
        );
        call(&mut c, "history.redo", json!({}));
        assert_eq!(range(&mut c, copy_flag), 9.0);

        // Revert the name override.
        let reverted = call(
            &mut c,
            "prefab.revert",
            json!({"id": tower, "key": "2", "component": "name"}),
        );
        assert_eq!(reverted["reverted"], 1);
        assert_eq!(
            call(&mut c, "entity.get", json!({"id": flag}))["name"],
            "Flag"
        );
        assert_eq!(
            call(&mut c, "entity.get", json!({"id": tower}))["name"],
            "Tall Tower",
            "the instance's own name stays"
        );
        assert_eq!(
            err(
                &mut c,
                "prefab.revert",
                json!({"id": tower, "component": "warp_drive"})
            ),
            codes::INVALID_PARAMS
        );
        // One field alone: the range goes back, the intensity stays.
        call(
            &mut c,
            "component.patch",
            json!({"id": flag, "component": "point_light", "value": {"range": 5.0, "intensity": 3.0}}),
        );
        let reverted = call(
            &mut c,
            "prefab.revert",
            json!({"id": flag, "component": "point_light", "field": "range"}),
        );
        assert_eq!(reverted["reverted"], 1);
        let light = call(
            &mut c,
            "component.get",
            json!({"id": flag, "component": "point_light"}),
        );
        assert_eq!(light["range"], json!(9.0));
        assert_eq!(light["intensity"], json!(3.0));
        assert_eq!(
            err(
                &mut c,
                "prefab.revert",
                json!({"id": flag, "field": "range"})
            ),
            codes::INVALID_PARAMS,
            "a field needs its component"
        );
        call(
            &mut c,
            "prefab.revert",
            json!({"id": flag, "component": "point_light"}),
        );

        // Edit the prefab itself; saving updates both instances.
        let root = call(&mut c, "prefab.edit", json!({"path": path}))["root"]
            .as_u64()
            .unwrap();
        assert_eq!(
            call(&mut c, "editor.info", json!({}))["prefab_mode"],
            json!(path)
        );
        call(
            &mut c,
            "component.patch",
            json!({"id": root, "component": "tags", "value": ["tower"]}),
        );
        call(&mut c, "prefab.save", json!({}));
        call(&mut c, "prefab.close", json!({}));
        assert_eq!(
            call(&mut c, "editor.info", json!({}))["prefab_mode"],
            Value::Null
        );
        assert_eq!(
            call(&mut c, "entity.find", json!({"tag": "tower"})),
            json!([tower, copy])
        );
        assert!(c.call("prefab.save", json!({})).unwrap().is_err());

        // Writing the prefab file through the API propagates (undoably).
        let text = call(&mut c, "asset.read", json!({"path": path}))["text"]
            .as_str()
            .unwrap()
            .to_string();
        call(
            &mut c,
            "asset.write",
            json!({"path": path, "text": text.replace("\"Flag\"", "\"Banner\"")}),
        );
        assert_eq!(
            call(&mut c, "entity.get", json!({"id": copy_flag}))["name"],
            "Banner"
        );
        // An external edit is picked up by polling.
        std::fs::write(project.join(&path), text.replace("\"Flag\"", "\"Pennant\"")).unwrap();
        let f = std::fs::File::options()
            .write(true)
            .open(project.join(&path))
            .unwrap();
        f.set_modified(std::time::SystemTime::now() + Duration::from_secs(30))
            .unwrap();
        let changed = call(&mut c, "asset.poll", json!({}))["changed"].clone();
        assert_eq!(changed, json!([path]));
        assert_eq!(
            call(&mut c, "entity.get", json!({"id": copy_flag}))["name"],
            "Pennant"
        );

        // Save: the scene stores the instances compactly.
        call(&mut c, "scene.save", json!({}));
        let scene = std::fs::read_to_string(project.join("scenes/main.scene.ron")).unwrap();
        assert!(scene.contains("prefab_instance"));
        assert!(!scene.contains("Pennant"));

        // Unpack breaks the link; undo restores it.
        let nested = call(&mut c, "prefab.unpack", json!({"id": copy}));
        assert_eq!(nested["nested"], json!([]));
        assert_eq!(
            call(&mut c, "prefab.info", json!({"id": copy}))["linked"],
            false
        );
        call(&mut c, "history.undo", json!({}));
        assert_eq!(
            call(&mut c, "prefab.info", json!({"id": copy}))["linked"],
            true
        );
        assert_eq!(
            err(&mut c, "prefab.unpack", json!({"id": copy_flag})),
            codes::INVALID_PARAMS
        );
        assert_eq!(
            err(&mut c, "prefab.overrides", json!({"id": 999_999})),
            codes::INVALID_PARAMS
        );
        assert_eq!(
            err(
                &mut c,
                "prefab.edit",
                json!({"path": "prefabs/missing.prefab.ron"})
            ),
            codes::INVALID_PARAMS
        );
    });
}

/// An agent tests a gamepad-driven game headless: input actions from
/// `input.ron`, simulated pads and typed text, and the play-mode save store.
#[test]
fn agent_drives_gamepads_actions_text_and_saves() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    let project = dir.path().to_path_buf();

    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));
        call(
            &mut c,
            "asset.write",
            json!({"path": "input.ron", "text": "(actions: {\"jump\": (bindings: [Key(Space), Button(South)]), \"move\": (kind: Vector, bindings: [Stick(stick: Left, deadzone: 0.1)])})"}),
        );
        let cube = call(&mut c, "entity.find", json!({"name": "Cube"}))[0]
            .as_u64()
            .unwrap();
        call(
            &mut c,
            "script.write",
            json!({
                "path": "scripts/hero.spk",
                "source": "export var jumps: int = 0\nexport var mx: float = 0.0\nexport var name: str = \"\"\nfn on_update(dt: float) {\n    if input.action_pressed(\"jump\") {\n        jumps += 1\n        save.set_int(\"jumps\", jumps)\n        save.commit(\"auto\")\n    }\n    mx = input.action_vector(\"move\").x\n    name = input.edit_text(name, 12)\n}\n"
            }),
        );
        call(
            &mut c,
            "component.set",
            json!({"id": cube, "component": "script", "value": {"path": "scripts/hero.spk"}}),
        );

        // Gamepads need play mode.
        assert!(c.call("input.gamepad_connect", json!({})).unwrap().is_err());
        call(&mut c, "play.start", json!({}));
        assert_eq!(call(&mut c, "save.mode", json!({}))["mode"], "memory");
        let pad = call(&mut c, "input.gamepad_connect", json!({"name": "Bot Pad"}))["pad"]
            .as_u64()
            .unwrap();
        call(
            &mut c,
            "input.gamepad_button",
            json!({"pad": pad, "button": "A", "down": true}),
        );
        call(
            &mut c,
            "input.gamepad_axis",
            json!({"pad": pad, "axis": "LeftX", "value": 1.0}),
        );
        call(&mut c, "input.text", json!({"text": "Bob\u{8}x"}));
        call(&mut c, "play.step", json!({"frames": 2}));
        let action = call(&mut c, "input.action", json!({"name": "jump"}));
        assert_eq!(action["down"], true);
        assert_eq!(action["bindings"], json!(["key:Space", "button:South"]));
        assert!(
            c.call("input.action", json!({"name": "fly"}))
                .unwrap()
                .is_err()
        );
        let fields = call(&mut c, "script.fields", json!({"id": cube}));
        assert_eq!(fields["mx"], json!(1.0), "full stick deflection");
        // Unplug while held: one release, the action goes up.
        call(&mut c, "input.gamepad_disconnect", json!({"pad": pad}));
        call(&mut c, "play.step", json!({"frames": 1}));
        assert_eq!(
            call(&mut c, "input.action", json!({"name": "jump"}))["down"],
            false
        );
        let fields = call(&mut c, "script.fields", json!({"id": cube}));
        assert_eq!(fields["jumps"], json!(1));
        assert_eq!(fields["mx"], json!(0.0), "the stick left with the pad");
        assert_eq!(fields["name"], json!("Box"));

        // The save went to the in-memory store, not to disk.
        assert_eq!(
            call(&mut c, "save.list", json!({}))["slots"],
            json!(["auto"])
        );
        let read = call(&mut c, "save.read", json!({"slot": "auto"}));
        assert_eq!(read["values"]["jumps"], json!({"type": "int", "value": 1}));
        call(&mut c, "play.stop", json!({}));
        assert_eq!(
            call(&mut c, "save.list", json!({}))["slots"],
            json!(["auto"])
        );
        assert_eq!(call(&mut c, "save.clear", json!({}))["deleted"], json!(1));
        let hostile = format!("..{0}..{0}etc{0}passwd", '/');
        assert!(
            c.call("save.read", json!({"slot": hostile}))
                .unwrap()
                .is_err()
        );
        let methods = call(&mut c, "rpc.methods", json!({}));
        assert!(
            methods
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["name"] == "input.gamepad_axis")
        );
    });
    assert!(!project.join(".ember").join("saves").exists());
}

/// An agent sets up local co-op without touching files by hand: actions
/// through `input.set_action`, a save seeded with `save.write` before
/// playing, two pads joining as players, and a rebinding of the running
/// game.
#[test]
fn agent_edits_actions_seeds_saves_and_plays_local_coop() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    let project = dir.path().to_path_buf();

    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));
        call(
            &mut c,
            "input.set_action",
            json!({"name": "jump", "bindings": ["key:Space", "button:South"]}),
        );
        call(
            &mut c,
            "input.set_action",
            json!({"name": "join", "bindings": ["button:Start", "key:Enter"]}),
        );
        let actions = call(&mut c, "input.actions", json!({}));
        assert_eq!(actions["actions"]["join"]["bindings"][0], "button:Start");
        let cube = call(&mut c, "entity.find", json!({"name": "Cube"}))[0]
            .as_u64()
            .unwrap();
        call(
            &mut c,
            "script.write",
            json!({
                "path": "scripts/coop.spk",
                "source": "export var level: int = 0\nexport var visited: int = 0\nexport var jumps0: int = 0\nexport var jumps1: int = 0\nfn on_start() {\n    if save.load(\"slot1\") {\n        level = save.get_int(\"level\", 0)\n        visited = save.get_strs(\"visited\", []).len()\n    }\n    input.set_joining(2, \"join\")\n}\nfn on_update(dt: float) {\n    let ps = input.players()\n    if ps.contains(0) and input.player_action_pressed(0, \"jump\") { jumps0 += 1 }\n    if ps.contains(1) and input.player_action_pressed(1, \"jump\") { jumps1 += 1 }\n}\n"
            }),
        );
        call(
            &mut c,
            "component.set",
            json!({"id": cube, "component": "script", "value": {"path": "scripts/coop.spk"}}),
        );
        // A prepared save, in the form save.read returns.
        call(
            &mut c,
            "save.write",
            json!({"slot": "slot1", "values": {
                "level": {"type": "int", "value": 3},
                "visited": {"type": "list", "value": [
                    {"type": "str", "value": "forest"},
                    {"type": "str", "value": "cave"}
                ]}
            }}),
        );
        call(&mut c, "play.start", json!({}));
        call(&mut c, "play.step", json!({"frames": 1}));
        let fields = call(&mut c, "script.fields", json!({"id": cube}));
        assert_eq!(
            (fields["level"].clone(), fields["visited"].clone()),
            (json!(3), json!(2))
        );

        // Two pads join with Start; South then jumps for its own player only.
        let a = call(&mut c, "input.gamepad_connect", json!({}))["pad"].clone();
        let b = call(&mut c, "input.gamepad_connect", json!({}))["pad"].clone();
        for pad in [&b, &a] {
            call(
                &mut c,
                "input.gamepad_button",
                json!({"pad": pad, "button": "Start", "down": true}),
            );
            call(&mut c, "play.step", json!({"frames": 1}));
        }
        call(
            &mut c,
            "input.gamepad_button",
            json!({"pad": a, "button": "South", "down": true}),
        );
        call(&mut c, "play.step", json!({"frames": 1}));
        let fields = call(&mut c, "script.fields", json!({"id": cube}));
        assert_eq!(
            (fields["jumps0"].clone(), fields["jumps1"].clone()),
            (json!(0), json!(1))
        );
        assert_eq!(
            call(&mut c, "input.action", json!({"name": "jump", "player": 1}))["down"],
            true
        );
        assert_eq!(
            call(&mut c, "input.action", json!({"name": "jump", "player": 0}))["down"],
            false
        );

        // Rebind jump in the running game: South no longer jumps.
        call(
            &mut c,
            "input.rebind",
            json!({"name": "jump", "bindings": ["button:North"]}),
        );
        call(
            &mut c,
            "input.gamepad_button",
            json!({"pad": a, "button": "South", "down": false}),
        );
        call(&mut c, "play.step", json!({"frames": 1}));
        call(
            &mut c,
            "input.gamepad_button",
            json!({"pad": a, "button": "South", "down": true}),
        );
        call(&mut c, "play.step", json!({"frames": 1}));
        let fields = call(&mut c, "script.fields", json!({"id": cube}));
        assert_eq!(fields["jumps1"], json!(1));
        call(&mut c, "input.reset_bindings", json!({}));
        call(&mut c, "play.stop", json!({}));
        assert!(
            c.call("input.rebind", json!({"name": "jump", "bindings": []}))
                .unwrap()
                .is_err()
        );
        assert_eq!(
            call(&mut c, "save.delete", json!({"slot": "slot1"}))["deleted"],
            true
        );
    });
    let text = std::fs::read_to_string(project.join("input.ron")).unwrap();
    assert!(text.contains("\"join\""), "{text}");
}

#[test]
fn agent_bakes_a_navmesh_and_plays_navigating_agents() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));
        // Without a surface there is nothing to bake.
        assert_eq!(call(&mut c, "nav.info", json!({}))["loaded"], false);
        let err = c.call("nav.bake", json!({})).unwrap().unwrap_err();
        assert!(err.message.contains("nav_mesh_surface"), "{err:?}");
        // The starter scene has a 20 m floor and a cube at the origin; add a wall, a
        // surface and an agent.
        let wall = call(
            &mut c,
            "entity.create",
            json!({"name": "Wall", "components": {
                "transform": {"translation": [3.0, 1.0, -2.0]},
                "rigid_body": {"body_type": "Fixed"},
                "collider": {"shape": {"Box": {"half_extents": [0.25, 1.0, 6.0]}}},
            }}),
        )["id"]
            .as_u64()
            .unwrap();
        let surface = call(
            &mut c,
            "entity.create",
            json!({"name": "NavMesh", "components": {"nav_mesh_surface": {"cell_size": 0.15, "cell_height": 0.1}}}),
        )["id"]
            .as_u64()
            .unwrap();
        // Overrides are checked.
        let bad = c
            .call("nav.bake", json!({"settings": {"bogus": 1}}))
            .unwrap()
            .unwrap_err();
        assert_eq!(bad.code, codes::INVALID_PARAMS);
        let bad = c
            .call("nav.bake", json!({"settings": {"cell_size": -1.0}}))
            .unwrap()
            .unwrap_err();
        assert!(bad.message.contains("cell_size"), "{bad:?}");
        let report = call(&mut c, "nav.bake", json!({}));
        assert_eq!(report["path"], "navmesh/main.navmesh");
        assert!(report["polys"].as_u64().unwrap() > 0);
        assert!(report["tiles"].as_u64().unwrap() >= 1);
        assert!(report["bytes"].as_u64().unwrap() > 100);
        assert!(report["total_ms"].as_f64().unwrap() >= 0.0);
        let s = call(
            &mut c,
            "component.get",
            json!({"id": surface, "component": "nav_mesh_surface"}),
        );
        assert_eq!(
            s["baked_path"], "navmesh/main.navmesh",
            "the asset path is stored in the scene"
        );
        let info = call(&mut c, "nav.info", json!({}));
        assert_eq!(info["loaded"], true);
        assert_eq!(info["asset_exists"], true);
        assert_eq!(info["stale"], false);
        // A debug path around the wall, without play mode.
        let path = call(
            &mut c,
            "nav.path",
            json!({"from": [0.0, 0.0, -4.0], "to": [6.0, 0.0, -4.0]}),
        );
        assert_eq!(path["found"], true);
        assert_eq!(path["partial"], false);
        assert!(path["length"].as_f64().unwrap() > 8.0, "{path}");
        assert!(path["points"].as_array().unwrap().len() >= 3);
        let off = call(
            &mut c,
            "nav.path",
            json!({"from": [0.0, 0.0, -4.0], "to": [50.0, 0.0, 0.0]}),
        );
        assert_eq!(off["partial"], true);
        let debug = call(&mut c, "nav.debug", json!({"max_lines": 10}));
        assert!(debug["total_lines"].as_u64().unwrap() > 10);
        assert_eq!(debug["lines"].as_array().unwrap().len(), 10);
        assert_eq!(debug["lines"][0].as_array().unwrap().len(), 10);
        assert!(debug["total_triangles"].as_u64().unwrap() > 0);
        // Moving the wall makes the asset stale.
        call(
            &mut c,
            "component.patch",
            json!({"id": wall, "component": "transform", "value": {"translation": [3.5, 1.0, -2.0]}}),
        );
        assert_eq!(call(&mut c, "nav.info", json!({}))["stale"], true);
        call(&mut c, "nav.bake", json!({}));
        assert_eq!(call(&mut c, "nav.info", json!({}))["stale"], false);
        // A second navmesh for wide agents (agent type 1), baked on its own.
        let wide = call(
            &mut c,
            "entity.create",
            json!({"name": "NavMesh Wide", "components": {"nav_mesh_surface": {"agent_type": 1, "agent_radius": 1.0, "cell_size": 0.15, "cell_height": 0.1}}}),
        )["id"]
            .as_u64()
            .unwrap();
        let missing = c
            .call("nav.bake", json!({"agent_type": 5}))
            .unwrap()
            .unwrap_err();
        assert!(missing.message.contains("agent_type 5"), "{missing:?}");
        let bad = c
            .call("nav.bake", json!({"agent_type": -1}))
            .unwrap()
            .unwrap_err();
        assert_eq!(bad.code, codes::INVALID_PARAMS);
        let bad = c
            .call("nav.bake", json!({"settings": {"agent_type": 2}}))
            .unwrap()
            .unwrap_err();
        assert!(bad.message.contains("agent_type"), "{bad:?}");
        let info = call(&mut c, "nav.info", json!({"agent_type": 1}));
        assert_eq!(info["loaded"], false, "not baked yet: {info}");
        let report = call(&mut c, "nav.bake", json!({"agent_type": 1}));
        assert_eq!(report["agent_type"], 1);
        assert_eq!(report["surface"], wide);
        assert_eq!(report["path"], "navmesh/main.agent1.navmesh");
        assert_eq!(report["bakes"].as_array().unwrap().len(), 1);
        let info = call(&mut c, "nav.info", json!({}));
        assert_eq!(info["agent_type"], 0);
        let types = info["agent_types"].as_array().unwrap();
        assert_eq!(types.len(), 2, "{info}");
        assert_eq!(types[1]["agent_type"], 1);
        assert_eq!(types[1]["loaded"], true);
        assert_eq!(types[1]["stale"], false);
        let s = call(
            &mut c,
            "component.get",
            json!({"id": wide, "component": "nav_mesh_surface"}),
        );
        assert_eq!(s["baked_path"], "navmesh/main.agent1.navmesh");
        // The wide mesh keeps farther from the wall: its path around it is longer.
        let narrow = call(
            &mut c,
            "nav.path",
            json!({"from": [0.0, 0.0, -4.0], "to": [6.0, 0.0, -4.0]}),
        );
        let wide_path = call(
            &mut c,
            "nav.path",
            json!({"from": [0.0, 0.0, -4.0], "to": [6.0, 0.0, -4.0], "agent_type": 1}),
        );
        assert_eq!(wide_path["agent_type"], 1);
        assert_eq!(wide_path["found"], true);
        assert!(
            wide_path["length"].as_f64().unwrap() > narrow["length"].as_f64().unwrap(),
            "{wide_path} vs {narrow}"
        );
        let debug = call(
            &mut c,
            "nav.debug",
            json!({"agent_type": 1, "max_lines": 1}),
        );
        assert!(debug["total_triangles"].as_u64().unwrap() > 0);
        // Baking everything bakes both, default first.
        let all = call(&mut c, "nav.bake", json!({}));
        assert_eq!(all["agent_type"], 0);
        let bakes = all["bakes"].as_array().unwrap();
        assert_eq!(bakes.len(), 2);
        assert_eq!(bakes[1]["path"], "navmesh/main.agent1.navmesh");
        // An agent walks around the wall in play mode.
        call(
            &mut c,
            "script.write",
            json!({"path": "scripts/walker.spk", "source": "export var arrived: int = 0\nfn on_start() {\n    self.set_destination(vec3(7, 0, -4))\n}\nfn on_destination_reached() {\n    arrived += 1\n}\n"}),
        );
        let agent = call(
            &mut c,
            "entity.create",
            json!({"name": "Walker", "components": {
                "transform": {"translation": [0.0, 0.0, -4.0]},
                "nav_agent": {"speed": 4.0},
                "script": {"path": "scripts/walker.spk"},
            }}),
        )["id"]
            .as_u64()
            .unwrap();
        let checked = call(
            &mut c,
            "nav.path",
            json!({"from": [0.0, 0.0, -4.0], "to": [7.0, 0.0, -4.0], "agent": agent}),
        );
        assert_eq!(checked["found"], true);
        call(&mut c, "play.start", json!({}));
        call(&mut c, "play.step", json!({"frames": 360}));
        let fields = call(&mut c, "script.fields", json!({"id": agent}));
        assert_eq!(fields["arrived"], 1, "{fields}");
        let e = call(&mut c, "entity.get", json!({"id": agent}));
        let t = &e["world_transform"]["translation"];
        let (x, z) = (t[0].as_f64().unwrap(), t[2].as_f64().unwrap());
        assert!((x - 7.0).abs() < 0.5 && (z + 4.0).abs() < 0.5, "{t}");
        let info = call(&mut c, "nav.info", json!({}));
        assert_eq!(info["source"], "play");
        assert_eq!(info["agents"], 1);
        let live = call(
            &mut c,
            "nav.path",
            json!({"from": [0.0, 0.0, -4.0], "to": [6.0, 0.0, -4.0]}),
        );
        assert_eq!(live["found"], true);
        call(&mut c, "play.stop", json!({}));
        let cleared = call(&mut c, "nav.clear", json!({"agent_type": 1}));
        assert_eq!(cleared["path"], "navmesh/main.agent1.navmesh");
        assert_eq!(cleared["deleted"], true);
        let cleared = call(&mut c, "nav.clear", json!({}));
        assert_eq!(cleared["deleted"], true);
        assert_eq!(cleared["cleared"].as_array().unwrap().len(), 2);
        assert_eq!(cleared["cleared"][1]["deleted"], false, "already cleared");
        let info = call(&mut c, "nav.info", json!({}));
        assert_eq!(info["asset_exists"], false);
        assert_eq!(info["loaded"], false);
    });
}

#[test]
fn agent_blocks_out_a_level_with_snapping_and_arrays() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));
        let cube = |c: &mut RpcClient, name: &str, at: [f32; 3], scale: [f32; 3]| {
            call(
                c,
                "entity.create",
                json!({"name": name, "components": {
                    "transform": {"translation": at, "scale": scale},
                    "mesh_renderer": {"mesh": {"Primitive": "Cube"}},
                }}),
            )["id"]
                .as_u64()
                .unwrap()
        };
        let translation = |c: &mut RpcClient, id: u64| -> Vec<f64> {
            call(c, "entity.get", json!({"id": id}))["transform"]["translation"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_f64().unwrap())
                .collect()
        };
        let near = |a: &[f64], b: [f64; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-4);
        // Replace the starter scene's floor and cube with a 10 x 1 x 10
        // floor whose top is at y = 0.5, and a crate above it.
        for name in ["Floor", "Cube"] {
            let found = call(&mut c, "entity.find", json!({"name": name}));
            call(&mut c, "entity.delete", json!({"id": found[0]}));
        }
        let floor = cube(&mut c, "Floor", [0.0, 0.0, 0.0], [10.0, 1.0, 10.0]);
        let crate_ = cube(&mut c, "Crate", [3.0, 5.0, 0.0], [1.0, 1.0, 1.0]);

        // Raycasts see mesh triangles; excluding the floor falls to the ground.
        let hit = call(
            &mut c,
            "level.raycast",
            json!({"origin": [0.0, 10.0, 0.0], "direction": [0.0, -1.0, 0.0]}),
        )["hit"]
            .clone();
        assert_eq!(hit["entity"], floor);
        assert!((hit["point"][1].as_f64().unwrap() - 0.5).abs() < 1e-4);
        assert!((hit["normal"][1].as_f64().unwrap() - 1.0).abs() < 1e-4);
        let ground = call(
            &mut c,
            "level.raycast",
            json!({"origin": [0.0, 10.0, 0.0], "direction": [0.0, -1.0, 0.0], "exclude": [floor, crate_]}),
        )["hit"]
            .clone();
        assert_eq!(ground["entity"], Value::Null);
        let miss = call(
            &mut c,
            "level.raycast",
            json!({"origin": [0.0, 10.0, 0.0], "direction": [0.0, 1.0, 0.0]}),
        );
        assert_eq!(miss["hit"], Value::Null);
        let bad = c
            .call(
                "level.raycast",
                json!({"origin": [0.0, 1.0, 0.0], "direction": [0.0, 0.0, 0.0]}),
            )
            .unwrap()
            .unwrap_err();
        assert_eq!(bad.code, codes::INVALID_PARAMS);

        // Surface snapping rests the crate on the floor under the ray.
        call(
            &mut c,
            "level.place_on_surface",
            json!({"ids": [crate_], "origin": [2.0, 10.0, 0.0], "direction": [0.0, -1.0, 0.0]}),
        );
        assert!(near(&translation(&mut c, crate_), [2.0, 1.0, 0.0]));

        // Vertex snapping puts the crate's corner on the floor's corner.
        let corner = call(
            &mut c,
            "level.nearest_vertex",
            json!({"point": [4.9, 0.4, 4.9], "exclude": [crate_]}),
        )["vertex"]
            .clone();
        assert_eq!(corner, json!([5.0, 0.5, 5.0]));
        let snap = call(
            &mut c,
            "level.snap_vertex",
            json!({"ids": [crate_], "target": [5.0, 0.5, 5.0], "source": [2.5, 0.5, 0.5]}),
        );
        assert_eq!(snap["offset"], json!([2.5, 0.0, 4.5]));
        assert!(near(&translation(&mut c, crate_), [4.5, 1.0, 4.5]));
        let far = c
            .call(
                "level.snap_vertex",
                json!({"ids": [crate_], "target": [50.0, 0.0, 0.0]}),
            )
            .unwrap()
            .unwrap_err();
        assert_eq!(far.code, codes::INVALID_PARAMS);

        // An array of three crates is one undo step.
        let copies = call(
            &mut c,
            "entity.duplicate_array",
            json!({"ids": [crate_], "count": 3, "offset": [0.0, 0.0, -2.0]}),
        )["ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(copies.len(), 3);
        assert!(near(&translation(&mut c, copies[2]), [4.5, 1.0, -1.5]));
        let too_many = c
            .call(
                "entity.duplicate_array",
                json!({"ids": [crate_], "count": 100_000, "offset": [1.0, 0.0, 0.0]}),
            )
            .unwrap()
            .unwrap_err();
        assert_eq!(too_many.code, codes::INVALID_PARAMS);
        call(&mut c, "history.undo", json!({}));
        assert!(
            c.call("entity.get", json!({"id": copies[0]}))
                .unwrap()
                .is_err()
        );
        assert!(near(&translation(&mut c, crate_), [4.5, 1.0, 4.5]));

        // Parametric stairs, regenerated with new parameters and as a ramp.
        let stairs = call(
            &mut c,
            "level.blockout_create",
            json!({"position": [-3.0, 0.0, 0.0], "yaw_degrees": 90.0}),
        );
        assert_eq!(stairs["parts"].as_array().unwrap().len(), 8);
        let id = stairs["id"].as_u64().unwrap();
        let four = call(
            &mut c,
            "level.blockout_set",
            json!({"id": id, "blockout": {"shape": {"Stairs": {"steps": 4, "rise": 0.25, "run": 0.4, "width": 1.5}}}}),
        );
        assert_eq!(four["parts"].as_array().unwrap().len(), 4);
        assert_eq!(four["parts"][0], stairs["parts"][0], "parts are reused");
        // component.set regenerates too.
        call(
            &mut c,
            "component.set",
            json!({"id": id, "component": "blockout", "value": {"shape": {"Ramp": {"angle_degrees": 30.0, "length": 3.0, "width": 2.0, "thickness": 0.2}}}}),
        );
        let children = call(&mut c, "entity.get", json!({"id": id}))["children"].clone();
        assert_eq!(children.as_array().map(Vec::len), Some(1), "{children}");
        let invalid = c
            .call(
                "level.blockout_set",
                json!({"id": id, "blockout": {"shape": {"Stairs": {"height": 1.0, "length": 2.0, "width": 1.0, "steps": 999}}}}),
            )
            .unwrap()
            .unwrap_err();
        assert_eq!(invalid.code, codes::INVALID_PARAMS);
        call(&mut c, "history.undo", json!({}));
        let back = call(&mut c, "entity.get", json!({"id": id}));
        assert_eq!(back["blockout"]["shape"]["Stairs"]["steps"], 4);
        // An entity created with a blockout component gets its parts.
        let made = call(
            &mut c,
            "entity.create",
            json!({"name": "Steps", "components": {"blockout": {"shape": {"Stairs": {"steps": 3}}}}}),
        )["id"]
            .as_u64()
            .unwrap();
        let made = call(&mut c, "entity.get", json!({"id": made}));
        assert_eq!(made["children"].as_array().map(Vec::len), Some(3));
        // A wall with a window: wall either side, lintel and sill.
        let wall = call(
            &mut c,
            "level.blockout_create",
            json!({"blockout": {"shape": {"Wall": {"length": 5.0, "height": 3.0, "thickness": 0.25, "opening_width": 1.5, "opening_height": 1.2, "sill": 0.9, "offset": 1.0}}}, "position": [0.0, 0.0, -8.0]}),
        );
        assert_eq!(wall["parts"].as_array().unwrap().len(), 4);
        let blocked = c
            .call(
                "level.blockout_create",
                json!({"blockout": {"shape": {"Wall": {"length": 2.0, "height": 3.0, "thickness": 0.25, "opening_width": 1.5, "opening_height": 1.2, "sill": 0.9, "offset": 1.0}}}}),
            )
            .unwrap()
            .unwrap_err();
        assert_eq!(blocked.code, codes::INVALID_PARAMS, "the window sticks out");
    });
}

/// 0.05 s of 16-bit mono silence at 8 kHz.
fn tiny_wav() -> Vec<u8> {
    let data = 800u32;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    for v in [16u32, 1 | (1 << 16), 8000, 16000, 2 | (16 << 16)] {
        wav.extend_from_slice(&v.to_le_bytes());
    }
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data.to_le_bytes());
    wav.resize(wav.len() + data as usize, 0);
    wav
}

#[test]
fn agent_searches_finds_usages_and_groups() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    std::fs::create_dir_all(dir.path().join("audio")).unwrap();
    std::fs::write(dir.path().join("audio/blip.wav"), tiny_wav()).unwrap();
    // The same script error reported by three entities, plus one other.
    for id in [4, 9, 6] {
        core.log.error(
            "scripts/enemy.spk",
            format!("entity #{id}: division by zero"),
        );
    }
    core.log.warn("engine", "low memory");
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));
        let id = |v: &Value| v["id"].as_u64().unwrap();

        // Grouped log.
        let groups = call(&mut c, "log.groups", json!({}))["groups"].clone();
        let groups = groups.as_array().unwrap();
        let errors: Vec<&Value> = groups
            .iter()
            .filter(|g| g["source"] == json!("scripts/enemy.spk"))
            .collect();
        assert_eq!(errors.len(), 1, "{groups:?}");
        assert_eq!(errors[0]["level"], json!("error"));
        assert_eq!(errors[0]["message"], json!("division by zero"));
        assert_eq!(errors[0]["count"], json!(3));
        assert_eq!(errors[0]["entities"], json!([4, 6, 9]));
        assert!(groups.iter().any(|g| g["message"] == json!("low memory")));

        // Find in files and type-aware members.
        let src = "fn on_start() {\n    let hp = [1, 2]\n    print(hp.len())\n}\n";
        call(
            &mut c,
            "script.write",
            json!({"path": "scripts/hero.spk", "source": src}),
        );
        let found = call(&mut c, "script.find", json!({"query": "HP"}));
        assert_eq!(found["matches"].as_array().unwrap().len(), 2);
        assert_eq!(found["matches"][0]["line"], json!(2));
        assert_eq!(found["truncated"], json!(false));
        let exact = call(
            &mut c,
            "script.find",
            json!({"query": "HP", "case_sensitive": true}),
        );
        assert!(exact["matches"].as_array().unwrap().is_empty());
        assert!(
            c.call("script.find", json!({"query": "x", "whole_word": "yes"}))
                .unwrap()
                .is_err()
        );
        // A limit of 0 is an error, not "one result".
        assert!(
            c.call("script.find", json!({"query": "hp", "limit": 0}))
                .unwrap()
                .is_err()
        );
        let one = call(&mut c, "script.find", json!({"query": "hp", "limit": 1}));
        assert_eq!(one["matches"].as_array().unwrap().len(), 1);
        assert_eq!(one["truncated"], json!(true));
        let offset = src.find("hp.len").unwrap() + 3;
        let members = call(
            &mut c,
            "script.members",
            json!({"path": "scripts/hero.spk", "offset": offset}),
        );
        assert_eq!(members["known"], json!(true));
        assert_eq!(members["receiver"], json!("[int]"));
        let names: Vec<&str> = members["members"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["name"].as_str().unwrap())
            .collect();
        assert!(
            names.contains(&"len") && names.contains(&"push"),
            "{names:?}"
        );
        let unknown = call(
            &mut c,
            "script.members",
            json!({"path": "scripts/hero.spk", "offset": 2}),
        );
        assert_eq!(unknown["known"], json!(false));
        assert!(
            c.call("script.members", json!({"path": "../x.spk", "offset": 1}))
                .unwrap()
                .is_err()
        );

        // Code navigation: what a name is, its references, renaming it.
        let hp_at = src.find("hp.len").unwrap();
        let sym = call(
            &mut c,
            "script.symbol",
            json!({"path": "scripts/hero.spk", "line": 3, "col": 12}),
        );
        assert_eq!(sym["found"], json!(true));
        assert_eq!(sym["symbol"]["kind"], json!("local variable"));
        assert_eq!(sym["symbol"]["detail"], json!("let hp: [int]"));
        assert_eq!(sym["symbol"]["definition"]["line"], json!(2));
        let refs = call(
            &mut c,
            "script.references",
            json!({"path": "scripts/hero.spk", "offset": hp_at}),
        );
        assert_eq!(refs["references"].as_array().unwrap().len(), 2);
        let preview = call(
            &mut c,
            "script.rename",
            json!({"path": "scripts/hero.spk", "offset": hp_at, "new_name": "health", "preview": true}),
        );
        assert_eq!(preview["count"], json!(2));
        assert_eq!(preview["files"][0]["lines"], json!([2, 3]));
        assert!(
            c.call(
                "script.rename",
                json!({"path": "scripts/hero.spk", "offset": hp_at, "new_name": "fn"})
            )
            .unwrap()
            .is_err()
        );
        let done = call(
            &mut c,
            "script.rename",
            json!({"path": "scripts/hero.spk", "offset": hp_at, "new_name": "health"}),
        );
        assert_eq!(done["files"], json!(["scripts/hero.spk"]));
        let renamed = call(&mut c, "script.read", json!({"path": "scripts/hero.spk"}));
        assert!(
            renamed["source"]
                .as_str()
                .unwrap()
                .contains("print(health.len())")
        );
        call(&mut c, "history.undo", json!({}));
        let back = call(&mut c, "script.read", json!({"path": "scripts/hero.spk"}));
        assert_eq!(back["source"], json!(src));

        // Replace in files: only the kept files, one undo step.
        call(
            &mut c,
            "script.write",
            json!({"path": "scripts/other.spk", "source": src}),
        );
        let replaced = call(
            &mut c,
            "script.replace",
            json!({"query": "hp", "replacement": "health", "whole_word": true,
                   "paths": ["scripts/hero.spk"]}),
        );
        assert_eq!(replaced["replaced"], json!(2));
        assert_eq!(replaced["files"][0]["path"], json!("scripts/hero.spk"));
        assert_eq!(replaced["files"][0]["errors"], json!(false));
        let read = |c: &mut RpcClient, path: &str| {
            call(c, "asset.read", json!({"path": path}))["text"]
                .as_str()
                .unwrap()
                .to_string()
        };
        assert!(read(&mut c, "scripts/hero.spk").contains("let health = [1, 2]"));
        assert_eq!(read(&mut c, "scripts/other.spk"), src, "left out");
        call(&mut c, "history.undo", json!({}));
        assert_eq!(read(&mut c, "scripts/hero.spk"), src);
        // With the hash from script.find: refused once the file changed.
        let found = call(
            &mut c,
            "script.find",
            json!({"query": "hp", "whole_word": true}),
        );
        let hash = found["matches"][0]["hash"].clone();
        assert!(hash.is_string(), "{found}");
        let stale = json!({"query": "hp", "replacement": "life", "whole_word": true,
                           "paths": [{"path": found["matches"][0]["path"], "hash": hash}]});
        call(
            &mut c,
            "script.write",
            json!({"path": found["matches"][0]["path"], "source": format!("{src}// hp\n")}),
        );
        assert!(c.call("script.replace", stale).unwrap().is_err());
        call(
            &mut c,
            "script.write",
            json!({"path": found["matches"][0]["path"], "source": src}),
        );
        for bad in [
            json!({"query": "", "replacement": "x"}),
            json!({"query": "hp"}),
            json!({"query": "hp", "replacement": "x", "paths": "scripts/hero.spk"}),
            json!({"query": "hp", "replacement": "x", "paths": ["../hero.spk"]}),
            json!({"query": "hp", "replacement": "x", "paths": [1]}),
        ] {
            assert!(
                c.call("script.replace", bad.clone()).unwrap().is_err(),
                "{bad}"
            );
        }

        // Usages of a prefab, and unique instance names.
        let crate_id = id(&call(&mut c, "entity.create", json!({"name": "Crate"})));
        call(
            &mut c,
            "prefab.create",
            json!({"id": crate_id, "path": "prefabs/crate.prefab.ron"}),
        );
        let inst = id(&call(
            &mut c,
            "prefab.instantiate",
            json!({"path": "prefabs/crate.prefab.ron", "unique_name": true}),
        ));
        assert_eq!(
            call(&mut c, "entity.get", json!({"id": inst}))["name"],
            json!("Crate (2)")
        );
        let usages = call(
            &mut c,
            "asset.usages",
            json!({"path": "prefabs/crate.prefab.ron"}),
        );
        assert!(usages["count"].as_u64().unwrap() >= 1);
        assert_eq!(usages["usages"][0]["kind"], json!("scene"));
        assert_eq!(usages["usages"][0]["unsaved"], json!(true));
        assert!(
            c.call("asset.usages", json!({"path": "../etc"}))
                .unwrap()
                .is_err()
        );

        // Grouping places the group at the centre.
        let a = id(&call(
            &mut c,
            "entity.create",
            json!({"name": "A", "components": {"transform": {"translation": [2.0, 0.0, 0.0]}}}),
        ));
        let b = id(&call(
            &mut c,
            "entity.create",
            json!({"name": "B", "components": {"transform": {"translation": [4.0, 0.0, 2.0]}}}),
        ));
        let g = id(&call(
            &mut c,
            "entity.group",
            json!({"ids": [a, b], "name": "Pair"}),
        ));
        let gv = call(&mut c, "entity.get", json!({"id": g}));
        assert_eq!(gv["name"], json!("Pair"));
        assert_eq!(gv["transform"]["translation"], json!([3.0, 0.0, 1.0]));
        assert_eq!(
            call(&mut c, "entity.children", json!({"id": g}))["ids"],
            json!([a, b])
        );
        assert!(
            c.call("entity.group", json!({"ids": [999_999]}))
                .unwrap()
                .is_err()
        );
        // With a snap step the pivot lands on the grid (3, 0, 1 → 3, 0, 2
        // with 2 m steps) and the world placement stays.
        let a2 = id(&call(
            &mut c,
            "entity.create",
            json!({"name": "A2", "components": {"transform": {"translation": [2.0, 0.0, 0.0]}}}),
        ));
        let b2 = id(&call(
            &mut c,
            "entity.create",
            json!({"name": "B2", "components": {"transform": {"translation": [4.0, 0.0, 2.0]}}}),
        ));
        let g2 = id(&call(
            &mut c,
            "entity.group",
            json!({"ids": [a2, b2], "snap": 2.0}),
        ));
        let gv = call(&mut c, "entity.get", json!({"id": g2}));
        assert_eq!(gv["transform"]["translation"], json!([4.0, 0.0, 2.0]));
        assert!(
            c.call("entity.group", json!({"ids": [a2], "snap": -1.0}))
                .unwrap()
                .is_err()
        );
        // A group is picked as one object; flags change in one call.
        let flags = call(
            &mut c,
            "entity.set_flags",
            json!({"ids": [g], "locked": true}),
        );
        assert_eq!(flags["flags"][0]["select_as_group"], json!(true));
        assert_eq!(flags["flags"][0]["locked"], json!(true));
        assert!(
            c.call("entity.set_flags", json!({"ids": [g], "locked": "yes"}))
                .unwrap()
                .is_err()
        );

        // Folders organise without moving anything.
        let folder = id(&call(
            &mut c,
            "entity.create_folder",
            json!({"name": "Props", "ids": [g]}),
        ));
        assert_eq!(
            call(&mut c, "entity.children", json!({"id": folder}))["ids"],
            json!([g])
        );
        let gv = call(&mut c, "entity.get", json!({"id": g}));
        assert_eq!(gv["transform"]["translation"], json!([3.0, 0.0, 1.0]));
        // Only folders (or the root) hold folders.
        assert!(
            c.call("entity.create_folder", json!({"parent": a}))
                .unwrap()
                .is_err()
        );
        let inner = id(&call(
            &mut c,
            "entity.create_folder",
            json!({"parent": folder}),
        ));
        assert_eq!(
            call(&mut c, "entity.get", json!({"id": inner}))["name"],
            json!("Folder")
        );
        // The active folder receives new objects whatever is selected.
        assert_eq!(
            call(&mut c, "entity.active_folder", json!({}))["id"],
            Value::Null
        );
        assert_eq!(
            call(&mut c, "entity.active_folder", json!({"id": folder}))["id"],
            json!(folder)
        );
        assert!(
            c.call("entity.active_folder", json!({"id": a}))
                .unwrap()
                .is_err(),
            "only folders"
        );
        assert_eq!(
            call(&mut c, "entity.active_folder", json!({"id": null}))["id"],
            Value::Null
        );

        // Sound preview.
        let started = call(
            &mut c,
            "asset.preview_sound",
            json!({"path": "audio/blip.wav"}),
        );
        assert!(started["duration"].as_f64().unwrap() > 0.0);
        let state = call(&mut c, "asset.preview_state", json!({}));
        assert_eq!(state["playing"], json!(true));
        assert_eq!(state["path"], json!("audio/blip.wav"));
        assert_eq!(
            call(&mut c, "asset.stop_preview", json!({}))["stopped"],
            json!(true)
        );
        assert_eq!(
            call(&mut c, "asset.preview_state", json!({}))["playing"],
            json!(false)
        );
        assert!(
            c.call("asset.preview_sound", json!({"path": "scripts/hero.spk"}))
                .unwrap()
                .is_err()
        );
    });
}

/// A file that passes the export's executable-format check.
fn fake_player(format: &str) -> Vec<u8> {
    use ember_runtime::export_targets::{BinaryFormat, sample_header};
    sample_header(match format {
        "pe" => BinaryFormat::Pe,
        "macho" => BinaryFormat::MachO,
        _ => BinaryFormat::Elf,
    })
}

#[test]
fn agent_exports_for_windows_and_macos() {
    let dir = tempfile::tempdir().unwrap();
    let players = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let win = players.path().join("ember-player.exe");
    let mac = players.path().join("ember-player-mac");
    let linux = players.path().join("ember-player-linux");
    std::fs::write(&win, fake_player("pe")).unwrap();
    std::fs::write(&mac, fake_player("macho")).unwrap();
    std::fs::write(&linux, fake_player("elf")).unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    // A script with a loop worth compiling to native code.
    std::fs::create_dir_all(dir.path().join("scripts")).unwrap();
    std::fs::write(
        dir.path().join("scripts/busy.spk"),
        "fn total(n: int) -> float {\n    var s = 0.0\n    for i in 0..n { s += float(i) * 0.5 }\n    return s\n}\n",
    )
    .unwrap();
    let out_dir = out.path().to_path_buf();
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));

        // Readiness of every target: chosen players are checked, a player
        // for the wrong system is refused with guidance.
        let targets = call(
            &mut c,
            "export.targets",
            json!({"players": {"windows": win, "macos": linux}}),
        );
        let targets = targets.as_array().unwrap();
        assert_eq!(targets.len(), 3);
        let by = |name: &str| {
            targets
                .iter()
                .find(|t| t["target"] == name)
                .unwrap_or_else(|| panic!("no {name} in {targets:?}"))
                .clone()
        };
        let w = by("windows");
        assert_eq!(w["label"], "Windows");
        assert_eq!(w["player"], json!(win));
        assert!(w["guidance"].is_null());
        // What ships: no build marker in a fake player, its size, and no
        // warning for a small player outside cargo's debug folder.
        assert!(w["details"]["build"].is_null(), "{w}");
        assert_eq!(
            w["details"]["size_bytes"],
            fake_player("pe").len(),
            "the player's size"
        );
        assert_eq!(w["details"]["warnings"], json!([]));
        let m = by("macos");
        assert!(m["player"].is_null());
        assert!(m["details"].is_null());
        assert!(
            m["problem"]
                .as_str()
                .unwrap()
                .contains("not a macOS player"),
            "{m}"
        );
        let steps = m["guidance"]["steps"].as_array().unwrap();
        assert!(!steps.is_empty());
        // A Mac with Rust installed builds its own player.
        if !cfg!(target_os = "macos") {
            assert_eq!(m["guidance"]["ready_to_build"], false);
        }

        // Windows: a folder with the .exe and the .pak.
        let win_out = out_dir.join("windows");
        let r = call(
            &mut c,
            "export.game",
            json!({"out_dir": win_out, "target": "windows", "player": win, "zip": true, "native_scripts": false}),
        );
        assert_eq!(r["target"], "windows");
        // Zipped for sharing next to the output folder.
        let zip = std::path::PathBuf::from(r["zip"]["path"].as_str().unwrap());
        assert_eq!(zip.parent(), Some(out_dir.as_path()));
        assert!(zip.to_string_lossy().ends_with("-windows.zip"), "{r}");
        assert_eq!(r["zip"]["files"], 2);
        assert_eq!(
            r["zip"]["bytes"].as_u64(),
            Some(std::fs::metadata(&zip).unwrap().len())
        );
        assert!(r["identifier_assigned"].is_string(), "first export: {r}");
        assert!(
            r["escape"].as_str().unwrap().starts_with("Escape "),
            "what Escape does: {r}"
        );
        let exe = std::path::PathBuf::from(r["executable"].as_str().unwrap());
        assert!(exe.is_file());
        // The player branded with the game's icon and version: bigger than
        // the player it came from, and reported as it is on disk.
        let exe_bytes = std::fs::metadata(&exe).unwrap().len();
        assert_eq!(r["executable_bytes"].as_u64(), Some(exe_bytes));
        assert!(exe_bytes > fake_player("pe").len() as u64, "{r}");
        assert!(exe.to_string_lossy().ends_with(".exe"), "{}", exe.display());
        assert!(std::path::Path::new(r["bundle"].as_str().unwrap()).is_file());
        // Exporting again without `zip` still re-zips the zip the first
        // export made: it never keeps the previous build.
        std::fs::write(&zip, b"stale").unwrap();
        let r = call(
            &mut c,
            "export.game",
            json!({"out_dir": win_out, "target": "windows", "player": win, "native_scripts": false}),
        );
        assert_eq!(r["zip"]["path"].as_str(), zip.to_str(), "{r}");
        assert_eq!(r["zip"]["files"], 2, "{r}");
        assert_ne!(std::fs::read(&zip).unwrap(), b"stale");
        // A zip that cannot be written (a folder is in its place) does not
        // lose the export: the report comes back with `zip_error`.
        std::fs::remove_file(&zip).unwrap();
        std::fs::create_dir(&zip).unwrap();
        let r = call(
            &mut c,
            "export.game",
            json!({"out_dir": win_out, "target": "windows", "player": win, "zip": true, "native_scripts": false}),
        );
        assert_eq!(r["target"], "windows");
        assert!(r["executable"].is_string(), "{r}");
        assert!(r.get("zip").is_none(), "{r}");
        assert!(
            r["zip_error"].as_str().is_some_and(|e| !e.is_empty()),
            "{r}"
        );
        std::fs::remove_dir(&zip).unwrap();

        // macOS: an .app bundle with Info.plist.
        let mac_out = out_dir.join("mac");
        let r = call(
            &mut c,
            "export.game",
            json!({"out_dir": mac_out, "target": "mac", "player": mac, "native_scripts": false}),
        );
        assert_eq!(r["target"], "macos");
        let app = std::path::PathBuf::from(r["package"].as_str().unwrap());
        assert!(app.to_string_lossy().ends_with(".app"), "{}", app.display());
        assert!(app.join("Contents/Info.plist").is_file());
        assert!(
            std::path::Path::new(r["executable"].as_str().unwrap())
                .starts_with(app.join("Contents/MacOS"))
        );

        // Linux, with the scripts compiled to native code (the default):
        // the library ships next to the executable, or a note says why it
        // could not be built here.
        let lin_out = out_dir.join("linux");
        let r = call(
            &mut c,
            "export.game",
            json!({"out_dir": lin_out, "target": "linux", "player": linux}),
        );
        assert_eq!(r["target"], "linux");
        let notes = r["notes"].to_string();
        match r["native_scripts"].as_object() {
            Some(n) => {
                let lib = std::path::PathBuf::from(n["library"].as_str().unwrap());
                assert!(lib.is_file() && lib.starts_with(&lin_out), "{r}");
                assert!(lib.to_string_lossy().ends_with("_scripts.so"), "{r}");
                assert!(n["functions"].as_u64().unwrap() > 0, "{r}");
            }
            None => assert!(notes.contains("native code"), "{r}"),
        }

        // Errors: unknown target, and a player for another system.
        let err = c
            .call(
                "export.game",
                json!({"out_dir": out_dir.join("x"), "target": "beos"}),
            )
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, codes::INVALID_PARAMS);
        assert!(err.message.contains("windows"), "{}", err.message);
        let err = c
            .call(
                "export.game",
                json!({"out_dir": out_dir.join("y"), "target": "windows", "player": linux}),
            )
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, codes::APP_ERROR);
        assert!(err.message.contains("Windows"), "{}", err.message);
        assert!(!out_dir.join("y").exists());
        let err = c
            .call("export.targets", json!({"players": {"amiga": "x"}}))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, codes::INVALID_PARAMS);
    });
}

#[test]
fn agent_previews_particles_and_levels_of_detail() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));
        let fire = call(
            &mut c,
            "entity.create",
            json!({"name": "Fire", "components": {
                "transform": {"translation": [0.0, 0.5, 0.0]},
                "particle_emitter": {"rate": 120.0, "lifetime": {"min": 2.0, "max": 2.0}, "seed": 3},
            }}),
        )["id"]
            .as_u64()
            .unwrap();
        // Deterministic preview stepping (the real-time preview runs from the host's tick).
        let info = call(&mut c, "particles.preview", json!({"step": 0.5}));
        assert_eq!(info["frames"], 30);
        assert_eq!(info["preview"], false, "a step holds the real-time preview");
        assert_eq!(info["emitters"][0]["id"], fire);
        assert_eq!(info["total_particles"], 60);
        let burst = call(
            &mut c,
            "particles.control",
            json!({"id": fire, "action": "burst", "count": 40}),
        );
        assert_eq!(burst["emitted"], 40);
        assert_eq!(burst["particles"], 100);
        let stopped = call(
            &mut c,
            "particles.control",
            json!({"id": fire, "action": "stop"}),
        );
        assert_eq!(stopped["playing"], false);
        assert_eq!(stopped["stopped"], true);
        let bad = c
            .call(
                "particles.control",
                json!({"id": fire, "action": "explode"}),
            )
            .unwrap()
            .unwrap_err();
        assert_eq!(bad.code, codes::INVALID_PARAMS);
        let bad = c
            .call("particles.preview", json!({"step": 100.0}))
            .unwrap()
            .unwrap_err();
        assert_eq!(bad.code, codes::INVALID_PARAMS);
        call(
            &mut c,
            "particles.control",
            json!({"id": fire, "action": "restart"}),
        );
        call(&mut c, "particles.preview", json!({"step": 0.25}));
        // The edit-mode preview renders through the headless host (when a GPU exists).
        if let Ok(shot) = c
            .call(
                "render.screenshot",
                json!({"path": "shots/particles.png", "width": 160, "height": 90, "camera": "editor"}),
            )
            .unwrap()
        {
            assert!(std::path::Path::new(shot["path"].as_str().unwrap()).is_file());
        }
        let off = call(&mut c, "particles.preview", json!({"enabled": false}));
        assert_eq!(off["preview"], false);
        assert_eq!(off["total_particles"], 0);

        // Trails, mesh particles and smooth curves are plain component data (r6).
        let sparks = call(
            &mut c,
            "entity.create",
            json!({"name": "Sparks", "components": {
                "transform": {},
                "particle_emitter": {
                    "rate": 20.0, "seed": 5,
                    "size_over_lifetime": {"keys": [{"t": 0.0, "value": 0.0}, {"t": 1.0, "value": 1.0}], "interpolation": "Smooth"},
                    "trails": {"enabled": true, "mode": "Ribbon", "width": 0.05},
                    "mesh": {"mesh": {"Primitive": "Sphere"}, "align": "Velocity"},
                },
            }}),
        )["id"]
            .as_u64()
            .unwrap();
        let e = call(
            &mut c,
            "component.get",
            json!({"id": sparks, "component": "particle_emitter"}),
        );
        assert_eq!(e["trails"]["mode"], "Ribbon");
        assert_eq!(
            e["trails"]["max_points"], 16,
            "unset fields take their defaults"
        );
        assert_eq!(e["mesh"]["align"], "Velocity");
        assert_eq!(e["mesh"]["cast_shadows"], true);
        assert_eq!(e["size_over_lifetime"]["interpolation"], "Smooth");
        assert!(e["color_over_lifetime"]["keys"].is_array());
        let fire_e = call(
            &mut c,
            "component.get",
            json!({"id": fire, "component": "particle_emitter"}),
        );
        assert_eq!(fire_e["trails"]["enabled"], false, "off by default");
        assert!(fire_e["mesh"].is_null());
        let info = call(&mut c, "particles.preview", json!({"step": 0.5}));
        assert!(info["total_particles"].as_u64().unwrap() > 0);
        call(&mut c, "entity.delete", json!({"id": sparks}));

        // The module stack: an old-style emitter has the canonical stack; modules are
        // added by search, reordered, switched off and tuned, each one undo step.
        let swirl = call(
            &mut c,
            "entity.create",
            json!({"name": "Swirl", "components": {
                "transform": {},
                "particle_emitter": {"rate": 30.0, "seed": 2, "gravity": [0.0, -2.0, 0.0]},
            }}),
        )["id"]
            .as_u64()
            .unwrap();
        let stack = call(&mut c, "particles.modules", json!({"id": swirl}));
        assert_eq!(stack["plain"], true);
        assert!(stack["gpu_unsupported"].is_null());
        let ids = |v: &Value| -> Vec<String> {
            v["modules"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["id"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(ids(&stack)[0], "spawn_rate");
        assert!(ids(&stack).contains(&"gravity".to_string()));
        let found = call(
            &mut c,
            "particles.module_catalog",
            json!({"query": "tornado", "id": swirl}),
        );
        assert_eq!(found["modules"][0]["id"], "vortex");
        assert_eq!(found["modules"][0]["stage"], "update");
        assert_eq!(found["modules"][0]["settings"]["strength"], 3.0);
        let update = call(
            &mut c,
            "particles.module_catalog",
            json!({"stage": "update", "id": swirl}),
        );
        assert!(
            !ids(&update).contains(&"gravity".to_string()),
            "built-ins it has are not offered again"
        );
        call(
            &mut c,
            "particles.add_module",
            json!({"id": swirl, "module": "vortex", "settings": {"strength": 6.0}}),
        );
        let stack = call(
            &mut c,
            "particles.add_module",
            json!({"id": swirl, "module": "speed_limit"}),
        );
        assert_eq!(stack["plain"], false);
        assert!(
            stack["gpu_unsupported"]
                .as_str()
                .unwrap()
                .contains("module stack")
        );
        let names = ids(&stack);
        let gravity = names.iter().position(|m| m == "gravity").unwrap();
        let limit = names.iter().position(|m| m == "speed_limit").unwrap();
        assert_eq!(names[gravity + 1], "vortex");
        let stack = call(
            &mut c,
            "particles.move_module",
            json!({"id": swirl, "from": limit, "to": gravity}),
        );
        assert_eq!(ids(&stack)[gravity], "speed_limit");
        let stack = call(
            &mut c,
            "particles.set_module",
            json!({"id": swirl, "index": gravity, "settings": {"max_speed": 1.5}}),
        );
        assert_eq!(stack["modules"][gravity]["settings"]["max_speed"], 1.5);
        let stack = call(
            &mut c,
            "particles.enable_module",
            json!({"id": swirl, "index": gravity + 1, "enabled": false}),
        );
        assert_eq!(stack["modules"][gravity + 1]["id"], "gravity");
        assert_eq!(stack["modules"][gravity + 1]["enabled"], false);
        let saved = call(
            &mut c,
            "component.get",
            json!({"id": swirl, "component": "particle_emitter"}),
        );
        assert_eq!(
            saved["modules"].as_array().unwrap().len(),
            ids(&stack).len()
        );
        let info = call(&mut c, "particles.preview", json!({"step": 0.5}));
        assert!(info["total_particles"].as_u64().unwrap() > 0);
        for (method, params) in [
            ("particles.remove_module", json!({"id": swirl, "index": 2})),
            (
                "particles.enable_module",
                json!({"id": swirl, "index": 2, "enabled": false}),
            ),
            (
                "particles.add_module",
                json!({"id": swirl, "module": "gravity"}),
            ),
            (
                "particles.add_module",
                json!({"id": swirl, "module": "warp_drive"}),
            ),
            (
                "particles.move_module",
                json!({"id": swirl, "from": 0, "to": gravity}),
            ),
            (
                "particles.set_module",
                json!({"id": swirl, "index": gravity, "settings": {"speed": 1}}),
            ),
            (
                "particles.set_module",
                json!({"id": swirl, "index": 0, "settings": {}}),
            ),
            ("particles.module_catalog", json!({"stage": "afterwards"})),
            ("particles.modules", json!({"id": fire + 1000})),
        ] {
            let err = c.call(method, params.clone()).unwrap().unwrap_err();
            assert_eq!(err.code, codes::INVALID_PARAMS, "{method} {params}");
        }
        for _ in 0..5 {
            call(&mut c, "history.undo", json!({}));
        }
        let back = call(&mut c, "particles.modules", json!({"id": swirl}));
        assert_eq!(back["plain"], true);
        let saved = call(
            &mut c,
            "component.get",
            json!({"id": swirl, "component": "particle_emitter"}),
        );
        assert_eq!(
            saved["modules"],
            json!([]),
            "undo restores the old file form"
        );
        call(&mut c, "entity.delete", json!({"id": swirl}));

        // Level of detail: a sphere that turns into a cube when small, culled far away.
        let rock = call(
            &mut c,
            "entity.create",
            json!({"name": "Rock", "components": {
                "transform": {"translation": [2.0, 0.5, -3.0]},
                "mesh_renderer": {"mesh": {"Primitive": "Sphere"}},
                "lod": {"levels": [{"mesh": {"Primitive": "Cube"}, "screen_size": 0.3}], "cull_distance": 80.0, "fade_time": 0.5},
            }}),
        )["id"]
            .as_u64()
            .unwrap();
        let lod = call(&mut c, "lod.info", json!({"id": rock}));
        assert_eq!(lod["levels"].as_array().unwrap().len(), 2);
        assert_eq!(lod["cull_distance"], 80.0);
        assert_eq!(lod["fade_time"], 0.5);
        let previewed = call(&mut c, "lod.preview", json!({"id": rock, "level": 1}));
        assert_eq!(previewed["preview_level"], 1);
        assert!(
            previewed["force_level"].is_null(),
            "authored data untouched"
        );
        let bad = c
            .call("lod.preview", json!({"id": rock, "level": 5}))
            .unwrap()
            .unwrap_err();
        assert_eq!(bad.code, codes::INVALID_PARAMS);
        let missing = c
            .call("lod.preview", json!({"id": rock}))
            .unwrap()
            .unwrap_err();
        assert_eq!(missing.code, codes::INVALID_PARAMS);
        let auto = call(&mut c, "lod.preview", json!({"id": rock, "level": null}));
        assert!(auto["preview_level"].is_null());
        assert!(auto["force_level"].is_null());

        // Play mode: controls reach the running game's emitter.
        call(&mut c, "play.start", json!({}));
        call(&mut c, "play.step", json!({"frames": 30}));
        let running = call(&mut c, "particles.info", json!({}));
        assert_eq!(running["playing"], true);
        assert_eq!(running["total_particles"], 60);
        let err = c
            .call("particles.preview", json!({"step": 0.1}))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, codes::APP_ERROR);
        call(
            &mut c,
            "particles.control",
            json!({"id": fire, "action": "clear"}),
        );
        assert_eq!(
            call(&mut c, "particles.info", json!({}))["total_particles"],
            0
        );
        call(&mut c, "play.stop", json!({}));
    });
}

#[test]
fn agent_never_loses_work() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().to_path_buf();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));

        // Cut + paste keeps ids: the joint still targets the moved entity.
        let arm = call(&mut c, "entity.create", json!({"name": "Arm"}))["id"].clone();
        let anchor = call(&mut c, "entity.create", json!({"name": "Anchor"}))["id"].clone();
        call(
            &mut c,
            "component.set",
            json!({"id": anchor, "component": "joint", "value": {"target": arm}}),
        );
        let text = call(&mut c, "entity.cut", json!({"ids": [arm]}))["text"].clone();
        let pasted = call(&mut c, "entity.paste", json!({"text": text}));
        assert_eq!(pasted["ids"], json!([arm]));
        let joint = call(
            &mut c,
            "component.get",
            json!({"id": anchor, "component": "joint"}),
        );
        assert_eq!(joint["target"], arm, "{joint}");

        // The save point: undo back to the saved state is clean.
        call(&mut c, "scene.save", json!({}));
        call(&mut c, "entity.create", json!({"name": "Temp"}));
        assert_eq!(call(&mut c, "editor.info", json!({}))["dirty"], true);
        call(&mut c, "history.undo", json!({}));
        assert_eq!(call(&mut c, "editor.info", json!({}))["dirty"], false);

        // An outside change: saving asks, compare names it, reload is undoable.
        call(&mut c, "entity.create", json!({"name": "Mine"}));
        let info = call(&mut c, "editor.info", json!({}));
        let scene = info["scene_path"].as_str().unwrap().to_string();
        let file = project.join(&scene);
        let theirs = std::fs::read_to_string(&file)
            .unwrap()
            .replace("\"Anchor\"", "\"Their Anchor\"");
        std::fs::write(&file, &theirs).unwrap();
        let err = c.call("scene.save", json!({})).unwrap().unwrap_err();
        assert_eq!(err.code, codes::APP_ERROR);
        assert_eq!(err.data.unwrap()["conflict"], true, "{}", err.message);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), theirs);
        let diff = call(&mut c, "scene.disk_diff", json!({}));
        assert_eq!(diff["changed_on_disk"], true);
        assert!(
            diff["different"][0].as_str().unwrap().contains("Anchor"),
            "{diff}"
        );
        call(&mut c, "scene.reload", json!({}));
        assert_eq!(call(&mut c, "editor.info", json!({}))["dirty"], false);
        call(&mut c, "history.undo", json!({}));
        call(&mut c, "scene.save", json!({"overwrite": true}));
        assert!(std::fs::read_to_string(&file).unwrap().contains("Mine"));

        // Autosave goes to the recovery folder only; nothing to recover
        // from this (running) session.
        call(&mut c, "entity.create", json!({"name": "Unsaved"}));
        let saved = call(&mut c, "editor.autosave", json!({}));
        assert_eq!(saved["documents"], 1);
        assert!(saved["session"].is_string());
        assert_eq!(
            call(&mut c, "recovery.list", json!({}))["sessions"],
            json!([])
        );
        let bad = c
            .call("recovery.restore", json!({"id": "../.."}))
            .unwrap()
            .unwrap_err();
        assert_eq!(bad.code, codes::INVALID_PARAMS);

        // A prefab moved outside the editor: flagged, then relinked.
        let crate_id = call(&mut c, "entity.create", json!({"name": "Crate"}))["id"].clone();
        call(
            &mut c,
            "prefab.create",
            json!({"id": crate_id, "path": "prefabs/crate.prefab.ron"}),
        );
        std::fs::create_dir_all(project.join("prefabs/props")).unwrap();
        std::fs::rename(
            project.join("prefabs/crate.prefab.ron"),
            project.join("prefabs/props/crate.prefab.ron"),
        )
        .unwrap();
        call(&mut c, "asset.poll", json!({}));
        let problems = call(&mut c, "prefab.problems", json!({}))["problems"].clone();
        assert_eq!(problems[0]["missing"], true, "{problems}");
        let lost = problems[0]["path"].clone();
        let paths =
            call(&mut c, "prefab.relink_candidates", json!({"path": lost}))["paths"].clone();
        assert_eq!(paths[0], "prefabs/props/crate.prefab.ron");
        call(
            &mut c,
            "prefab.relink_all",
            json!({"from": lost, "to": paths[0]}),
        );
        assert_eq!(
            call(&mut c, "prefab.problems", json!({}))["problems"],
            json!([])
        );

        // Opening another scene over unsaved work is refused unless the
        // caller says to discard it; Save As never replaces another scene
        // without `overwrite`.
        assert_eq!(call(&mut c, "editor.info", json!({}))["dirty"], true);
        let err = c
            .call("scene.new", json!({"path": "scenes/other.scene.ron"}))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.data.unwrap()["unsaved"], true, "{}", err.message);
        let err = c
            .call("scene.open", json!({"path": scene}))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.data.unwrap()["unsaved"], true, "{}", err.message);
        assert!(
            call(&mut c, "scene.get", json!({}))
                .to_string()
                .contains("Unsaved")
        );
        std::fs::write(
            project.join("scenes/taken.scene.ron"),
            "(version: 1, entities: [])",
        )
        .unwrap();
        let err = c
            .call("scene.save", json!({"path": "scenes/taken.scene.ron"}))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.data.unwrap()["conflict"], true, "{}", err.message);
        assert_eq!(
            std::fs::read_to_string(project.join("scenes/taken.scene.ron")).unwrap(),
            "(version: 1, entities: [])"
        );
        call(
            &mut c,
            "scene.open",
            json!({"path": scene, "discard": true}),
        );
        assert_eq!(call(&mut c, "editor.info", json!({}))["dirty"], false);
    });
}

#[test]
fn agent_lays_out_a_level_from_orthographic_views() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    let project = dir.path().to_path_buf();
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));
        for name in ["Floor", "Cube"] {
            let found = call(&mut c, "entity.find", json!({"name": name}));
            if let Some(id) = found.as_array().and_then(|a| a.first()) {
                call(&mut c, "entity.delete", json!({"id": id}));
            }
        }
        let floor = call(
            &mut c,
            "entity.create",
            json!({"name": "Floor", "components": {
                "transform": {"translation": [0.0, -0.5, 0.0], "scale": [20.0, 1.0, 20.0]},
                "mesh_renderer": {"mesh": {"Primitive": "Cube"}},
            }}),
        )["id"]
            .as_u64()
            .unwrap();

        // A top view, saved and restored like Ctrl+1 / 1.
        let v = call(&mut c, "camera.view", json!({"view": "top"}));
        assert_eq!(v["view"], "Top");
        assert_eq!(v["ortho"], true);
        call(&mut c, "camera.bookmark_save", json!({"slot": 1}));
        call(&mut c, "camera.view", json!({"view": "perspective"}));
        let back = call(&mut c, "camera.bookmark_restore", json!({"slot": 1}));
        assert_eq!(back["view"], "Top");
        let err = c
            .call("camera.bookmark_restore", json!({"slot": 7}))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, codes::INVALID_PARAMS);

        // The quad layout: four panes, each with its own camera; camera.*
        // acts on the active one.
        let l = call(&mut c, "camera.layout", json!({}));
        assert_eq!(l["layout"], "single");
        assert_eq!(l["panes"], json!([]));
        let l = call(&mut c, "camera.layout", json!({"layout": "quad"}));
        assert_eq!(l["layout"], "quad");
        let views: Vec<&str> = l["panes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["view"].as_str().unwrap())
            .collect();
        assert_eq!(views, ["Perspective", "Top", "Front", "Right"]);
        assert_eq!(l["active"], 1, "the Top view opened in the Top pane");
        let l = call(&mut c, "camera.layout", json!({"pane": 0}));
        assert_eq!(l["active"], 0);
        call(&mut c, "camera.view", json!({"view": "perspective"}));
        let l = call(&mut c, "camera.layout", json!({"pane": 2}));
        assert_eq!(l["panes"][0]["view"], "Perspective");
        assert_eq!(call(&mut c, "camera.get", json!({}))["view"], "Front");
        for bad in [
            json!({"pane": 4}),
            json!({"layout": "triple"}),
            json!({"pane": -1}),
        ] {
            let err = c.call("camera.layout", bad).unwrap().unwrap_err();
            assert_eq!(err.code, codes::INVALID_PARAMS);
        }
        let l = call(&mut c, "camera.layout", json!({"layout": "single"}));
        assert_eq!(
            (l["layout"].as_str(), l["active"].as_u64()),
            (Some("single"), Some(2))
        );
        call(&mut c, "camera.layout", json!({"pane": 1}));

        // Placement points land on the floor, rounded to the grid.
        let p = call(
            &mut c,
            "level.placement_point",
            json!({"origin": [1.3, 10.0, -2.2], "direction": [0.0, -1.0, 0.0], "snap": 0.5}),
        );
        assert_eq!(p["entity"], floor);
        assert_eq!(p["point"], json!([1.5, 0.0, -2.0]));

        // A prefab placed from above rests on the floor in one undo step.
        let lamp = call(
            &mut c,
            "entity.create",
            json!({"name": "Lamp", "components": {
                "transform": {"translation": [5.0, 3.0, 5.0]},
                "mesh_renderer": {"mesh": {"Primitive": "Cube"}},
            }}),
        )["id"]
            .as_u64()
            .unwrap();
        call(
            &mut c,
            "prefab.create",
            json!({"id": lamp, "path": "prefabs/lamp.prefab.ron"}),
        );
        let placed = call(
            &mut c,
            "level.place_prefab",
            json!({"path": "prefabs/lamp.prefab.ron", "origin": [-3.2, 10.0, 4.1], "direction": [0.0, -1.0, 0.0], "snap": 1.0}),
        );
        let id = placed["id"].as_u64().unwrap();
        let b = call(&mut c, "level.bounds", json!({"ids": [id]}));
        let min: Vec<f64> = b["min"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        assert!(min[1].abs() < 1e-3, "rests on the floor: {b}");
        assert!(
            (min[0] - (-3.5)).abs() < 1e-3 && (min[2] - 3.5).abs() < 1e-3,
            "{b}"
        );

        // Box selection over the whole view picks the lamp copy and the floor.
        let sel = call(
            &mut c,
            "selection.box",
            json!({"min": [0, 0], "max": [800, 600], "viewport": [800, 600]}),
        );
        let ids: Vec<u64> = sel["ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap())
            .collect();
        assert!(ids.contains(&id) && ids.contains(&floor), "{sel}");

        // Raising the grid persists with the project.
        call(&mut c, "viewport.grid", json!({"height": 2.0}));
        let m = call(
            &mut c,
            "level.measure",
            json!({"from": [0.0, 0.0, 0.0], "to": [0.0, 2.0, 0.0]}),
        );
        assert_eq!(m["distance"], 2.0);
    });
    let reopened = EditorCore::open(&project, false).unwrap();
    assert_eq!(reopened.grid_height(), 2.0);
    assert!(reopened.viewport_state().bookmarks[0].is_some());
}

#[test]
fn agent_authors_stylized_rendering_probes_and_grading() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().to_path_buf();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));

        // Stylised material and camera depth of field are component data.
        let hero = call(
            &mut c,
            "entity.create",
            json!({"name": "Hero", "components": {
                "transform": {},
                "mesh_renderer": {"mesh": {"Primitive": "Sphere"}, "material": {
                    "stylized": {"toon_bands": 3, "rim_strength": 0.8, "outline_width": 2.0}
                }},
            }}),
        )["id"]
            .as_u64()
            .unwrap();
        let mr = call(
            &mut c,
            "component.get",
            json!({"id": hero, "component": "mesh_renderer"}),
        );
        assert_eq!(mr["material"]["stylized"]["toon_bands"], 3);
        assert_eq!(mr["material"]["stylized"]["outline_width"], 2.0);
        let cam = call(
            &mut c,
            "entity.create",
            json!({"name": "Cam", "components": {"transform": {}, "camera": {}}}),
        )["id"]
            .as_u64()
            .unwrap();
        call(
            &mut c,
            "component.patch",
            json!({"id": cam, "component": "camera",
                   "value": {"depth_of_field": {"enabled": true, "focus_distance": 4.0, "quality": "High"}}}),
        );
        let camera = call(
            &mut c,
            "component.get",
            json!({"id": cam, "component": "camera"}),
        );
        assert_eq!(camera["depth_of_field"]["enabled"], true);
        assert_eq!(camera["depth_of_field"]["quality"], "High");
        assert_eq!(camera["depth_of_field"]["focus_distance"], 4.0);

        // Reflection probes: a bake request counts even without probes and reports them.
        let none = call(&mut c, "render.bake_probes", json!({}));
        assert_eq!(none["probes"], 0);
        let probe = call(
            &mut c,
            "entity.create",
            json!({"name": "Probe", "components": {
                "transform": {"translation": [0.0, 2.0, 0.0]},
                "reflection_probe": {"size": [8.0, 4.0, 8.0], "resolution": 64},
            }}),
        )["id"]
            .as_u64()
            .unwrap();
        let baked = call(&mut c, "render.bake_probes", json!({}));
        assert_eq!(baked["probes"], 1);
        assert_eq!(
            baked["generation"].as_u64().unwrap(),
            none["generation"].as_u64().unwrap() + 1
        );
        let p = call(
            &mut c,
            "component.get",
            json!({"id": probe, "component": "reflection_probe"}),
        );
        assert_eq!(p["box_projection"], true, "defaults fill in");
        assert_eq!(p["resolution"], 64);
        assert_eq!(p["update"], "Static");
        assert_eq!(p["faces_per_frame"], 1);
        // Update modes: a realtime probe refreshing two faces per frame.
        call(
            &mut c,
            "component.set",
            json!({"id": probe, "component": "reflection_probe",
                   "value": {"size": [8.0, 4.0, 8.0], "resolution": 64,
                             "update": "Realtime", "faces_per_frame": 2}}),
        );
        let p = call(
            &mut c,
            "component.get",
            json!({"id": probe, "component": "reflection_probe"}),
        );
        assert_eq!(p["update"], "Realtime");
        assert_eq!(p["faces_per_frame"], 2);

        // Grading presets, applied to the scene (one undo step), a volume and a camera.
        let presets = call(&mut c, "render.grading_presets", json!({}));
        let names: Vec<&str> = presets["presets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert!(
            names.contains(&"Noir") && names.contains(&"Warm"),
            "{names:?}"
        );
        let noir = call(&mut c, "render.apply_grading", json!({"preset": "noir"}));
        assert_eq!(noir["grading"]["saturation"], 0.0);
        call(&mut c, "history.undo", json!({}));
        assert_eq!(
            call(&mut c, "render.grading", json!({}))["grading"]["saturation"],
            1.0,
            "one undo step"
        );

        let volume = call(
            &mut c,
            "entity.create",
            json!({"name": "Cave Volume", "components": {
                "transform": {},
                "post_process_volume": {"size": [10.0, 5.0, 10.0], "blend_distance": 2.0},
            }}),
        )["id"]
            .as_u64()
            .unwrap();
        let warm = call(
            &mut c,
            "render.apply_grading",
            json!({"id": volume, "grading": {"temperature": 40.0, "contrast": 1.25}}),
        );
        assert_eq!(warm["grading"]["temperature"], 40.0);
        assert_eq!(warm["grading"]["saturation"], 1.0, "missing fields neutral");
        // On a volume, a grading object overrides exactly the fields it names.
        let overrides = warm["overrides"].as_object().unwrap();
        let mut on: Vec<&str> = overrides
            .iter()
            .filter(|(_, v)| **v == true)
            .map(|(k, _)| k.as_str())
            .collect();
        on.sort_unstable();
        assert_eq!(on, ["contrast", "temperature"]);
        let volume_json = call(
            &mut c,
            "component.get",
            json!({"id": volume, "component": "post_process_volume"}),
        );
        assert_eq!(volume_json["overrides"]["temperature"], true);
        assert_eq!(volume_json["overrides"]["saturation"], false);
        let saved = call(
            &mut c,
            "render.save_grading",
            json!({"id": volume, "path": "gradings/cave.grading.ron"}),
        );
        assert_eq!(saved["path"], "gradings/cave.grading.ron");
        assert!(project.join("gradings/cave.grading.ron").is_file());

        // The profile reused on the camera turns its grading override on.
        let from_profile = call(
            &mut c,
            "render.apply_grading",
            json!({"id": cam, "profile": "gradings/cave.grading.ron"}),
        );
        assert_eq!(from_profile["grading"]["temperature"], 40.0);
        let camera = call(
            &mut c,
            "component.get",
            json!({"id": cam, "component": "camera"}),
        );
        assert_eq!(camera["override_grading"], true);
        assert_eq!(camera["grading"]["contrast"], 1.25);

        // Bad requests are parameter errors; a missing profile is an application error.
        for bad in [
            json!({}),
            json!({"preset": "noir", "grading": {}}),
            json!({"preset": "sepia-ish"}),
            json!({"profile": "../escape.grading.ron"}),
            json!({"profile": "gradings/cave.ron"}),
            json!({"id": hero, "preset": "noir"}),
            json!({"id": 999_999, "preset": "noir"}),
            json!({"grading": {"contrast": "high"}}),
        ] {
            let err = c
                .call("render.apply_grading", bad.clone())
                .unwrap()
                .unwrap_err();
            assert_eq!(err.code, codes::INVALID_PARAMS, "{bad}");
        }
        let err = c
            .call("render.save_grading", json!({"path": "/etc/x.grading.ron"}))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, codes::INVALID_PARAMS);
        let err = c
            .call(
                "render.apply_grading",
                json!({"profile": "gradings/missing.grading.ron"}),
            )
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, codes::APP_ERROR);
    });
}

#[test]
fn agent_sets_up_lighting_features() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));
        // Off by default.
        let env = call(&mut c, "lighting.environment", json!({}));
        assert_eq!(env["volumetric_fog"]["enabled"], false);
        assert_eq!(env["ssr"]["enabled"], false);
        let env = call(
            &mut c,
            "lighting.set_environment",
            json!({"volumetric_fog": {"enabled": true, "density": 50.0}, "ssr": {"enabled": true, "quality": "High"}}),
        );
        assert_eq!(env["volumetric_fog"]["enabled"], true);
        assert_eq!(env["volumetric_fog"]["density"], 10.0, "clamped");
        assert_eq!(env["volumetric_fog"]["distance"], 64.0, "kept");
        assert_eq!(env["ssr"]["quality"], "High");
        assert_eq!(env["ssgi"]["enabled"], false);
        let env = call(
            &mut c,
            "lighting.set_environment",
            json!({"ssgi": {"enabled": true, "quality": "Low", "intensity": 4.0}}),
        );
        assert_eq!(env["ssgi"]["enabled"], true);
        assert_eq!(env["ssgi"]["quality"], "Low");
        assert_eq!(env["ssgi"]["intensity"], 1.0, "clamped");
        assert_eq!(env["ssr"]["quality"], "High", "kept");
        call(&mut c, "history.undo", json!({}));
        let scene = call(&mut c, "scene.get", json!({}));
        assert_eq!(
            scene["settings"]["environment"]["volumetric_fog"]["enabled"],
            true
        );
        for bad in [
            json!({}),
            json!({"ssr": {"sharpness": 1.0}}),
            json!({"ssr": {"quality": "Ultra"}}),
            json!({"volumetric_fog": 3}),
            json!({"ssgi": {"bounces": 2}}),
        ] {
            let e = c
                .call("lighting.set_environment", bad.clone())
                .unwrap()
                .unwrap_err();
            assert_eq!(e.code, codes::INVALID_PARAMS, "{bad}");
        }
        call(&mut c, "history.undo", json!({}));
        assert_eq!(
            call(&mut c, "lighting.environment", json!({}))["ssr"]["enabled"],
            false,
            "one undo step"
        );

        // New lights are sized for the scene's exposure: four stops brighter,
        // a lamp sixteen times dimmer (give or take the rounding).
        let day = call(&mut c, "lighting.new_light_intensity", json!({}));
        assert_eq!(day["lights"].as_array().unwrap().len(), 4);
        assert_eq!(day["lights"][0]["kind"], "directional");
        assert_eq!(day["lights"][0]["intensity"], 3.0);
        assert_eq!(day["lights"][0]["unit"], "lux");
        let lamp = |v: &Value| v["lights"][0]["intensity"].as_f64().unwrap();
        let point_day = call(
            &mut c,
            "lighting.new_light_intensity",
            json!({"kind": "point", "distance": 2.0}),
        );
        assert_eq!(point_day["lights"][0]["unit"], "lm");
        assert!((point_day["lights"][0]["value"].as_f64().unwrap() - 1.0e6).abs() < 10.0);
        call(
            &mut c,
            "scene.set_settings",
            json!({"patch": {"environment": {"exposure_ev": 4.0}}}),
        );
        let point_night = call(
            &mut c,
            "lighting.new_light_intensity",
            json!({"kind": "point_light"}),
        );
        assert_eq!(point_night["exposure_ev"], 4.0);
        let ratio = lamp(&point_day) / lamp(&point_night);
        assert!((10.0..=24.0).contains(&ratio), "{ratio}");
        for bad in [json!({"kind": "lamp"}), json!({"distance": -1.0})] {
            let e = c
                .call("lighting.new_light_intensity", bad.clone())
                .unwrap()
                .unwrap_err();
            assert_eq!(e.code, codes::INVALID_PARAMS, "{bad}");
        }
        call(&mut c, "history.undo", json!({}));

        // Area lights and volumes are components.
        let panel = call(
            &mut c,
            "entity.create",
            json!({"name": "Panel", "components": {"transform": {}, "area_light": {"shape": "Disc", "width": 1.5, "height": 1.5}}}),
        )["id"]
            .as_u64()
            .unwrap();
        let light = call(
            &mut c,
            "component.get",
            json!({"id": panel, "component": "area_light"}),
        );
        assert_eq!(light["shape"], "Disc");
        assert_eq!(light["intensity"], 10.0);

        // Bakes need a volume; without a renderer in this host they stay queued until
        // cancelled.
        let none = c.call("lighting.bake", json!({})).unwrap().unwrap_err();
        assert_eq!(none.code, codes::INVALID_PARAMS);
        let not_volume = c
            .call("lighting.bake", json!({"id": panel}))
            .unwrap()
            .unwrap_err();
        assert_eq!(not_volume.code, codes::INVALID_PARAMS);
        let volume = call(
            &mut c,
            "entity.create",
            json!({"name": "GI", "components": {"transform": {}, "irradiance_volume": {}}}),
        )["id"]
            .as_u64()
            .unwrap();
        let queued = call(&mut c, "lighting.bake", json!({"id": volume}));
        assert_eq!(queued["state"], "queued");
        assert_eq!(queued["entity"], volume);
        assert_eq!(queued["fraction"], 0.0);
        let cancelled = call(&mut c, "lighting.cancel_bake", json!({}));
        assert_eq!(cancelled["cancelled"], true);
        assert_eq!(cancelled["state"], "cancelled");
        assert_eq!(
            call(&mut c, "lighting.cancel_bake", json!({}))["cancelled"],
            false
        );
        // Not while playing.
        call(&mut c, "play.start", json!({}));
        let playing = c.call("lighting.bake", json!({})).unwrap().unwrap_err();
        assert_eq!(playing.code, codes::INVALID_PARAMS);
        call(&mut c, "play.stop", json!({}));

        // Lightmaps need lightmapped meshes.
        let none = c
            .call("lighting.bake_lightmaps", json!({}))
            .unwrap()
            .unwrap_err();
        assert_eq!(none.code, codes::INVALID_PARAMS);
        assert!(none.message.contains("Lightmapped"), "{}", none.message);
        let report = call(&mut c, "lighting.lightmaps", json!({}));
        assert_eq!(report["path"], Value::Null);
        assert_eq!(report["lightmapped"], json!([]));
        let floor = call(
            &mut c,
            "entity.create",
            json!({"name": "Floor", "components": {"transform": {}, "mesh_renderer": {"lightmap": {"enabled": true}}}}),
        )["id"]
            .as_u64()
            .unwrap();
        let report = call(
            &mut c,
            "lighting.set_lightmap_settings",
            json!({"texels_per_meter": 16.0, "page_size": 500, "data": "scenes/old.lightmap"}),
        );
        assert_eq!(report["settings"]["texels_per_meter"], 16.0);
        assert_eq!(report["settings"]["page_size"], 512, "a power of two");
        assert_eq!(report["lightmapped"], json!([floor]));
        assert_eq!(report["stale"], json!([floor]));
        assert!(report["error"].is_string(), "the file does not exist");
        for bad in [
            json!({}),
            json!({"page": 64}),
            json!({"samples": -1}),
            json!({"data": "../x.lightmap"}),
            json!({"data": "scenes/x.png"}),
        ] {
            let e = c
                .call("lighting.set_lightmap_settings", bad.clone())
                .unwrap()
                .unwrap_err();
            assert_eq!(e.code, codes::INVALID_PARAMS, "{bad}");
        }
        // Without a renderer in this host the bake stays queued until cancelled.
        let queued = call(&mut c, "lighting.bake_lightmaps", json!({}));
        assert_eq!(
            (queued["state"].as_str(), queued["objects"].as_u64()),
            (Some("queued"), Some(1))
        );
        let cancelled = call(&mut c, "lighting.cancel_lightmap_bake", json!({}));
        assert_eq!(cancelled["cancelled"], true);
        assert_eq!(
            call(&mut c, "lighting.lightmap_status", json!({}))["state"],
            "cancelled"
        );
        let cleared = call(&mut c, "lighting.clear_lightmaps", json!({}));
        assert_eq!(cleared["cleared"], true);
        assert_eq!(cleared["path"], Value::Null);
        call(&mut c, "history.undo", json!({}));
        assert_eq!(
            call(&mut c, "lighting.lightmaps", json!({}))["path"],
            "scenes/old.lightmap"
        );
    });
}

#[test]
fn agent_validates_scene_settings_and_assigns_materials() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));

        // Enum-like numbers only take the values the renderer supports.
        for bad in [
            json!({"environment": {"msaa_samples": 3}}),
            json!({"environment": {"shadows": {"cascades": 9}}}),
            json!({"environment": {"shadows": {"resolution": 100}}}),
        ] {
            let err = c
                .call("scene.set_settings", json!({"patch": bad}))
                .unwrap()
                .unwrap_err();
            assert_eq!(err.code, codes::INVALID_PARAMS, "{bad}");
        }
        let s = call(
            &mut c,
            "scene.set_settings",
            json!({"patch": {"environment": {"msaa_samples": 4, "tonemapping": "HuePreserving"}}}),
        );
        assert_eq!(s["environment"]["msaa_samples"], 4);
        assert_eq!(s["environment"]["tonemapping"], "HuePreserving");

        // A dropped (assigned) material replaces the old inline tint in one step.
        call(
            &mut c,
            "material.create",
            json!({"path": "assets/materials/moss.material.ron", "material": {"roughness": 0.9}}),
        );
        let rock = call(
            &mut c,
            "entity.create",
            json!({"name": "Rock", "components": {
                "transform": {},
                "mesh_renderer": {"mesh": {"Primitive": "Sphere"}, "material": {
                    "base_color": [1.0, 0.25, 0.25, 1.0], "emissive": [0.5, 0.0, 0.0]
                }},
            }}),
        )["id"]
            .as_u64()
            .unwrap();
        let r = call(
            &mut c,
            "material.assign",
            json!({"id": rock, "path": "assets/materials/moss.material.ron"}),
        );
        assert_eq!(r["replaced_slots"], 0);
        let mr = call(
            &mut c,
            "component.get",
            json!({"id": rock, "component": "mesh_renderer"}),
        );
        assert_eq!(mr["material_asset"], "assets/materials/moss.material.ron");
        assert_eq!(mr["material"]["base_color"], json!([1.0, 1.0, 1.0, 1.0]));
        assert_eq!(mr["material"]["emissive"], json!([0.0, 0.0, 0.0]));
        let undone = call(&mut c, "history.undo", json!({}));
        assert_eq!(undone["undone"], "Assign material", "{undone}");
        let mr = call(
            &mut c,
            "component.get",
            json!({"id": rock, "component": "mesh_renderer"}),
        );
        assert!(mr["material_asset"].is_null());
        assert_eq!(mr["material"]["base_color"], json!([1.0, 0.25, 0.25, 1.0]));
        // Bad input.
        for bad in [
            json!({"id": rock, "path": "../outside.material.ron"}),
            json!({"id": 99999, "path": "assets/materials/moss.material.ron"}),
        ] {
            assert!(
                c.call("material.assign", bad.clone()).unwrap().is_err(),
                "{bad}"
            );
        }

        // Statistics need a renderer.
        let err = c.call("render.stats", json!({})).unwrap().unwrap_err();
        assert_eq!(err.code, codes::APP_ERROR);
    });
}

/// Calls one RPC method directly (no server), as the reviewer's probes do.
fn dispatch(core: &mut EditorCore, method: &str, params: Value) -> Result<Value, String> {
    let mut fx = ember_editor::rpc::methods::Effects::default();
    ember_editor::rpc::methods::dispatch(core, None, method, &params, &mut fx)
        .map_err(|e| format!("{e:?}"))
}

#[test]
fn scene_settings_refuse_every_non_finite_number_and_only_check_what_a_patch_changes() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    // Numbers that overflow f32 (infinity) anywhere in the settings, not
    // only in a hand-picked list of fields.
    for patch in [
        json!({"environment": {"fog": {"max_opacity": 1e300}}}),
        json!({"environment": {"fog": {"height_density": -1e300}}}),
        json!({"environment": {"grading": {"contrast": 1e300}}}),
        json!({"environment": {"grading": {"lift": [0.0, 1e300, 0.0]}}}),
        json!({"environment": {"auto_exposure": {"min_ev100": 1e300}}}),
        json!({"environment": {"ssao": {"direct_lighting": 1e300}}}),
        json!({"environment": {"sky_tint": [1e300, 1.0, 1.0]}}),
    ] {
        let r = dispatch(&mut core, "scene.set_settings", json!({"patch": patch}));
        assert!(r.is_err(), "{patch} was accepted");
    }
    assert!(core.settings.environment.fog.max_opacity.is_finite());
    assert!(core.settings.validate().is_ok());
    // The settings stay patchable.
    let s = dispatch(
        &mut core,
        "scene.set_settings",
        json!({"patch": {"environment": {"fog": {"max_opacity": 0.5}}}}),
    )
    .unwrap();
    assert_eq!(s["environment"]["fog"]["max_opacity"], 0.5);

    // A stored unsupported value (here a tile larger than its atlas) does
    // not block a patch that leaves it alone, but a patch may not add a new
    // unsupported value.
    core.settings.environment.shadows.local_atlas_resolution = 512;
    core.settings.environment.shadows.local_tile_resolution = 1024;
    dispatch(
        &mut core,
        "scene.set_settings",
        json!({"patch": {"gravity": [0.0, -1.62, 0.0]}}),
    )
    .unwrap();
    assert_eq!(core.settings.gravity.y, -1.62);
    assert!(
        dispatch(
            &mut core,
            "scene.set_settings",
            json!({"patch": {"environment": {"msaa_samples": 3}}}),
        )
        .is_err()
    );
    assert!(
        dispatch(
            &mut core,
            "scene.set_settings",
            json!({"patch": {"environment": {"shadows": {"local_tile_resolution": 2048}}}}),
        )
        .is_err(),
        "a changed value that is still invalid is refused"
    );
    dispatch(
        &mut core,
        "scene.set_settings",
        json!({"patch": {"environment": {"shadows": {"local_tile_resolution": 256}}}}),
    )
    .unwrap();
    assert!(core.settings.validate().is_ok());
}

#[test]
fn assigning_a_missing_material_changes_nothing_and_a_real_one_resets_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    let id = dispatch(
        &mut core,
        "entity.create",
        json!({"name": "Rock", "components": {"transform": {}, "mesh_renderer": {
            "mesh": {"Primitive": "Sphere"},
            "material": {"base_color": [1.0, 0.25, 0.25, 1.0]},
            "material_overrides": {"roughness": 0.25},
        }}}),
    )
    .unwrap()["id"]
        .as_u64()
        .unwrap();
    let depth = core.history.undo_len();
    for path in [
        "assets/materials/typo.material.ron",
        "assets/materials/not_a_material.txt",
    ] {
        let r = dispatch(
            &mut core,
            "material.assign",
            json!({"id": id, "path": path}),
        );
        assert!(r.is_err(), "{path}: {r:?}");
    }
    // A file that exists but is not a material is refused too.
    std::fs::create_dir_all(dir.path().join("assets/materials")).unwrap();
    std::fs::write(
        dir.path().join("assets/materials/broken.material.ron"),
        "not ron (",
    )
    .unwrap();
    assert!(
        dispatch(
            &mut core,
            "material.assign",
            json!({"id": id, "path": "assets/materials/broken.material.ron"}),
        )
        .is_err()
    );
    assert_eq!(core.history.undo_len(), depth, "nothing was recorded");
    let mr = dispatch(
        &mut core,
        "component.get",
        json!({"id": id, "component": "mesh_renderer"}),
    )
    .unwrap();
    assert_eq!(mr["material"]["base_color"], json!([1.0, 0.25, 0.25, 1.0]));
    assert!(mr["material_asset"].is_null());

    dispatch(
        &mut core,
        "material.create",
        json!({"path": "assets/materials/moss.material.ron", "material": {"roughness": 0.9}}),
    )
    .unwrap();
    dispatch(
        &mut core,
        "material.assign",
        json!({"id": id, "path": "assets/materials/moss.material.ron"}),
    )
    .unwrap();
    let mr = dispatch(
        &mut core,
        "component.get",
        json!({"id": id, "component": "mesh_renderer"}),
    )
    .unwrap();
    assert!(
        mr["material_overrides"]["roughness"].is_null(),
        "overrides reset: {mr}"
    );
    assert_eq!(mr["material"]["base_color"], json!([1.0, 1.0, 1.0, 1.0]));
    // Both resets are the one undo step.
    core.undo().unwrap();
    let mr = dispatch(
        &mut core,
        "component.get",
        json!({"id": id, "component": "mesh_renderer"}),
    )
    .unwrap();
    assert_eq!(mr["material_overrides"]["roughness"], 0.25);
    assert_eq!(mr["material"]["base_color"], json!([1.0, 0.25, 0.25, 1.0]));
}

#[test]
fn agent_adds_effects_dresses_the_player_and_fixes_a_trigger_nobody_touches() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    let glb = ember_runtime::renderer::samples::rigged_arm_glb().unwrap();
    let b64 = ember_runtime::renderer::glb::encode_base64(&glb);
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));

        // Ready-made effects.
        let presets = call(&mut c, "effects.presets", json!({}));
        let names: Vec<&str> = presets
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "Sparkles",
                "Sparkle Burst",
                "Fire",
                "Smoke",
                "Dust",
                "Magic Swirl"
            ]
        );
        assert!(presets[2]["emitter"]["rate"].as_f64().unwrap() > 0.0);
        let fire = call(
            &mut c,
            "effects.create",
            json!({"preset": "fire", "position": [1.0, 0.0, 2.0]}),
        )["id"]
            .as_u64()
            .unwrap();
        let emitter = call(
            &mut c,
            "component.get",
            json!({"id": fire, "component": "particle_emitter"}),
        );
        assert_eq!(emitter["rate"], presets[2]["emitter"]["rate"]);
        let err = c
            .call("effects.create", json!({"preset": "rain"}))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, codes::INVALID_PARAMS);
        assert!(err.message.contains("Sparkles"), "{}", err.message);

        // A model on a player character.
        call(
            &mut c,
            "asset.write",
            json!({"path": "assets/models/arm.glb", "base64": b64}),
        );
        let player = call(
            &mut c,
            "entity.create",
            json!({"name": "Hero", "components": {
                "transform": {"translation": [0.0, 1.0, 0.0]},
                "rigid_body": {"body_type": "KinematicPosition"},
                "character_controller": {},
            }}),
        )["id"]
            .as_u64()
            .unwrap();
        // A collider shape is replaced whole (a partial object would merge into the box).
        call(
            &mut c,
            "component.set",
            json!({"id": player, "component": "collider",
                   "value": {"shape": {"Capsule": {"half_height": 0.5, "radius": 0.5}}}}),
        );
        let r = call(
            &mut c,
            "character.set_model",
            json!({"id": player, "model": "assets/models/arm.glb"}),
        );
        assert_eq!(r["clips"]["idle"], "wave");
        assert_eq!(r["clips"]["walk"], "walk");
        assert_eq!(r["script"], "scripts/character_animation.spk");
        assert!(r["scale"].as_f64().unwrap() > 0.0, "{r}");
        let err = c
            .call(
                "character.set_model",
                json!({"id": fire, "model": "assets/models/arm.glb"}),
            )
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, codes::INVALID_PARAMS);

        // A lava slab level with the floor: a walking character never touches it.
        // Reported, then made to reach up.
        call(
            &mut c,
            "entity.create",
            json!({"name": "Ground", "components": {
                "transform": {"scale": [20.0, 1.0, 20.0]},
                "rigid_body": {"body_type": "Fixed"},
                "collider": {"shape": {"Box": {"half_extents": [0.5, 0.01, 0.5]}}},
            }}),
        );
        let lava = call(
            &mut c,
            "entity.create",
            json!({"name": "Lava", "components": {
                "transform": {"translation": [4.0, 0.005, 0.0], "scale": [3.0, 0.01, 3.0]},
                "collider": {"is_sensor": true},
            }}),
        )["id"]
            .as_u64()
            .unwrap();
        let problems = call(&mut c, "triggers.check", json!({}));
        assert_eq!(problems.as_array().unwrap().len(), 1, "{problems}");
        assert_eq!(problems[0]["id"], lava);
        assert_eq!(problems[0]["kind"], "under_feet");
        assert_eq!(problems[0]["fixable"], true);
        assert_eq!(problems[0]["never_fires"], true);
        let r = call(&mut c, "triggers.reach_up", json!({"id": lava}));
        assert_eq!(r["changed"], true);
        assert_eq!(call(&mut c, "triggers.check", json!({})), json!([]));
        let r = call(&mut c, "triggers.reach_up", json!({"id": lava}));
        assert_eq!(r["changed"], false, "already reaches up");
        for bad in [json!({"id": lava, "height": -1.0}), json!({"id": 99999})] {
            let err = c.call("triggers.reach_up", bad).unwrap().unwrap_err();
            assert_eq!(err.code, codes::INVALID_PARAMS);
        }
        call(&mut c, "history.undo", json!({}));
        assert_eq!(
            call(&mut c, "triggers.check", json!({}))
                .as_array()
                .unwrap()
                .len(),
            1,
            "undone"
        );
        call(&mut c, "triggers.reach_up", json!({"id": lava}));
        // Turned on its side (its own Z points down): measured by its real shape, and
        // made to reach up along the axis that points up.
        let side = call(
            &mut c,
            "entity.create",
            json!({"name": "Side Lava", "components": {
                "transform": {"translation": [-4.0, 0.005, 0.0],
                              "rotation": [std::f32::consts::FRAC_1_SQRT_2, 0.0, 0.0,
                                           std::f32::consts::FRAC_1_SQRT_2],
                              "scale": [3.0, 3.0, 0.01]},
                "collider": {"is_sensor": true},
            }}),
        )["id"]
            .as_u64()
            .unwrap();
        let problems = call(&mut c, "triggers.check", json!({}));
        assert_eq!(problems.as_array().unwrap().len(), 1, "{problems}");
        assert_eq!(problems[0]["id"], side);
        let r = call(&mut c, "triggers.reach_up", json!({"id": side}));
        assert_eq!(r["changed"], true);
        assert_eq!(call(&mut c, "triggers.check", json!({})), json!([]));
        call(&mut c, "entity.delete", json!({"id": side}));
        // A round pad over the seam of two floor tiles: the tiles are one floor, and the
        // pad reaches up by growing its height. A capsule lying flat cannot.
        let east = call(
            &mut c,
            "entity.create",
            json!({"name": "Ground East", "components": {
                "transform": {"translation": [12.0, 0.0, 0.0], "scale": [4.0, 1.0, 20.0]},
                "rigid_body": {"body_type": "Fixed"},
                "collider": {"shape": {"Box": {"half_extents": [0.5, 0.01, 0.5]}}},
            }}),
        )["id"]
            .as_u64()
            .unwrap();
        // (A collider of another shape is set whole: patches merge into the default box.)
        let round = |c: &mut RpcClient, name: &str, transform: Value, shape: Value| {
            let id = call(
                c,
                "entity.create",
                json!({"name": name, "components": {"transform": transform}}),
            )["id"]
                .as_u64()
                .unwrap();
            call(
                c,
                "component.set",
                json!({"id": id, "component": "collider",
                       "value": {"is_sensor": true, "shape": shape}}),
            );
            id
        };
        let pad = round(
            &mut c,
            "Pad",
            json!({"translation": [10.0, 0.015, 0.0]}),
            json!({"Cylinder": {"half_height": 0.005, "radius": 1.0}}),
        );
        let problems = call(&mut c, "triggers.check", json!({}));
        assert_eq!(problems.as_array().unwrap().len(), 1, "{problems}");
        assert_eq!(problems[0]["id"], pad);
        assert_eq!(problems[0]["fixable"], true);
        let r = call(&mut c, "triggers.reach_up", json!({"id": pad}));
        assert_eq!(r["changed"], true);
        assert_eq!(call(&mut c, "triggers.check", json!({})), json!([]));
        let shape =
            &call(&mut c, "entity.get", json!({"id": pad}))["collider"]["shape"]["Cylinder"];
        assert!(shape["half_height"].as_f64().unwrap() > 0.1, "{shape}");
        let log = round(
            &mut c,
            "Log",
            json!({"translation": [10.0, -0.28, 5.0],
                   "rotation": [0.0, 0.0, std::f32::consts::FRAC_1_SQRT_2,
                                std::f32::consts::FRAC_1_SQRT_2]}),
            json!({"Capsule": {"half_height": 1.0, "radius": 0.3}}),
        );
        let problems = call(&mut c, "triggers.check", json!({}));
        assert_eq!(problems[0]["id"], log, "{problems}");
        assert_eq!(problems[0]["fixable"], false);
        let err = c
            .call("triggers.reach_up", json!({"id": log}))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, codes::INVALID_PARAMS);
        for id in [log, pad, east] {
            call(&mut c, "entity.delete", json!({"id": id}));
        }

        // A hazard on the lava while nothing is tagged `player`: it never hurts anyone.
        call(
            &mut c,
            "script.write",
            json!({"path": "scripts/lava.spk",
                   "source": include_str!("../templates/scripts/hazard.spk")}),
        );
        let r = call(
            &mut c,
            "script.attach",
            json!({"id": lava, "path": "scripts/lava.spk"}),
        );
        assert_eq!(r["tags_added"], json!([]));
        let problems = call(&mut c, "triggers.check", json!({}));
        assert_eq!(problems[0]["kind"], "no_target", "{problems}");
        assert_eq!(problems[0]["fixable"], false);
        // Attaching the Player controller template tags the hero: fixed.
        call(
            &mut c,
            "script.write",
            json!({"path": "scripts/hero.spk",
                   "source": include_str!("../templates/scripts/player_controller.spk")}),
        );
        let r = call(
            &mut c,
            "script.attach",
            json!({"id": player, "path": "scripts/hero.spk"}),
        );
        assert_eq!(r["tags_added"], json!(["player"]));
        assert_eq!(call(&mut c, "triggers.check", json!({})), json!([]));
        for bad in [
            json!({"id": 99999, "path": "scripts/hero.spk"}),
            json!({"id": player, "path": "../outside.spk"}),
            json!({"id": player}),
        ] {
            let err = c.call("script.attach", bad).unwrap().unwrap_err();
            assert_eq!(err.code, codes::INVALID_PARAMS);
        }
        // A platform on a Static body with a script that moves it: reported, then fixed.
        let slab = call(
            &mut c,
            "entity.create",
            json!({"name": "Slab", "components": {
                "rigid_body": {"body_type": "Fixed"}, "collider": {}}}),
        )["id"]
            .as_u64()
            .unwrap();
        call(
            &mut c,
            "script.write",
            json!({"path": "scripts/slide.spk",
                   "source": "fn on_update(dt: float) { self.position.x += dt }\n"}),
        );
        let r = call(
            &mut c,
            "script.attach",
            json!({"id": slab, "path": "scripts/slide.spk"}),
        );
        assert_eq!(r["body_type"], Value::Null, "not a template: left alone");
        let movers = call(&mut c, "physics.static_movers", json!({}));
        assert_eq!(movers.as_array().unwrap().len(), 1, "{movers}");
        assert_eq!(movers[0]["id"], json!(slab));
        assert_eq!(movers[0]["body"], "fixed");
        let r = call(&mut c, "physics.make_kinematic", json!({"id": slab}));
        assert_eq!(r["changed"], true);
        assert_eq!(call(&mut c, "physics.static_movers", json!({})), json!([]));
        assert_eq!(
            call(&mut c, "physics.make_kinematic", json!({"id": slab}))["changed"],
            false
        );
        // The Moving platform template sets the body itself.
        let lift = call(
            &mut c,
            "entity.create",
            json!({"name": "Lift", "components": {
                "rigid_body": {"body_type": "Fixed"}, "collider": {}}}),
        )["id"]
            .as_u64()
            .unwrap();
        call(
            &mut c,
            "script.write",
            json!({"path": "scripts/lift.spk",
                   "source": include_str!("../templates/scripts/moving_platform.spk")}),
        );
        let r = call(
            &mut c,
            "script.attach",
            json!({"id": lift, "path": "scripts/lift.spk"}),
        );
        assert_eq!(r["body_type"], "kinematic_position");
        // Leave the scene as it was for the rest of the scenario.
        for _ in 0..5 {
            call(&mut c, "history.undo", json!({}));
        }
        // Now a tagged moving body could wear a model too; an untagged one cannot.
        let crate_ = call(
            &mut c,
            "entity.create",
            json!({"name": "Crate", "components": {"rigid_body": {}}}),
        )["id"]
            .as_u64()
            .unwrap();
        let err = c
            .call(
                "character.set_model",
                json!({"id": crate_, "model": "assets/models/arm.glb"}),
            )
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, codes::INVALID_PARAMS);
    });
}

#[test]
fn agent_profiles_play_mode_frames() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    dispatch(
        &mut core,
        "script.write",
        json!({"path": "scripts/spin.spk", "source": "fn step(dt: float) -> vec3 {\n    return vec3(dt, 0, 0)\n}\nfn on_update(dt: float) {\n    self.position = self.position + step(dt)\n}\n"}),
    )
    .unwrap();
    dispatch(
        &mut core,
        "entity.create",
        json!({"name": "Spinner", "components": {"script": {"path": "scripts/spin.spk"}}}),
    )
    .unwrap();
    // Nothing to stop yet.
    assert!(dispatch(&mut core, "profiler.stop", json!({})).is_err());
    dispatch(&mut core, "play.start", json!({})).unwrap();
    dispatch(&mut core, "profiler.start", json!({"frames": 1000})).unwrap();
    dispatch(&mut core, "play.step", json!({"frames": 12})).unwrap();
    let out = dispatch(
        &mut core,
        "profiler.stop",
        json!({"path": "profiles/run.json", "skip": 2}),
    )
    .unwrap();
    // Other tests in this process may end frames too; at least ours are there.
    assert!(out["frames"].as_u64().unwrap() >= 10, "{out}");
    let trace = std::path::PathBuf::from(out["trace"].as_str().unwrap());
    assert_eq!(trace, dir.path().join("profiles").join("run.json"));
    let json: Value = serde_json::from_slice(&std::fs::read(&trace).unwrap()).unwrap();
    assert!(json["traceEvents"].as_array().unwrap().len() > 10);
    let text = std::fs::read_to_string(out["summary_path"].as_str().unwrap()).unwrap();
    assert!(text.contains("scripts"), "{text}");
    let rows = out["summary"].as_array().unwrap();
    for name in [
        "frame",
        "simulation",
        "scripts",
        "sim: physics",
        "physics: sync",
        "physics: rapier step",
        "physics: write back",
    ] {
        let row = rows
            .iter()
            .find(|r| r["name"] == name)
            .unwrap_or_else(|| panic!("{name} missing from {out}"));
        assert!(row["avg"].as_f64().unwrap() >= 0.0);
    }
    // Paths are confined to the project unless absolute.
    dispatch(&mut core, "profiler.start", json!({})).unwrap();
    assert!(
        dispatch(
            &mut core,
            "profiler.stop",
            json!({"path": "../escape.json"})
        )
        .is_err()
    );

    // Recording like the Profiler window: a rolling capture inspected
    // while it runs, with every Spark function timed.
    let status = dispatch(&mut core, "profiler.record", json!({"deep": true})).unwrap();
    assert_eq!(status["recording"], true, "{status}");
    assert_eq!(status["deep"], true);
    assert!(dispatch(&mut core, "profiler.record", json!({"deep": "yes"})).is_err());
    assert_eq!(status["target"], "play_mode", "{status}");
    assert!(dispatch(&mut core, "profiler.record", json!({"target": "gpu"})).is_err());
    assert!(status["skipped"].is_u64(), "{status}");
    dispatch(&mut core, "play.step", json!({"frames": 6})).unwrap();
    let status = dispatch(&mut core, "profiler.status", json!({})).unwrap();
    assert!(status["frames"].as_u64().unwrap() >= 6, "{status}");
    let frames = dispatch(&mut core, "profiler.frames", json!({"last": 4})).unwrap();
    let frames = frames.as_array().unwrap();
    assert_eq!(frames.len(), 4);
    let last = &frames[3];
    assert!(last["frame_ms"].as_f64().unwrap() >= 0.0);
    assert!(
        last["categories"]["scripts"].as_f64().unwrap() >= 0.0,
        "{last}"
    );
    assert!(
        last["counters"]["entities"].as_f64().unwrap() >= 1.0,
        "{last}"
    );
    assert!(last["counters"]["physics bodies"].is_number(), "{last}");
    // The call tree of the newest frame: the hook under `scripts`, the
    // helper it called under the hook.
    let frame = dispatch(&mut core, "profiler.frame", json!({})).unwrap();
    assert_eq!(frame["index"], last["index"]);
    fn find<'a>(nodes: &'a Value, name: &str) -> Option<&'a Value> {
        nodes.as_array()?.iter().find_map(|n| {
            if n["name"] == name {
                Some(n)
            } else {
                find(&n["children"], name)
            }
        })
    }
    let hook = find(&frame["tree"], "scripts/spin.spk::on_update")
        .unwrap_or_else(|| panic!("no hook in {frame}"));
    let helper = find(&hook["children"], "scripts/spin.spk::step")
        .unwrap_or_else(|| panic!("no helper under {hook}"));
    assert!(helper["total_ms"].as_f64().unwrap() <= hook["total_ms"].as_f64().unwrap());
    let index = frames[0]["index"].as_u64().unwrap();
    let older = dispatch(&mut core, "profiler.frame", json!({"index": index})).unwrap();
    assert_eq!(older["index"], index);
    assert!(dispatch(&mut core, "profiler.frame", json!({"index": u64::MAX})).is_err());
    let spots = dispatch(&mut core, "profiler.hotspots", json!({"limit": 50})).unwrap();
    let spots = spots.as_array().unwrap();
    assert!(spots.len() <= 50);
    assert!(
        spots.iter().any(|s| s["name"] == "scripts/spin.spk::step"),
        "{spots:?}"
    );
    // Broken down by entity, the hook rows name the entity that ran them.
    let per = dispatch(&mut core, "profiler.frame", json!({"by_entity": true})).unwrap();
    let hook = find(&per["tree"], "scripts/spin.spk::on_update")
        .unwrap_or_else(|| panic!("no hook in {per}"));
    assert!(hook["entity"].as_u64().is_some_and(|e| e > 0), "{hook}");
    let spots = dispatch(
        &mut core,
        "profiler.hotspots",
        json!({"by_entity": true, "limit": 50}),
    )
    .unwrap();
    assert!(
        spots
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "scripts/spin.spk::on_update" && s["entity"].is_u64()),
        "{spots}"
    );
    let out = dispatch(
        &mut core,
        "profiler.export",
        json!({"path": "profiles/live.json"}),
    )
    .unwrap();
    let trace: Value =
        serde_json::from_slice(&std::fs::read(out["trace"].as_str().unwrap()).unwrap()).unwrap();
    assert!(
        trace["traceEvents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["name"] == "scripts/spin.spk::step")
    );
    assert!(dispatch(&mut core, "profiler.export", json!({"path": "../x.json"})).is_err());
    let status = dispatch(&mut core, "profiler.record", json!({"on": false})).unwrap();
    assert_eq!(status["recording"], false);
    assert_eq!(status["deep"], false);
    assert!(
        status["frames"].as_u64().unwrap() >= 6,
        "frames stay for inspection"
    );
}

#[test]
fn agent_changes_editor_preferences() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(&dir.path().join("game"), true).unwrap();
    core.set_audio_enabled(false);
    let prefs_path = dir.path().join("config/editor_prefs.json");
    core.prefs_path = Some(prefs_path.clone());
    // Another editor's change, made before the agent's: it must survive.
    std::fs::create_dir_all(prefs_path.parent().unwrap()).unwrap();
    std::fs::write(
        &prefs_path,
        r#"{"ui_scale": 1.5, "recent_projects": ["/x"]}"#,
    )
    .unwrap();
    serve(&mut core, |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));
        let r = call(
            &mut c,
            "prefs.set",
            json!({"values": {"camera_speed": 3.0}}),
        );
        assert_eq!(r["changed"], json!(["camera_speed"]));
        let r = call(
            &mut c,
            "prefs.bind",
            json!({"command": "debug_pause", "keys": ["B"]}),
        );
        assert!(r["warnings"][0].as_str().unwrap().contains("Pause Scripts"));
        let r = call(&mut c, "prefs.get", json!({}));
        assert_eq!(r["prefs"]["ui_scale"], json!(1.5));
        assert_eq!(r["prefs"]["recent_projects"], json!(["/x"]));
        assert_eq!(r["prefs"]["camera_speed"], json!(3.0));
        assert_eq!(
            r["prefs"]["keymap"]["overrides"]["debug_pause"],
            json!(["B"])
        );
        let e = c
            .call("prefs.set", json!({"values": {"no_such_setting": 1}}))
            .unwrap()
            .unwrap_err();
        assert_eq!(e.code, codes::INVALID_PARAMS);
        let r = call(&mut c, "prefs.external_editors", json!({}));
        assert!(r["presets"].as_array().unwrap().len() >= 5);
    });
}

#[test]
fn agent_runs_several_scripts_and_wires_signals() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));
        for (path, source) in [
            (
                "scripts/switch.spk",
                "signal pressed(by: entity)\nvar done = false\nfn on_update(dt: float) {\n    if not done {\n        done = true\n        pressed.emit(self)\n    }\n}\n",
            ),
            (
                "scripts/lamp.spk",
                "export var level: int = 0\nexport var presser: entity\npub fn power(by: entity, amount: int) {\n    level += amount\n    presser = by\n}\n",
            ),
            ("scripts/glow.spk", "export var glow: float = 0.5\n"),
        ] {
            call(
                &mut c,
                "script.write",
                json!({"path": path, "source": source}),
            );
        }
        let make = |c: &mut RpcClient, name: &str| {
            call(c, "entity.create", json!({"name": name}))["id"]
                .as_u64()
                .unwrap()
        };
        let switch = make(&mut c, "Switch");
        let lamp = make(&mut c, "Lamp");
        assert_eq!(
            call(
                &mut c,
                "script.add",
                json!({"id": switch, "path": "scripts/switch.spk"})
            )["index"],
            0
        );
        call(
            &mut c,
            "script.add",
            json!({"id": lamp, "path": "scripts/lamp.spk"}),
        );
        let r = call(
            &mut c,
            "script.add",
            json!({"id": lamp, "path": "scripts/glow.spk"}),
        );
        assert_eq!(r["index"], 1);
        let list = call(&mut c, "script.list", json!({"id": lamp}));
        assert_eq!(list[0]["path"], "scripts/lamp.spk");
        assert_eq!(list[1]["path"], "scripts/glow.spk");
        assert_eq!(list[1]["enabled"], true);
        // Glow runs first from now on.
        call(
            &mut c,
            "script.move",
            json!({"id": lamp, "from": 1, "to": 0}),
        );
        assert_eq!(
            call(&mut c, "script.list", json!({"id": lamp}))[0]["path"],
            "scripts/glow.spk"
        );

        let i = call(
            &mut c,
            "script.interface",
            json!({"path": "scripts/lamp.spk"}),
        );
        assert_eq!(i["functions"][0]["name"], "power");
        assert_eq!(
            i["functions"][0]["params"][1],
            json!({"name": "amount", "type": "int"})
        );
        assert_eq!(i["variables"][0]["exported"], true);
        let i = call(
            &mut c,
            "script.interface",
            json!({"path": "scripts/switch.spk"}),
        );
        assert_eq!(i["signals"][0]["name"], "pressed");

        let fns = call(
            &mut c,
            "signal.functions",
            json!({"id": switch, "signal": "pressed", "target": lamp}),
        );
        assert_eq!(fns[0]["function"], "power");
        assert_eq!(fns[0]["takes_signal_values"], true);
        assert_eq!(fns[0]["signature"], "(by: entity, amount: int)");

        for bad in [
            json!({"id": switch, "signal": "pressed", "target": lamp, "function": "nope"}),
            json!({"id": switch, "signal": "pressed", "target": lamp, "function": "power", "args": ["x"]}),
            json!({"id": switch, "signal": "pressed", "target": lamp, "function": "power", "args": [1, 2, 3]}),
            json!({"id": switch, "signal": "nah", "target": lamp, "function": "power", "args": [1]}),
            json!({"id": switch, "index": 4, "signal": "pressed", "target": lamp, "function": "power", "args": [1]}),
            json!({"id": switch, "signal": "pressed", "target": 99999, "function": "power", "args": [1]}),
        ] {
            let err = c.call("signal.connect", bad.clone()).unwrap().unwrap_err();
            assert_eq!(err.code, codes::INVALID_PARAMS, "{bad}: {err:?}");
        }
        let r = call(
            &mut c,
            "signal.connect",
            json!({"id": switch, "signal": "pressed", "target": lamp, "function": "power", "args": [3]}),
        );
        assert_eq!(r["connection"], 0);
        let list = call(&mut c, "script.list", json!({"id": switch}));
        assert_eq!(list[0]["connections"][0]["args"], json!([3]));
        assert_eq!(list[0]["problems"], json!([]));
        assert_eq!(call(&mut c, "signal.problems", json!({})), json!([]));

        // Played: the switch's signal runs the lamp's function.
        call(&mut c, "play.start", json!({}));
        call(&mut c, "play.step", json!({"frames": 3}));
        let fields = call(&mut c, "script.fields", json!({"id": lamp, "index": 1}));
        assert_eq!(fields["level"], 3);
        assert_eq!(fields["presser"], json!({"entity": switch}));
        let glow = call(&mut c, "script.fields", json!({"id": lamp, "index": 0}));
        assert_eq!(glow.get("level"), None, "each script has its own fields");
        call(
            &mut c,
            "script.set_field",
            json!({"id": lamp, "index": 0, "name": "glow", "value": 2.0}),
        );
        assert_eq!(
            call(&mut c, "script.fields", json!({"id": lamp, "index": 0}))["glow"],
            2.0
        );
        let s = call(&mut c, "debug.signals", json!({}));
        assert_eq!(s["recent"][0]["signal"], "pressed");
        assert_eq!(s["recent"][0]["function"], "power");
        assert_eq!(s["recent"][0]["editor"], true);
        assert_eq!(s["recent"][0]["target"], json!(lamp));
        call(&mut c, "play.stop", json!({}));
        assert!(c.call("debug.signals", json!({})).unwrap().is_err());

        // The lamp loses its function: the connection is reported.
        call(
            &mut c,
            "script.write",
            json!({"path": "scripts/lamp.spk", "source": "export var level: int = 0\n"}),
        );
        let problems = call(&mut c, "signal.problems", json!({}));
        assert_eq!(problems.as_array().unwrap().len(), 1, "{problems}");
        assert_eq!(problems[0]["id"], json!(switch));
        assert_eq!(problems[0]["signal"], "pressed");
        assert!(problems[0]["message"].as_str().unwrap().contains("power"));
        call(
            &mut c,
            "signal.disconnect",
            json!({"id": switch, "connection": 0}),
        );
        assert_eq!(call(&mut c, "signal.problems", json!({})), json!([]));

        call(
            &mut c,
            "script.set_enabled",
            json!({"id": lamp, "index": 0, "enabled": false}),
        );
        assert_eq!(
            call(&mut c, "script.list", json!({"id": lamp}))[0]["enabled"],
            false
        );
        call(&mut c, "script.remove", json!({"id": lamp, "index": 0}));
        let list = call(&mut c, "script.list", json!({"id": lamp}));
        assert_eq!(list.as_array().unwrap().len(), 1);
        assert_eq!(list[0]["path"], "scripts/lamp.spk");
        let err = c
            .call("script.remove", json!({"id": lamp, "index": 3}))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, codes::INVALID_PARAMS);
        call(&mut c, "history.undo", json!({}));
        assert_eq!(
            call(&mut c, "script.list", json!({"id": lamp}))
                .as_array()
                .unwrap()
                .len(),
            2
        );
    });
}

#[test]
fn project_settings_cover_icon_publisher_window_and_splash() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(256, 256, image::Rgba([250, 120, 20, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    std::fs::create_dir_all(dir.path().join("assets")).unwrap();
    std::fs::write(dir.path().join("assets/icon.png"), &png).unwrap();
    let before = dispatch(&mut core, "project.settings", json!({})).unwrap();
    assert_eq!(before["window"]["mode"], "Windowed");
    assert_eq!(before["splash"]["made_with_ember"], false);
    let r = dispatch(
        &mut core,
        "project.set_settings",
        json!({
            "name": "Slime Quest",
            "icon": "assets/icon.png",
            "company": "Slime Studio",
            "copyright": "© 2026 Slime Studio",
            "window": {"mode": "Borderless", "width": 1920, "height": 1080, "run_in_background": false},
            "splash": {"made_with_ember": true, "seconds": 2.5},
        }),
    )
    .unwrap();
    assert_eq!(r["changed"], true);
    assert_eq!(r["icon"], "assets/icon.png");
    assert_eq!(r["window"]["mode"], "Borderless");
    assert_eq!(r["window"]["run_in_background"], false);
    assert_eq!(r["splash"]["seconds"], 2.5);
    let m = ember_runtime::core::project::ProjectManifest::load(dir.path()).unwrap();
    assert_eq!(m.player.company, "Slime Studio");
    assert_eq!(m.window.title, "Slime Quest");
    // Bad values are refused with the reason, and nothing changes.
    for (params, want) in [
        (json!({"icon": "assets/none.png"}), "icon"),
        (json!({"window": {"width": 10}}), "width"),
        (json!({"window": {"mode": "huge"}}), "window.mode"),
        (json!({"splash": {"seconds": 99}}), "seconds"),
    ] {
        let e = dispatch(&mut core, "project.set_settings", params.clone()).unwrap_err();
        assert!(e.contains(want), "{params}: {e}");
    }
    let again = dispatch(&mut core, "project.settings", json!({})).unwrap();
    r.as_object()
        .unwrap()
        .iter()
        .filter(|(k, _)| *k != "changed")
        .for_each(|(k, v)| assert_eq!(&again[k], v, "{k}"));
}

#[test]
fn itch_status_reports_butler_and_the_upload_command() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    let s = dispatch(&mut core, "export.itch_status", json!({})).unwrap();
    // Whether butler is installed depends on the machine; the shape does not.
    assert!(s["installed"].is_boolean() && s["logged_in"].is_boolean());
    assert_eq!(
        s["ready"],
        s["installed"].as_bool().unwrap() && s["logged_in"].as_bool().unwrap()
    );
    let s = dispatch(
        &mut core,
        "export.itch_status",
        json!({"target": "linux", "project": "Me/My-Game", "folder": "/out/linux"}),
    )
    .unwrap();
    assert_eq!(s["channel"], "linux");
    let cmd: Vec<&str> = s["command"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(&cmd[..3], ["push", "/out/linux", "me/my-game:linux"]);
    assert_eq!(cmd[3], "--userversion");
    for bad in [
        json!({"target": "amiga"}),
        json!({"target": "linux", "project": "nope", "folder": "/x"}),
    ] {
        assert!(dispatch(&mut core, "export.itch_status", bad).is_err());
    }
}

/// An agent lights one level for day and night with lighting scenarios: the scenarios
/// keep their own sun and exposure, switching is one undo step, bad names are refused
/// and switching while playing changes only the game.
#[test]
fn agent_lights_a_scene_for_day_and_night() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));
        let none = call(&mut c, "lighting.scenarios", json!({}));
        assert_eq!(none["active"], Value::Null);
        assert_eq!(none["scenarios"], json!([]));
        let sun = call(
            &mut c,
            "entity.create",
            json!({"name": "Sun", "components": {"transform": {}, "directional_light": {}}}),
        )["id"]
            .as_u64()
            .unwrap();
        let intensity = |c: &mut RpcClient| {
            call(
                c,
                "component.get",
                json!({"id": sun, "component": "directional_light"}),
            )["intensity"]
                .as_f64()
                .unwrap()
        };
        let exposure = |c: &mut RpcClient| {
            call(c, "scene.get", json!({}))["settings"]["environment"]["exposure_ev"]
                .as_f64()
                .unwrap()
        };
        call(&mut c, "lighting.scenario_add", json!({"name": "Day"}));
        let s = call(&mut c, "lighting.scenario_add", json!({"name": "Night"}));
        assert_eq!(s["active"], "Night");
        assert_eq!(s["scenarios"][0]["name"], "Day");
        assert!(s["scenarios"][0]["lights"].as_u64().unwrap() >= 1, "{s}");
        // Make the night.
        call(
            &mut c,
            "component.patch",
            json!({"id": sun, "component": "directional_light", "value": {"intensity": 0.05}}),
        );
        call(
            &mut c,
            "scene.set_settings",
            json!({"patch": {"environment": {"exposure_ev": 3.0}}}),
        );
        let day = call(&mut c, "lighting.scenario_switch", json!({"name": "Day"}));
        assert_eq!(day["active"], "Day");
        assert_eq!(intensity(&mut c), 3.0);
        assert_ne!(exposure(&mut c), 3.0);
        call(&mut c, "lighting.scenario_switch", json!({"name": "Night"}));
        assert!((intensity(&mut c) - 0.05).abs() < 1e-6);
        assert_eq!(exposure(&mut c), 3.0);
        call(&mut c, "history.undo", json!({}));
        assert_eq!(
            call(&mut c, "lighting.scenarios", json!({}))["active"],
            "Day",
            "a switch is one undo step"
        );
        assert_eq!(intensity(&mut c), 3.0);
        for (method, bad) in [
            ("lighting.scenario_switch", json!({"name": "Noon"})),
            ("lighting.scenario_switch", json!({})),
            ("lighting.scenario_add", json!({"name": ""})),
            ("lighting.scenario_add", json!({"name": "night"})),
            ("lighting.scenario_add", json!({"name": "a/b"})),
            ("lighting.scenario_remove", json!({"name": "Day"})),
            (
                "lighting.scenario_rename",
                json!({"name": "Day", "new_name": "Night"}),
            ),
        ] {
            let e = c.call(method, bad.clone()).unwrap().unwrap_err();
            assert_eq!(e.code, codes::INVALID_PARAMS, "{method} {bad}");
        }
        let renamed = call(
            &mut c,
            "lighting.scenario_rename",
            json!({"name": "Day", "new_name": "Noon"}),
        );
        assert_eq!(renamed["active"], "Noon");

        // While playing, switching lights the game only.
        call(&mut c, "play.start", json!({}));
        call(&mut c, "lighting.scenario_switch", json!({"name": "Night"}));
        assert_eq!(
            call(&mut c, "lighting.scenarios", json!({}))["active"],
            "Night"
        );
        call(&mut c, "play.stop", json!({}));
        assert_eq!(
            call(&mut c, "lighting.scenarios", json!({}))["active"],
            "Noon"
        );
        assert_eq!(intensity(&mut c), 3.0);
        call(&mut c, "lighting.scenario_remove", json!({"name": "Night"}));
        let last = call(&mut c, "lighting.scenario_remove", json!({"name": "Noon"}));
        assert_eq!(last["scenarios"], json!([]));
        assert_eq!(intensity(&mut c), 3.0, "the scene keeps its lighting");

        // Dynamic GI for the whole level in one call, then a quality preset.
        let gi = call(&mut c, "lighting.dynamic_gi", json!({}));
        assert_eq!(gi["quality"], "medium");
        assert_eq!(gi["volumes"], json!([]));
        call(
            &mut c,
            "entity.create",
            json!({"name": "Floor", "components": {"transform": {"scale": [20.0, 1.0, 20.0]}, "mesh_renderer": {}}}),
        );
        let gi = call(
            &mut c,
            "lighting.dynamic_gi",
            json!({"add_volume": true, "quality": "low"}),
        );
        let volume = gi["added"].as_u64().expect("a volume was added");
        assert_eq!(gi["quality"], "low");
        assert_eq!(gi["settings"]["probes_per_frame"], 256);
        assert_eq!(gi["volumes"][0]["id"], volume);
        let v = call(
            &mut c,
            "component.get",
            json!({"id": volume, "component": "irradiance_volume"}),
        );
        assert_eq!(
            v["update"], "OnLightChange",
            "Low relights after light changes only"
        );
        let gi = call(&mut c, "lighting.dynamic_gi", json!({"quality": "high"}));
        assert_eq!(gi["quality"], "high");
        assert_eq!(gi["added"], Value::Null);
        let v = call(
            &mut c,
            "component.get",
            json!({"id": volume, "component": "irradiance_volume"}),
        );
        assert_eq!(v["bounces"], 3);
        assert_eq!(v["update"], "Realtime");
        for bad in [json!({"quality": "ultra"}), json!({"add_volume": "yes"})] {
            let e = c
                .call("lighting.dynamic_gi", bad.clone())
                .unwrap()
                .unwrap_err();
            assert_eq!(e.code, codes::INVALID_PARAMS, "{bad}");
        }
    });
}

#[test]
fn the_game_view_size_reaches_the_game_over_rpc() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    serve(&mut core, move |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));
        let r = call(&mut c, "play.resolution", json!({}));
        assert_eq!(r["resolution"], "free");
        assert!(r["presets"].as_array().unwrap().len() >= 6);
        assert_eq!(r["screen"], Value::Null, "not playing");
        let r = call(&mut c, "play.resolution", json!({"resolution": "4:3"}));
        assert_eq!(r["label"], "4:3");
        // The game sees it from its first frame.
        call(&mut c, "play.start", json!({}));
        let r = call(&mut c, "play.resolution", json!({}));
        assert_eq!(r["screen"], json!([960.0, 720.0]));
        // Changed while playing.
        let r = call(
            &mut c,
            "play.resolution",
            json!({"resolution": "1920x1080"}),
        );
        assert_eq!(r["screen"], json!([1920.0, 1080.0]));
        assert_eq!(r["label"], "1920×1080 (Full HD)");
        let err = c
            .call("play.resolution", json!({"resolution": "0:3"}))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, codes::INVALID_PARAMS);
        call(&mut c, "play.stop", json!({}));
    });
}
