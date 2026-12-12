//! End-to-end: the sandbox's example editor plugins driven over JSON-RPC,
//! as an automation client (or a user through the menus) would: the ring
//! tool spawns a ring as one undo step, the Door Tools inspector button
//! opens the door, a broken plugin is stopped without touching the scene,
//! and disabling a plugin is remembered.

use std::path::Path;
use std::time::Duration;

use ember_editor::core::EditorCore;
use ember_editor::host::{pump_requests, remove_session, session_file, start_server};
use ember_editor::rpc::{RpcClient, SessionInfo};
use serde_json::{Value, json};

fn serve<T: Send + 'static>(
    core: &mut EditorCore,
    client: impl FnOnce(SessionInfo) -> T + Send + 'static,
) -> T {
    let server = start_server(&core.project_dir, 0, true).unwrap();
    let info: SessionInfo =
        serde_json::from_str(&std::fs::read_to_string(session_file(&core.project_dir)).unwrap())
            .unwrap();
    let handle = std::thread::spawn(move || client(info));
    while !handle.is_finished() {
        pump_requests(core, &server, None);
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

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let name = e.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &to.join(name));
        } else {
            std::fs::copy(e.path(), to.join(name)).unwrap();
        }
    }
}

fn sandbox_copy() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox");
    copy_dir(&sandbox, dir.path());
    dir
}

#[test]
fn the_sandbox_example_plugins_work_end_to_end() {
    let dir = sandbox_copy();
    let mut core = EditorCore::open(dir.path(), false).unwrap();
    core.set_audio_enabled(false);
    serve(&mut core, |info| {
        let mut c = RpcClient::connect(info.port).unwrap();
        call(&mut c, "session.auth", json!({"token": info.token}));
        let list = call(&mut c, "plugin.list", json!({}));
        let names: Vec<&str> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["door_tools", "ring_tool"], "{list}");
        for p in list.as_array().unwrap() {
            assert_eq!(p["status"]["state"], "loaded", "{p}");
        }
        let ring_tool = &list[1];
        assert_eq!(ring_tool["tool"], true);
        assert_eq!(
            ring_tool["actions"][0]["label"],
            "Sandbox/Spawn Ring of Objects"
        );

        // The ring tool, around the selected door, as one undo step.
        let door = call(&mut c, "entity.find", json!({"name": "Door"}))[0]
            .as_u64()
            .unwrap();
        call(&mut c, "selection.set", json!({"id": door}));
        let before = call(&mut c, "entity.list", json!({}))
            .as_array()
            .unwrap()
            .len();
        let done = call(&mut c, "history.list", json!({}))["done"]
            .as_array()
            .unwrap()
            .len();
        call(
            &mut c,
            "plugin.run",
            json!({"path": "editor/ring_tool.spk", "function": "spawn_ring"}),
        );
        let ring = call(&mut c, "entity.find", json!({"name": "Ring"}))[0]
            .as_u64()
            .unwrap();
        let children = call(&mut c, "entity.children", json!({"id": ring}));
        assert_eq!(children["ids"].as_array().unwrap().len(), 12);
        assert_eq!(
            call(&mut c, "selection.get", json!({}))["id"].as_u64(),
            Some(ring),
            "the tool selects its ring"
        );
        let history = call(&mut c, "history.list", json!({}));
        assert_eq!(history["done"].as_array().unwrap().len(), done + 1);
        assert_eq!(
            history["done"].as_array().unwrap().last().unwrap(),
            "ring_tool: Spawn Ring of Objects"
        );
        call(&mut c, "history.undo", json!({}));
        let after = call(&mut c, "entity.list", json!({}))
            .as_array()
            .unwrap()
            .len();
        assert_eq!(after, before, "one undo removes the ring");

        // The Door Tools inspector section and its button.
        let sections = call(&mut c, "plugin.inspector", json!({"id": door}));
        let door_section = sections
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["title"] == "Door")
            .unwrap_or_else(|| panic!("{sections}"))
            .clone();
        let button = door_section["widgets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["kind"] == "button")
            .unwrap()
            .clone();
        assert_eq!(button["label"], "Open door");
        let sections = call(
            &mut c,
            "plugin.inspector",
            json!({"id": door, "events": [{"plugin": "addons/door_tools/door_tools.spk", "key": button["key"]}]}),
        );
        let label = sections[0]["widgets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["kind"] == "button")
            .unwrap()["label"]
            .clone();
        assert_eq!(label, "Close door", "redrawn after the click");
        let rec = call(&mut c, "entity.get", json!({"id": door}));
        assert_eq!(
            rec["script"]["fields"]["open"],
            json!({"Bool": true}),
            "{rec}"
        );

        // A broken plugin: its error is reported, the scene is untouched.
        call(
            &mut c,
            "asset.write",
            json!({"path": "editor/broken.spk", "text": "fn run() {\n    scene.create(\"Half\")\n    let xs = [1]\n    print(str(xs[3]))\n}\n"}),
        );
        let list = call(&mut c, "plugin.reload", json!({}));
        assert!(
            list.as_array()
                .unwrap()
                .iter()
                .any(|p| p["path"] == "editor/broken.spk")
        );
        let err = c
            .call("plugin.run", json!({"path": "editor/broken.spk"}))
            .unwrap()
            .unwrap_err();
        assert!(err.message.contains("editor/broken.spk"), "{err:?}");
        assert!(
            call(&mut c, "entity.find", json!({"name": "Half"}))
                .as_array()
                .unwrap()
                .is_empty()
        );
        let list = call(&mut c, "plugin.list", json!({}));
        let broken = list
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["path"] == "editor/broken.spk")
            .unwrap();
        assert_eq!(broken["status"]["state"], "stopped");

        // Disabling is remembered per project.
        call(
            &mut c,
            "plugin.set_enabled",
            json!({"path": "editor/ring_tool.spk", "enabled": false}),
        );
        assert!(
            c.call("plugin.run", json!({"path": "editor/ring_tool.spk"}))
                .unwrap()
                .is_err()
        );
    });
    drop(core);
    let core = EditorCore::open(dir.path(), false).unwrap();
    let ring = core
        .plugin_list()
        .into_iter()
        .find(|p| p.path == "editor/ring_tool.spk")
        .unwrap();
    assert_eq!(
        ring.status,
        ember_editor::core::plugins::PluginStatus::Disabled
    );
}
