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

/// Runs `client` on a thread while this thread serves requests for `core`.
fn serve<T: Send + 'static>(
    core: &mut EditorCore,
    client: impl FnOnce(SessionInfo) -> T + Send + 'static,
) -> T {
    let server = start_server(&core.project_dir, 0, true).unwrap();
    let info: SessionInfo =
        serde_json::from_str(&std::fs::read_to_string(session_file(&core.project_dir)).unwrap())
            .unwrap();
    assert_eq!(info.port, server.addr().port());
    let mut capture = HeadlessCapture::new().ok();
    let handle = std::thread::spawn(move || client(info));
    while !handle.is_finished() {
        pump_requests(
            core,
            &server,
            capture.as_mut().map(|c| c as &mut dyn FrameCapture),
        );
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
fn agent_builds_and_plays_a_game() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    let project = dir.path().to_path_buf();

    let screenshot_ok = serve(&mut core, move |info| {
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
        screenshot_ok
    });
    // The scene on disk contains the paddle with its script.
    let text = std::fs::read_to_string(dir.path().join("scenes/main.scene.ron")).unwrap();
    assert!(text.contains("Paddle") && text.contains("scripts/paddle.spk"));
    if !screenshot_ok {
        eprintln!("note: no GPU adapter, screenshot path not exercised");
    }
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
