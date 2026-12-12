//! Play with N clients driven through the RPC dispatcher, as an agent
//! would: the Create > Gameplay > Multiplayer piece in a level, a play
//! session hosting with two headless clients over loopback UDP, every
//! player's character on every peer, owner-driven movement, and the
//! clients ending with the session.

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::ui::{UiRect, UiText};
use ember_runtime::core::{BodyType, Collider, ColliderShape, RigidBody, Transform};
use serde_json::{Value, json};

use super::super::methods::{Effects, dispatch};
use super::super::server::RpcError;
use crate::core::gameplay_presets::{GameplayPreset, NETWORK_PLAYER_PREFAB, NETWORK_PLAYER_SCRIPT};
use crate::core::{EditorCore, EditorError};

fn try_call(core: &mut EditorCore, method: &str, params: Value) -> Result<Value, RpcError> {
    dispatch(core, None, method, &params, &mut Effects::default())
}

fn call(core: &mut EditorCore, method: &str, params: Value) -> Value {
    try_call(core, method, params.clone())
        .unwrap_or_else(|e| panic!("{method}({params}) failed: {e:?}"))
}

/// A level with a floor, a spawn point and the Multiplayer piece.
fn level() -> (tempfile::TempDir, EditorCore) {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    core.edit("Floor", |w, _| {
        let e = w.spawn_named("Floor");
        let err = |e: ember_runtime::core::WorldError| EditorError::Invalid(e.to_string());
        w.insert(e, Transform::from_translation(Vec3::new(0.0, -0.5, 0.0)))
            .map_err(err)?;
        w.insert(
            e,
            RigidBody {
                body_type: BodyType::Fixed,
                ..RigidBody::default()
            },
        )
        .map_err(err)?;
        w.insert(
            e,
            Collider {
                shape: ColliderShape::Box {
                    half_extents: Vec3::new(30.0, 0.5, 30.0),
                },
                ..Collider::default()
            },
        )
        .map_err(err)?;
        Ok(e)
    })
    .unwrap();
    core.create_gameplay(GameplayPreset::SpawnPoint, Vec3::ZERO, None)
        .unwrap();
    core.create_gameplay(GameplayPreset::Multiplayer, Vec3::ZERO, None)
        .unwrap();
    (dir, core)
}

/// Steps the play session until `done` (at most 600 frames).
fn step_until(core: &mut EditorCore, mut done: impl FnMut(&mut EditorCore) -> bool) -> bool {
    for _ in 0..120 {
        call(core, "play.step", json!({"frames": 5}));
        if done(core) {
            return true;
        }
    }
    false
}

fn players(world: &ember_runtime::core::World) -> Vec<ember_runtime::core::EntityId> {
    world
        .entities()
        .into_iter()
        .filter(|&e| world.name(e) == "Network Player")
        .collect()
}

#[test]
fn the_multiplayer_piece_writes_a_working_character_and_menu() {
    let (_dir, mut core) = level();
    // The character prefab and both scripts are in the project and compile.
    for path in [
        NETWORK_PLAYER_PREFAB,
        NETWORK_PLAYER_SCRIPT,
        "scripts/multiplayer.spk",
    ] {
        assert!(core.assets.exists(path), "{path}");
    }
    for path in [NETWORK_PLAYER_SCRIPT, "scripts/multiplayer.spk"] {
        let source = core.assets.read_string(path).unwrap();
        let problems = core.lint_script_source(path, &source);
        assert!(problems.is_empty(), "{path}: {problems:?}");
    }
    // The menu's parts are wired to the script, and it starts on the spawn point.
    let manager = core.world.find_by_name("Multiplayer").unwrap();
    let script = core
        .world
        .get::<ember_runtime::core::Script>(manager)
        .map(|s| (*s).clone())
        .unwrap();
    for field in [
        "menu",
        "host_button",
        "join_button",
        "leave_button",
        "address_field",
        "status_label",
        "spawn_point",
    ] {
        assert!(
            matches!(
                script.fields.get(field),
                Some(ember_runtime::core::FieldValue::Entity(_))
            ),
            "{field} is set"
        );
    }
    // Offline, Play shows the menu and nobody has a character yet.
    call(&mut core, "play.start", json!({}));
    call(&mut core, "play.step", json!({"frames": 3}));
    let w = &core.play.as_ref().unwrap().sim.state.world;
    let menu = w.find_by_name("Menu").unwrap();
    assert!(w.get::<UiRect>(menu).unwrap().visible);
    assert!(players(w).is_empty());
    // Host: the menu goes, the host's own character appears.
    let id = core
        .play
        .as_ref()
        .unwrap()
        .sim
        .state
        .world
        .find_by_name("Multiplayer")
        .unwrap();
    core.play
        .as_mut()
        .unwrap()
        .sim
        .call_script_function(id, "host", &[])
        .unwrap();
    call(&mut core, "play.step", json!({"frames": 3}));
    let state = &core.play.as_ref().unwrap().sim.state;
    assert!(!state.world.get::<UiRect>(menu).unwrap().visible);
    assert_eq!(players(&state.world).len(), 1);
    assert_eq!(state.net.status(), "hosting");
    let status = state.world.find_by_name("Status Text").unwrap();
    let line = state.world.get::<UiText>(status).unwrap().text.clone();
    assert!(
        line.contains("Hosting at") && line.contains("1 playing"),
        "{line}"
    );
    call(&mut core, "play.stop", json!({}));
}

#[test]
fn play_with_two_headless_clients() {
    let (_dir, mut core) = level();
    assert_eq!(
        call(&mut core, "play.set_clients", json!({"count": 2})),
        json!({"count": 2, "windows": false})
    );
    call(&mut core, "play.start", json!({}));
    // The game hosts before any script starts, and both clients join.
    assert!(step_until(&mut core, |core| {
        let v = call(core, "play.clients", json!({}));
        v["clients"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["status"] == "connected")
            && v["host"]["peers"] == json!([2, 3])
    }));
    // Every player has a character on every peer, owned by that player.
    assert!(step_until(&mut core, |core| {
        (0..2).all(|i| {
            call(core, "play.client_entities", json!({"client": i}))
                .as_array()
                .unwrap()
                .len()
                == 3
        })
    }));
    let host = &core.play.as_ref().unwrap().sim.state;
    let mut owners: Vec<u32> = players(&host.world)
        .into_iter()
        .map(|e| host.net.owner_of(e))
        .collect();
    owners.sort_unstable();
    assert_eq!(owners, [1, 2, 3]);
    for i in 0..2 {
        let seen = call(&mut core, "play.client_entities", json!({"client": i}));
        let mine: Vec<&Value> = seen
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["mine"] == true)
            .collect();
        assert_eq!(mine.len(), 1, "client {i} owns its own character");
        assert_eq!(mine[0]["name"], "Network Player");
    }
    // A client moves its own character; the host sees it there.
    let (client_id, e) = {
        let sim = core.headless_client_mut(0).unwrap();
        let me = sim.state.net.id();
        let e = players(&sim.state.world)
            .into_iter()
            .find(|&e| sim.state.net.owner_of(e) == me)
            .unwrap();
        (me, e)
    };
    let _ = e;
    let moved = step_until(&mut core, |core| {
        {
            let sim = core.headless_client_mut(0).unwrap();
            let mut t = sim.state.world.get_mut::<Transform>(e).unwrap();
            t.translation.x = 9.0;
        }
        let host = &core.play.as_ref().unwrap().sim.state;
        players(&host.world).into_iter().any(|p| {
            host.net.owner_of(p) == client_id
                && (host.world.get::<Transform>(p).unwrap().translation.x - 9.0).abs() < 0.5
        })
    });
    assert!(moved, "the host sees client {client_id}'s character move");
    // Script functions run on a client; no client logged an error.
    let v = call(
        &mut core,
        "play.client_call",
        json!({"client": 1, "entity": "Multiplayer", "function": "show_menu", "args": [true]}),
    );
    assert_eq!(v["value"], Value::Null);
    let v = call(&mut core, "play.clients", json!({}));
    for c in v["clients"].as_array().unwrap() {
        assert_eq!(c["errors"], json!([]), "{c}");
    }
    // Stopping Play ends the clients; the next Play has them again.
    call(&mut core, "play.stop", json!({}));
    let v = call(&mut core, "play.clients", json!({}));
    assert_eq!(v["clients"], json!([]));
    assert_eq!(v["settings"]["count"], 2);
    // Zero clients: a normal, offline Play.
    call(&mut core, "play.set_clients", json!({"count": 0}));
    call(&mut core, "play.start", json!({}));
    call(&mut core, "play.step", json!({"frames": 2}));
    assert_eq!(
        core.play.as_ref().unwrap().sim.state.net.status(),
        "offline"
    );
    call(&mut core, "play.stop", json!({}));
}

#[test]
fn bad_client_settings_and_calls_are_refused() {
    let (_dir, mut core) = level();
    for bad in [
        json!({"count": 8}),
        json!({"count": -1}),
        json!({}),
        json!({"count": 1, "loss": 2.0}),
        json!({"count": 1, "latency_ms": 5000}),
        json!({"count": 1, "windows": "yes"}),
    ] {
        assert!(
            try_call(&mut core, "play.set_clients", bad.clone()).is_err(),
            "{bad}"
        );
    }
    let v = call(
        &mut core,
        "play.set_clients",
        json!({"count": 1, "loss": 0.1, "latency_ms": 50}),
    );
    assert_eq!(
        v["conditions"]["loss"].as_f64().map(|f| (f * 10.0).round()),
        Some(1.0)
    );
    // Not playing, or no such client.
    assert!(try_call(&mut core, "play.client_entities", json!({"client": 0})).is_err());
    call(&mut core, "play.start", json!({}));
    assert!(try_call(&mut core, "play.client_entities", json!({"client": 5})).is_err());
    assert!(
        try_call(
            &mut core,
            "play.client_call",
            json!({"client": 0, "entity": "Nobody", "function": "x"})
        )
        .is_err()
    );
    assert!(
        try_call(
            &mut core,
            "play.client_call",
            json!({"client": 0, "entity": "Multiplayer", "function": "show_menu", "args": [{}]})
        )
        .is_err()
    );
    call(&mut core, "play.stop", json!({}));
}
