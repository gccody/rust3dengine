//! Online multiplayer with real games in one process: a host and clients
//! over loopback UDP (port 0) and over an in-process link with packet loss,
//! duplication, latency and reordering. Covers joining, the peer hooks,
//! networked spawns per player, owner-driven and host-driven replication
//! (transforms, script variables, kinematic copies of dynamic bodies),
//! typed messages, remote calls, ownership changes, late joiners, leaving
//! and the host ending the game.

use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{Prefab, SceneFile, SceneSettings};
use ember_runtime::core::{
    BodyType, Collider, ColliderShape, EntityId, NetworkSync, RigidBody, Script, Transform, World,
};
use ember_runtime::net::{self, MemoryHub};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, Simulation};

const DT: f64 = 1.0 / 60.0;
const SCENE: &str = "scenes/arena.scene.ron";
const PLAYER: &str = "prefabs/player.prefab.ron";

const MANAGER: &str = r#"
// One handler per script: several kinds of message are one enum.
enum Note { Chat(str), Number(int) }

var joined: [int] = []
var left: [int] = []
var connected: int = 0
var disconnected: str = ""
var chats: [str] = []
var chat_from: [int] = []
var numbers: [int] = []

fn on_peer_joined(id: int) {
    joined.push(id)
    // The host gives every player who joins a character they own.
    if net.is_server() {
        net.spawn("prefabs/player.prefab.ron", vec3(float(id) * 3.0, 1.0, 0.0), id)
    }
}

fn on_peer_left(id: int) {
    left.push(id)
}

fn on_connected() {
    connected += 1
}

fn on_disconnected(reason: str) {
    disconnected = reason
}

fn on_net_message(from: int, msg: Note) {
    match msg {
        Chat(text) => {
            chats.push(text)
            chat_from.push(from)
        }
        Number(n) => numbers.push(n)
    }
}

fn spawn_mine() {
    net.spawn("prefabs/player.prefab.ron", vec3(0.0, 1.0, 0.0), net.id())
}

fn say(text: str) {
    net.broadcast(Note.Chat(text))
}

fn count_to(n: int) {
    for i in 0..n {
        net.send(1, Note.Number(i))
    }
}

fn steam_host() -> bool {
    return net.host_steam(4)
}

fn steam_join(lobby: str) -> bool {
    return net.join_steam(lobby)
}

fn open_lobbies() -> [str] {
    return net.find_lobbies()
}

fn bonus_for(id: int) {
    // Calls `add_bonus` on the host's copy of player `id`'s character.
    for e in world.find_all("player") {
        if e.network_owner == id {
            net.rpc_to(1, e, "add_bonus", 5)
        }
    }
}
"#;

const PLAYER_SCRIPT: &str = r#"
var score: int = 0
var bonus: int = 0
var bonus_from: int = 0

fn on_update(dt: float) {
    // Only the owner moves its character; everyone else sees the result.
    if self.is_network_owner {
        self.position = self.position + vec3(2.0 * dt, 0.0, 0.0)
        score = net.id() * 10
    }
}

pub fn add_bonus(n: int, from: int) {
    bonus += n
    bonus_from = from
}
"#;

const BALL: &str = r#"
var hits: int = 0
"#;

fn assets() -> Arc<dyn AssetSource> {
    let mut w = World::new();
    let manager = w.spawn_named("Manager");
    w.insert(manager, Script::new("manager.spk")).unwrap();
    let ground = w.spawn_named("Ground");
    w.insert(
        ground,
        Transform::from_translation(Vec3::new(0.0, -0.5, 0.0)),
    )
    .unwrap();
    w.insert(
        ground,
        RigidBody {
            body_type: BodyType::Fixed,
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.insert(
        ground,
        Collider {
            shape: ColliderShape::Box {
                half_extents: Vec3::new(50.0, 0.5, 50.0),
            },
            ..Collider::default()
        },
    )
    .unwrap();
    let ball = w.spawn_named("Ball");
    w.insert(ball, Transform::from_translation(Vec3::new(0.0, 20.0, 5.0)))
        .unwrap();
    w.insert(ball, RigidBody::default()).unwrap();
    w.insert(
        ball,
        Collider {
            shape: ColliderShape::Sphere { radius: 0.5 },
            ..Collider::default()
        },
    )
    .unwrap();
    w.insert(ball, Script::new("ball.spk")).unwrap();
    w.insert(
        ball,
        NetworkSync {
            velocity: true,
            fields: vec!["hits".into()],
            ..NetworkSync::default()
        },
    )
    .unwrap();
    let scene = SceneFile::from_world(&w, "Arena", SceneSettings::default())
        .to_ron()
        .unwrap();

    let mut pw = World::new();
    let p = pw.spawn_named("Player");
    pw.insert(p, Transform::default()).unwrap();
    pw.insert(p, Script::new("player.spk")).unwrap();
    pw.insert(
        p,
        NetworkSync {
            fields: vec!["score".into()],
            ..NetworkSync::default()
        },
    )
    .unwrap();
    pw.insert(p, ember_runtime::core::Tags(vec!["player".into()]))
        .unwrap();
    let prefab = Prefab::from_world(&pw, p).unwrap().to_ron().unwrap();

    let mut pak = PakWriter::new();
    for (path, text) in [
        (SCENE, scene.as_str()),
        (PLAYER, prefab.as_str()),
        ("manager.spk", MANAGER),
        ("player.spk", PLAYER_SCRIPT),
        ("ball.spk", BALL),
    ] {
        pak.add(path, text.as_bytes().to_vec()).unwrap();
    }
    Arc::new(PakAssetSource::from_bytes(pak.to_bytes()).unwrap())
}

fn game(assets: &Arc<dyn AssetSource>) -> Simulation {
    let mut s = Simulation::from_scene_path(
        SCENE,
        assets.clone(),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    s.state.net.set_game("Multiplayer Test", "1.0");
    s.start();
    s
}

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| e.message.clone())
        .collect()
}

fn global(sim: &Simulation, name: &str) -> Value {
    let m = sim.state.world.find_by_name("Manager").unwrap();
    sim.state.script_global(m, name).unwrap()
}

fn ints(v: &Value) -> Vec<i64> {
    match v {
        Value::Array(a) => a
            .borrow()
            .iter()
            .map(|x| match x {
                Value::Int(i) => i,
                _ => -1,
            })
            .collect(),
        _ => panic!("not an array: {v:?}"),
    }
}

fn strs(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a
            .borrow()
            .iter()
            .map(|x| match x {
                Value::Str(s) => s.to_string(),
                _ => String::new(),
            })
            .collect(),
        _ => panic!("not an array: {v:?}"),
    }
}

fn int(v: Option<Value>) -> i64 {
    match v {
        Some(Value::Int(i)) => i,
        other => panic!("not an int: {other:?}"),
    }
}

/// Steps every game one frame at a time until `done` holds (at most
/// `frames` frames). Loopback delivery is asynchronous, so tests wait for
/// conditions instead of counting frames, but never sleep.
fn run_until(
    games: &mut [&mut Simulation],
    frames: usize,
    mut done: impl FnMut(&[&mut Simulation]) -> bool,
) -> bool {
    for _ in 0..frames {
        for g in games.iter_mut() {
            g.frame(DT);
        }
        if done(games) {
            return true;
        }
    }
    false
}

fn run(games: &mut [&mut Simulation], frames: usize) {
    run_until(games, frames, |_| false);
}

/// The character owned by `owner` in `sim`.
fn player_of(sim: &Simulation, owner: u32) -> Option<EntityId> {
    sim.state
        .world
        .entities()
        .into_iter()
        .find(|&e| sim.state.world.name(e) == "Player" && sim.state.net.owner_of(e) == owner)
}

fn x_of(sim: &Simulation, e: EntityId) -> f32 {
    sim.state.world.get::<Transform>(e).unwrap().translation.x
}

#[test]
fn host_and_clients_over_udp_join_replicate_talk_and_leave() {
    let assets = assets();
    let mut host = game(&assets);
    let mut a = game(&assets);
    let mut b = game(&assets);

    let port = net::host(&mut host.state, 0).unwrap();
    assert_ne!(port, 0, "port 0 picks a free port");
    assert_eq!(host.state.net.status(), "hosting");
    assert_eq!(host.state.net.id(), 1);
    host.call_script_function(
        host.state.world.find_by_name("Manager").unwrap(),
        "spawn_mine",
        &[],
    )
    .unwrap();
    let address = format!("127.0.0.1:{port}");
    net::join(&mut a.state, &address).unwrap();
    assert!(
        net::join(&mut a.state, &address).is_err(),
        "already joining"
    );
    assert!(
        run_until(&mut [&mut host, &mut a], 20_000, |g| g[1]
            .state
            .net
            .status()
            == "connected"),
        "a connects"
    );
    net::join(&mut b.state, &address).unwrap();
    assert!(
        run_until(&mut [&mut host, &mut a, &mut b], 20_000, |g| {
            g[2].state.net.status() == "connected"
                && g[0].state.net.peers().len() == 2
                && g[1].state.net.peers().len() == 2
        }),
        "b connects and everyone knows everyone"
    );
    // The players' characters spawn everywhere.
    assert!(
        run_until(&mut [&mut host, &mut a, &mut b], 20_000, |g| {
            g.iter().all(|s| (1..=3).all(|o| player_of(s, o).is_some()))
        }),
        "every character exists in every game"
    );
    assert_eq!(a.state.net.id(), 2);
    assert_eq!(b.state.net.id(), 3);
    assert_eq!(ints(&global(&host, "joined")), [2, 3]);
    assert_eq!(ints(&global(&a, "joined")), [1, 3]);
    assert_eq!(ints(&global(&b, "joined")), [1, 2]);
    assert_eq!(int(Some(global(&a, "connected"))), 1);

    // Owner-driven replication: each owner moves its character, the host
    // and the other client see it move (interpolated, a little behind).
    run(&mut [&mut host, &mut a, &mut b], 90);
    let a_own = player_of(&a, 2).unwrap();
    let a_on_b = player_of(&b, 2).unwrap();
    let a_on_host = player_of(&host, 2).unwrap();
    let start = 2.0 * 3.0;
    assert!(x_of(&a, a_own) > start + 2.0, "a moved its own character");
    let gap = x_of(&a, a_own) - x_of(&b, a_on_b);
    assert!(
        x_of(&b, a_on_b) > start + 1.0 && (0.0..1.5).contains(&gap),
        "b sees a's character follow closely: a {} b {}",
        x_of(&a, a_own),
        x_of(&b, a_on_b)
    );
    assert!(x_of(&host, a_on_host) > start + 1.0);
    assert!(!b.state.net.is_authority(a_on_b));
    assert!(a.state.net.is_authority(a_own));
    // Replicated script variables follow the owner's values.
    assert_eq!(int(b.state.script_global(a_on_b, "score")), 20);
    assert_eq!(int(host.state.script_global(a_on_host, "score")), 20);
    assert_eq!(
        int(a.state.script_global(player_of(&a, 3).unwrap(), "score")),
        30
    );

    // Host-driven replication: the ball falls on the host; the clients'
    // copies are kinematic and follow, with its replicated variable.
    let ball = |s: &Simulation| s.state.world.find_by_name("Ball").unwrap();
    let hb = ball(&host);
    host.state
        .set_script_global(hb, "hits", Value::Int(7))
        .unwrap();
    run(&mut [&mut host, &mut a, &mut b], 30);
    let y = |s: &Simulation| {
        s.state
            .world
            .get::<Transform>(ball(s))
            .unwrap()
            .translation
            .y
    };
    assert!(y(&host) < 19.0, "the ball falls on the host");
    assert!(
        y(&a) < 19.5 && y(&a) > y(&host) - 3.0,
        "and on a: {} vs {}",
        y(&a),
        y(&host)
    );
    assert_eq!(int(a.state.script_global(ball(&a), "hits")), 7);
    let body = |s: &Simulation| s.state.world.get::<RigidBody>(ball(s)).unwrap().body_type;
    assert_eq!(body(&host), BodyType::Dynamic);
    assert_eq!(
        body(&a),
        BodyType::KinematicPosition,
        "a copy never fights the host"
    );

    // Typed messages: a broadcast from a reaches the host and b, with the
    // true sender; a hundred reliable numbers arrive once each, in order.
    let ma = a.state.world.find_by_name("Manager").unwrap();
    a.call_script_function(ma, "say", &[Value::str("hello")])
        .unwrap();
    let mb = b.state.world.find_by_name("Manager").unwrap();
    b.call_script_function(mb, "count_to", &[Value::Int(100)])
        .unwrap();
    assert!(run_until(&mut [&mut host, &mut a, &mut b], 20_000, |g| {
        strs(&global(g[2], "chats")) == ["hello"] && ints(&global(g[0], "numbers")).len() == 100
    }));
    assert_eq!(strs(&global(&host, "chats")), ["hello"]);
    assert_eq!(ints(&global(&host, "chat_from")), [2]);
    assert_eq!(ints(&global(&b, "chat_from")), [2]);
    assert_eq!(
        ints(&global(&host, "numbers")),
        (0..100).collect::<Vec<_>>()
    );
    assert!(
        strs(&global(&a, "chats")).is_empty(),
        "a broadcast skips its sender"
    );

    // A remote call: b asks the host to give a's character a bonus.
    b.call_script_function(mb, "bonus_for", &[Value::Int(2)])
        .unwrap();
    assert!(run_until(&mut [&mut host, &mut a, &mut b], 20_000, |g| {
        int(g[0].state.script_global(a_on_host, "bonus")) == 5
    }));
    assert_eq!(int(host.state.script_global(a_on_host, "bonus_from")), 3);
    assert_eq!(
        int(a.state.script_global(a_own, "bonus")),
        0,
        "only on the host"
    );

    // Ownership: the host hands the ball to b, whose copy gets its physics.
    net::set_owner(&mut host.state, hb, 3).unwrap();
    assert!(run_until(&mut [&mut host, &mut a, &mut b], 20_000, |g| {
        body(g[2]) == BodyType::Dynamic
    }));
    assert_eq!(body(&host), BodyType::KinematicPosition);
    assert_eq!(b.state.net.owner_of(ball(&b)), 3);

    // A late joiner gets the scene, every character and who owns what.
    let mut c = game(&assets);
    net::join(&mut c.state, &address).unwrap();
    assert!(run_until(
        &mut [&mut host, &mut a, &mut b, &mut c],
        20_000,
        |g| { (1..=4).all(|o| player_of(g[3], o).is_some()) }
    ));
    assert_eq!(c.state.net.owner_of(ball(&c)), 3);

    // a leaves: everyone hears it and a's character goes away.
    net::leave(&mut a.state);
    assert_eq!(a.state.net.status(), "offline");
    assert!(player_of(&a, 2).is_none() || !a.state.is_alive(player_of(&a, 2).unwrap()));
    assert!(run_until(&mut [&mut host, &mut b, &mut c], 20_000, |g| {
        ints(&global(g[1], "left")) == [2] && player_of(g[1], 2).is_none()
    }));
    assert_eq!(ints(&global(&host, "left")), [2]);
    assert!(player_of(&host, 2).is_none());

    // The host ends the game: the clients are told why.
    net::leave(&mut host.state);
    assert!(run_until(&mut [&mut b, &mut c], 20_000, |g| {
        g[0].state.net.status() == "offline" && g[1].state.net.status() == "offline"
    }));
    match global(&b, "disconnected") {
        Value::Str(s) => assert!(s.contains("host"), "{s}"),
        v => panic!("{v:?}"),
    }
    assert_eq!(body(&b), BodyType::Dynamic, "b's ball is its own again");
    for g in [&host, &a, &b, &c] {
        assert!(errors(g).is_empty(), "{:?}", errors(g));
    }
}

#[test]
fn replication_and_reliable_messages_survive_a_bad_network() {
    let assets = assets();
    let hub = MemoryHub::new();
    let bad = net::LinkConditions {
        loss: 0.15,
        duplicate: 0.05,
        reorder: 0.15,
        latency: std::time::Duration::from_millis(40),
        jitter: std::time::Duration::from_millis(20),
        seed: 7,
    };
    let mut host = game(&assets);
    let mut a = game(&assets);
    let mut b = game(&assets);
    for g in [&mut host, &mut a, &mut b] {
        g.state.net.set_conditions(Some(bad));
    }
    let at = net::host_memory(&mut host.state, &hub, None).unwrap();
    assert!(net::join_memory(&mut a.state, &hub, at));
    assert!(net::join_memory(&mut b.state, &hub, at));
    assert!(run_until(&mut [&mut host, &mut a, &mut b], 2_000, |g| {
        g.iter()
            .skip(1)
            .all(|s| (2..=3).all(|o| player_of(s, o).is_some()))
    }));
    let ma = a.state.world.find_by_name("Manager").unwrap();
    a.call_script_function(ma, "count_to", &[Value::Int(300)])
        .unwrap();
    run(&mut [&mut host, &mut a, &mut b], 240);
    assert_eq!(
        ints(&global(&host, "numbers")),
        (0..300).collect::<Vec<_>>(),
        "reliable: every message once, in order, despite the loss"
    );
    // Who got which id depends on which hello got through first.
    let bid = b.state.net.id();
    assert!(bid == 2 || bid == 3);
    let own = player_of(&b, bid).unwrap();
    let on_a = player_of(&a, bid).unwrap();
    let gap = x_of(&b, own) - x_of(&a, on_a);
    assert!(
        (0.0..2.0).contains(&gap),
        "a still follows b's character: b {} a {}",
        x_of(&b, own),
        x_of(&a, on_a)
    );
}

#[test]
fn clients_cannot_do_what_only_the_host_does() {
    let assets = assets();
    let hub = MemoryHub::new();
    let mut host = game(&assets);
    let mut a = game(&assets);
    let at = net::host_memory(&mut host.state, &hub, None).unwrap();
    net::join_memory(&mut a.state, &hub, at);
    assert!(run_until(&mut [&mut host, &mut a], 200, |g| player_of(
        g[1], 2
    )
    .is_some()));
    let ma = a.state.world.find_by_name("Manager").unwrap();
    // net.spawn on a client is a script error naming the rule.
    let err = a.call_script_function(ma, "spawn_mine", &[]).unwrap_err();
    assert!(err.contains("only the host spawns"), "{err}");
    // So is handing out ownership.
    let ball = a.state.world.find_by_name("Ball").unwrap();
    let err = net::set_owner(&mut a.state, ball, 2).unwrap_err();
    assert!(err.contains("only the host"), "{err}");
    // A client moving a copy it does not own changes nothing elsewhere: its
    // state is never sent, and the host's next update puts it back.
    let host_ball = host.state.world.find_by_name("Ball").unwrap();
    a.state
        .world
        .get_mut::<Transform>(ball)
        .unwrap()
        .translation
        .x = 500.0;
    run(&mut [&mut host, &mut a], 30);
    let hx = host
        .state
        .world
        .get::<Transform>(host_ball)
        .unwrap()
        .translation
        .x;
    let ax = a.state.world.get::<Transform>(ball).unwrap().translation.x;
    assert!(hx.abs() < 1.0 && ax.abs() < 1.0, "host {hx}, a {ax}");

    // Offline, the same scripts run as a single-player game: net.spawn is a
    // plain instance, everything is the player's own, sends do nothing.
    let mut solo = game(&assets);
    let m = solo.state.world.find_by_name("Manager").unwrap();
    solo.call_script_function(m, "spawn_mine", &[]).unwrap();
    solo.call_script_function(m, "say", &[Value::str("nobody")])
        .unwrap();
    run(&mut [&mut solo], 30);
    let p = solo
        .state
        .world
        .entities()
        .into_iter()
        .find(|&e| solo.state.world.name(e) == "Player")
        .unwrap();
    assert!(solo.state.net.is_authority(p));
    assert!(x_of(&solo, p) > 0.5, "it moves itself");
    assert_eq!(solo.state.net.status(), "offline");
    assert!(errors(&solo).is_empty(), "{:?}", errors(&solo));
}

#[test]
fn friends_meet_through_simulated_steam_lobbies() {
    use ember_runtime::core::steam::SteamSettings;
    use ember_runtime::steam::{SimulatedSteam, Steam};
    use std::sync::Mutex;
    let steam = |name: &str| {
        let mut s = SimulatedSteam::new(SteamSettings {
            app_id: 480,
            ..SteamSettings::default()
        });
        s.user_name = name.into();
        Steam::simulated(Arc::new(Mutex::new(s)))
    };
    let assets = assets();
    let mut host = game(&assets);
    let mut friend = game(&assets);
    host.state.steam = steam("host");
    friend.state.steam = steam("friend");
    let mh = host.state.world.find_by_name("Manager").unwrap();
    let mf = friend.state.world.find_by_name("Manager").unwrap();
    assert_eq!(
        host.call_script_function(mh, "steam_host", &[]).unwrap(),
        Value::Bool(true)
    );
    run(&mut [&mut host], 2);
    let lobby = host.state.net.lobby().to_string();
    assert!(!lobby.is_empty(), "the hosted lobby has an id");
    assert_eq!(host.state.net.transport(), net::Transport::Steam);
    // The friend finds it in the lobby list (other tests' lobbies may be
    // there too: the simulated Steam is one per process).
    friend
        .call_script_function(mf, "open_lobbies", &[])
        .unwrap();
    run(&mut [&mut friend], 2);
    let list = strs(
        &friend
            .call_script_function(mf, "open_lobbies", &[])
            .unwrap(),
    );
    assert!(list.contains(&lobby), "{lobby} in {list:?}");
    assert_eq!(
        friend
            .call_script_function(mf, "steam_join", &[Value::str(&lobby)])
            .unwrap(),
        Value::Bool(true)
    );
    assert!(run_until(&mut [&mut host, &mut friend], 300, |g| {
        g[1].state.net.id() >= 2 && player_of(g[0], g[1].state.net.id()).is_some()
    }));
    let fid = friend.state.net.id();
    assert!(run_until(&mut [&mut host, &mut friend], 300, |g| {
        player_of(g[1], fid).is_some()
    }));
    assert_eq!(friend.state.net.lobby(), lobby);
    assert_eq!(int(Some(global(&friend, "connected"))), 1);
    // A lobby that does not exist ends in on_disconnected, not a hang.
    let mut lost = game(&assets);
    lost.state.steam = steam("lost");
    let ml = lost.state.world.find_by_name("Manager").unwrap();
    lost.call_script_function(ml, "steam_join", &[Value::str("12345")])
        .unwrap();
    assert!(run_until(&mut [&mut lost], 60, |g| {
        !strs_or_str(&global(g[0], "disconnected")).is_empty()
    }));
    // Without Steam, hosting through it fails and says why.
    let mut plain = game(&assets);
    let mp = plain.state.world.find_by_name("Manager").unwrap();
    assert_eq!(
        plain.call_script_function(mp, "steam_host", &[]).unwrap(),
        Value::Bool(false)
    );
    assert!(
        plain.state.net.error().contains("Steam"),
        "{}",
        plain.state.net.error()
    );
    // The host leaving closes the lobby; the friend hears the game ended.
    net::leave(&mut host.state);
    assert!(host.state.net.lobby().is_empty());
    assert!(run_until(&mut [&mut host, &mut friend], 120, |g| !g[1]
        .state
        .net
        .is_active()));
    for g in [&host, &friend, &lost, &plain] {
        assert!(errors(g).is_empty(), "{:?}", errors(g));
    }
}

fn strs_or_str(v: &Value) -> String {
    match v {
        Value::Str(s) => s.to_string(),
        _ => String::new(),
    }
}
