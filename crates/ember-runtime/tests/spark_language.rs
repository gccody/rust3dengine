//! The Spark language features inside the running engine: imported modules
//! resolved against project assets, typed messages between entities
//! (ordering, destroyed targets, budgets) and hot reload of imported
//! modules with changed struct layouts.

use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{EntityId, Script, World};
use ember_runtime::messages::{MAX_MESSAGES_PER_FRAME, MessageStats};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, ScriptRuntime, Simulation};

const DT: f64 = 1.0 / 60.0;

const COMBAT: &str = "\
enum Hit { Damage(int), Heal(int), Kill }
struct Health {
    hp: int = 10
    fn dead() -> bool { return this.hp <= 0 }
    mut fn apply(h: Hit) {
        match h {
            Damage(n) => this.hp -= n
            Heal(n) => this.hp += n
            Kill => this.hp = 0
        }
    }
}
";

const ENEMY: &str = "\
import \"scripts/lib/combat.spk\"
var health = combat.Health { }
export var hp: int = 10
export var hits: int = 0
export var last_from: entity
fn on_message(h: combat.Hit, from: entity) {
    health.apply(h)
    hp = health.hp
    hits += 1
    last_from = from
    if health.dead() { world.destroy(self) }
}
";

const PLAYER: &str = "\
import \"scripts/lib/combat.spk\"
export var frame: int = 0
fn on_update(dt: float) {
    frame += 1
    let enemy = world.find(\"Enemy\")
    if frame == 1 {
        enemy.send(combat.Hit.Damage(3))
        enemy.send(combat.Hit.Heal(1))
        world.find(\"Listener\").send(7)
    }
    if frame == 2 { enemy.send(combat.Hit.Damage(20)) }
    if frame == 3 { broadcast(combat.Hit.Kill) }
}
";

const LISTENER: &str = "\
export var total: int = 0
fn on_message(n: int) { total += n }
";

fn assets(files: &[(&str, &str)]) -> Arc<dyn AssetSource> {
    let mut w = PakWriter::new();
    for (p, text) in files {
        w.add(p, text.as_bytes().to_vec()).unwrap();
    }
    Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap())
}

fn scene(scripts: &[(&str, &str)]) -> SceneFile {
    let mut w = World::new();
    for (name, path) in scripts {
        let id = w.spawn_named(*name);
        w.insert(id, Script::new(*path)).unwrap();
    }
    SceneFile::from_world(&w, "Test", SceneSettings::default())
}

fn sim_with(scene: &SceneFile, assets: Arc<dyn AssetSource>) -> Simulation {
    let mut s = Simulation::new(
        scene,
        assets,
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    s.start();
    s
}

fn id(sim: &Simulation, name: &str) -> EntityId {
    sim.state.world.find_by_name(name).unwrap()
}

fn export(sim: &Simulation, entity: EntityId, name: &str) -> Value {
    sim.state
        .script_export(entity, name)
        .unwrap_or_else(|| panic!("no export {name}"))
}

fn log_lines(sim: &Simulation, level: LogLevel) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == level)
        .map(|e| e.message.clone())
        .collect()
}

fn game() -> Simulation {
    let scene = scene(&[
        ("Player", "scripts/player.spk"),
        ("Enemy", "scripts/enemy.spk"),
        ("Listener", "scripts/listener.spk"),
    ]);
    sim_with(
        &scene,
        assets(&[
            ("scripts/lib/combat.spk", COMBAT),
            ("scripts/enemy.spk", ENEMY),
            ("scripts/player.spk", PLAYER),
            ("scripts/listener.spk", LISTENER),
        ]),
    )
}

#[test]
fn messages_are_delivered_in_order_after_update() {
    let mut s = game();
    let enemy = id(&s, "Enemy");
    let player = id(&s, "Player");
    let listener = id(&s, "Listener");
    assert!(
        log_lines(&s, LogLevel::Error).is_empty(),
        "{:?}",
        log_lines(&s, LogLevel::Error)
    );

    s.step_frames(1, DT);
    // Damage(3) then Heal(1), in send order, within the same frame.
    assert_eq!(export(&s, enemy, "hp"), Value::Int(8));
    assert_eq!(export(&s, enemy, "hits"), Value::Int(2));
    assert_eq!(export(&s, enemy, "last_from"), Value::Entity(player.0));
    assert_eq!(export(&s, listener, "total"), Value::Int(7));

    // The enemy destroys itself from its handler; the second lifecycle pass
    // of the frame removes it.
    s.step_frames(1, DT);
    assert!(!s.state.world.contains(enemy));

    // A broadcast reaches only handlers that accept its type.
    s.step_frames(1, DT);
    assert_eq!(export(&s, listener, "total"), Value::Int(7));
    assert_eq!(
        s.state.message_stats(),
        MessageStats {
            sent: 5,
            delivered: 4,
            dropped_dead: 0,
            dropped_inactive: 0,
            dropped_unhandled: 0,
            dropped_budget: 0,
        }
    );
    assert!(
        log_lines(&s, LogLevel::Error).is_empty(),
        "{:?}",
        log_lines(&s, LogLevel::Error)
    );
}

#[test]
fn messages_to_destroyed_entities_are_dropped() {
    let sender = "\
export var sent = false
fn on_update(dt: float) {
    let t = world.find(\"Target\")
    if not sent {
        world.destroy(t)
        t.send(1)
        sent = true
    }
}";
    let scene = scene(&[("Sender", "s.spk"), ("Target", "t.spk")]);
    let mut s = sim_with(
        &scene,
        assets(&[
            ("s.spk", sender),
            ("t.spk", "fn on_message(n: int) { print(\"got\") }"),
        ]),
    );
    s.step_frames(2, DT);
    let stats = s.state.message_stats();
    assert_eq!(stats.dropped_dead, 1, "{stats:?}");
    assert_eq!(stats.delivered, 0);
    assert!(!log_lines(&s, LogLevel::Info).iter().any(|l| l == "got"));
    assert!(log_lines(&s, LogLevel::Error).is_empty());
}

#[test]
fn sends_to_an_unset_entity_are_warned_once_per_call_and_sender() {
    // `target` is an export nobody assigned in the inspector.
    let sender = "\
export var target: entity
fn on_update(dt: float) {
    target.send(1)
}";
    let scene = scene(&[("A", "s.spk"), ("B", "s.spk"), ("Target", "t.spk")]);
    let mut s = sim_with(
        &scene,
        assets(&[
            ("s.spk", sender),
            ("t.spk", "fn on_message(n: int) { print(\"got\") }"),
        ]),
    );
    s.step_frames(5, DT);
    let warnings = log_lines(&s, LogLevel::Warn);
    let unset: Vec<&String> = warnings.iter().filter(|l| l.contains("not set")).collect();
    assert_eq!(
        unset.len(),
        2,
        "one per sender, not per frame: {warnings:?}"
    );
    assert!(
        unset[0].contains("s.spk:3:5"),
        "names the call: {}",
        unset[0]
    );
    assert!(unset.iter().any(|l| l.contains("(A)")));
    assert!(unset.iter().any(|l| l.contains("(B)")));
    assert!(log_lines(&s, LogLevel::Error).is_empty());
}

#[test]
fn messages_to_inactive_entities_are_dropped() {
    // A pooled (inactive) entity gets neither direct messages nor
    // broadcasts, and nothing is replayed when it is reactivated.
    let sender = "\
var frame = 0
fn on_update(dt: float) {
    frame += 1
    let t = world.find(\"Target\")
    if frame == 1 {
        t.active = false
        t.send(1)
        broadcast(10)
    }
    if frame == 3 { t.active = true }
    if frame == 4 { t.send(100) }
}";
    let target = "export var total: int = 0\nfn on_message(n: int) { total += n }";
    let scene = scene(&[("Sender", "s.spk"), ("Target", "t.spk")]);
    let mut s = sim_with(&scene, assets(&[("s.spk", sender), ("t.spk", target)]));
    let t = id(&s, "Target");
    s.step_frames(3, DT);
    assert_eq!(export(&s, t, "total"), Value::Int(0));
    let stats = s.state.message_stats();
    assert_eq!(stats.dropped_inactive, 1, "{stats:?}");
    assert_eq!(stats.delivered, 0, "{stats:?}");
    s.step_frames(1, DT);
    assert_eq!(
        export(&s, t, "total"),
        Value::Int(100),
        "only the new message"
    );
    assert!(log_lines(&s, LogLevel::Error).is_empty());
    assert!(log_lines(&s, LogLevel::Warn).is_empty());
}

#[test]
fn on_start_skips_entities_deactivated_earlier_in_the_pass() {
    // A manager hides its panel in `on_start`; the panel's own `on_start`
    // must wait until the panel is shown.
    let manager = "\
var frame = 0
fn on_start() { world.find(\"Panel\").active = false }
fn on_update(dt: float) {
    frame += 1
    if frame == 3 { world.find(\"Panel\").active = true }
}";
    let panel = "export var starts: int = 0\nfn on_start() { starts += 1 }";
    let scene = scene(&[("Manager", "m.spk"), ("Panel", "p.spk")]);
    let mut s = sim_with(&scene, assets(&[("m.spk", manager), ("p.spk", panel)]));
    let p = id(&s, "Panel");
    s.step_frames(2, DT);
    assert!(!s.state.world.is_active(p));
    let starts = s.state.script_export(p, "starts");
    assert!(
        starts.is_none() || starts == Some(Value::Int(0)),
        "started while inactive: {starts:?}"
    );
    s.step_frames(2, DT);
    assert_eq!(export(&s, p, "starts"), Value::Int(1));
}

#[test]
fn unhandled_messages_warn_once() {
    let sender = "fn on_update(dt: float) { world.find(\"Target\").send(\"text\") }";
    let scene = scene(&[("Sender", "s.spk"), ("Target", "t.spk")]);
    let mut s = sim_with(
        &scene,
        assets(&[("s.spk", sender), ("t.spk", "fn on_message(n: int) { }")]),
    );
    s.step_frames(5, DT);
    let warnings: Vec<String> = log_lines(&s, LogLevel::Warn)
        .into_iter()
        .filter(|w| w.contains("was dropped because"))
        .collect();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0]
            .contains("a message of type `str` was dropped because its `on_message` accepts `int`")
    );
    assert_eq!(s.state.message_stats().dropped_unhandled, 5);
}

#[test]
fn budgets_apply_inside_message_handlers() {
    let looping = "fn on_message(n: int) { while true { } }";
    let counter = "export var got: int = 0\nfn on_message(n: int) { got += n }";
    let sender = "fn on_update(dt: float) { broadcast(1) }";
    let scene = scene(&[
        ("Sender", "s.spk"),
        ("Loop", "loop.spk"),
        ("Counter", "c.spk"),
    ]);
    let mut s = sim_with(
        &scene,
        assets(&[("s.spk", sender), ("loop.spk", looping), ("c.spk", counter)]),
    );
    s.step_frames(3, DT);
    let counter = id(&s, "Counter");
    // The looping handler is aborted every frame; everyone else still gets
    // their messages.
    assert_eq!(export(&s, counter, "got"), Value::Int(3));
    let errors = log_lines(&s, LogLevel::Error);
    assert_eq!(
        errors.len(),
        1,
        "identical errors are reported once: {errors:?}"
    );
    assert!(
        errors[0].contains("instruction budget exceeded"),
        "{errors:?}"
    );
    assert!(
        errors[0].contains("at on_message (loop.spk:1:"),
        "{errors:?}"
    );
}

#[test]
fn message_feedback_loops_are_cut_by_the_frame_budget() {
    // Two entities that answer every message with another message.
    let ping = "\
export var got: int = 0
fn on_start() { world.find(\"B\").send(1) }
fn on_message(n: int, from: entity) { got += 1\n from.send(n + 1) }";
    let pong = "export var got: int = 0\nfn on_message(n: int, from: entity) { got += 1\n from.send(n + 1) }";
    let scene = scene(&[("A", "a.spk"), ("B", "b.spk")]);
    let mut s = sim_with(&scene, assets(&[("a.spk", ping), ("b.spk", pong)]));
    s.step_frames(1, DT);
    let a = export(&s, id(&s, "A"), "got").as_int().unwrap();
    let b = export(&s, id(&s, "B"), "got").as_int().unwrap();
    assert_eq!(usize::try_from(a + b).unwrap(), MAX_MESSAGES_PER_FRAME);
    assert_eq!(s.state.message_stats().dropped_budget, 1);
    assert!(
        log_lines(&s, LogLevel::Warn)
            .iter()
            .any(|w| w.contains("message budget exceeded")),
        "{:?}",
        log_lines(&s, LogLevel::Warn)
    );
    // The game keeps running; the loop restarts next frame from scratch.
    s.step_frames(1, DT);
    assert_eq!(s.state.pending_messages(), 0);
}

#[test]
fn the_message_queue_is_bounded() {
    let spammer = "fn on_update(dt: float) { for i in 0..1024 { broadcast(i) } }";
    let names: Vec<String> = (0..70).map(|i| format!("S{i}")).collect();
    let entries: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "s.spk")).collect();
    let mut s = sim_with(&scene(&entries), assets(&[("s.spk", spammer)]));
    s.step_frames(1, DT);
    let stats = s.state.message_stats();
    assert_eq!(stats.sent, 70 * 1024);
    // 70 * 1024 - 65536 never entered the queue, and everything past the
    // per-frame budget was dropped at delivery.
    assert_eq!(
        stats.dropped_budget,
        70 * 1024 - MAX_MESSAGES_PER_FRAME as u64
    );
    let warnings = log_lines(&s, LogLevel::Warn);
    assert!(
        warnings.iter().any(|w| w.contains("message queue full")),
        "{warnings:?}"
    );
    assert_eq!(s.state.pending_messages(), 0);
}

#[test]
fn truncated_broadcasts_are_counted() {
    // 200 scripts broadcast to each other: 40 000 deliveries for a budget of
    // 16 384. The 82nd broadcast is cut off part way, the rest are dropped.
    let script = "fn on_update(dt: float) { broadcast(1) }\nfn on_message(n: int) { }";
    let names: Vec<String> = (0..200).map(|i| format!("E{i}")).collect();
    let entries: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "e.spk")).collect();
    let mut s = sim_with(&scene(&entries), assets(&[("e.spk", script)]));
    s.step_frames(1, DT);
    let stats = s.state.message_stats();
    assert_eq!(stats.sent, 200);
    assert_eq!(stats.delivered, 16_384);
    assert_eq!(stats.dropped_budget, 1 + (200 - 82), "{stats:?}");
    let warnings = log_lines(&s, LogLevel::Warn);
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("a broadcast reached only some receivers")),
        "{warnings:?}"
    );
}

#[test]
fn hot_reload_of_an_imported_module_migrates_dependents() {
    let mut s = game();
    let enemy = id(&s, "Enemy");
    s.step_frames(1, DT);
    assert_eq!(export(&s, enemy, "hp"), Value::Int(8));

    // `Health` gains a field: the enemy's `health` keeps its hp.
    let v2 = COMBAT.replace(
        "    hp: int = 10\n",
        "    hp: int = 10\n    armor: int = 4\n",
    );
    let migrated = s.hot_reload("scripts/lib/combat.spk", &v2).unwrap();
    assert_eq!(migrated, 2, "player and enemy import the module");
    let infos = log_lines(&s, LogLevel::Info);
    // One line per migrated variable, listing what changed.
    let lines: Vec<&String> = infos
        .iter()
        .filter(|l| l.contains("hot reload migrated `health`"))
        .collect();
    assert_eq!(lines.len(), 1, "{infos:?}");
    assert!(
        lines[0].ends_with("to its new type (`Health.armor` was added)"),
        "{lines:?}"
    );

    // A broken module keeps the old code running and reports the error at
    // the import.
    let err = s
        .hot_reload("scripts/lib/combat.spk", "struct Health { hp: nope }")
        .unwrap_err();
    assert!(
        err.iter().any(|d| d
            .message
            .contains("imported module `scripts/lib/combat.spk` has")),
        "{err:?}"
    );
    s.step_frames(1, DT);
    assert!(!s.state.world.contains(enemy), "the old code still runs");
}

#[test]
fn changed_imports_on_disk_are_hot_reloaded() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("scripts/lib")).unwrap();
    let lib = dir.path().join("scripts/lib/num.spk");
    std::fs::write(&lib, "const STEP = 1").unwrap();
    std::fs::write(
        dir.path().join("scripts/count.spk"),
        "import \"scripts/lib/num.spk\"\nexport var n: int = 0\nfn on_update(dt: float) { n += num.STEP }",
    )
    .unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(dir.path()));
    let scene = scene(&[("Counter", "scripts/count.spk")]);
    let mut s = sim_with(&scene, assets);
    let counter = id(&s, "Counter");
    s.step_frames(2, DT);
    assert_eq!(export(&s, counter, "n"), Value::Int(2));
    assert!(s.reload_changed_scripts().is_empty(), "nothing changed yet");

    std::fs::write(&lib, "const STEP = 100").unwrap();
    assert_eq!(
        s.reload_changed_scripts(),
        vec!["scripts/count.spk".to_string()]
    );
    s.step_frames(1, DT);
    assert_eq!(export(&s, counter, "n"), Value::Int(102));

    // A broken import is reported once, not on every poll.
    std::fs::write(&lib, "const STEP = nope").unwrap();
    assert!(s.reload_changed_scripts().is_empty());
    assert!(s.reload_changed_scripts().is_empty());
    let errors = log_lines(&s, LogLevel::Error);
    assert_eq!(errors.len(), 1, "{errors:?}");
}

#[test]
fn import_paths_follow_the_asset_rules() {
    let runtime = ScriptRuntime::new(1_000_000).unwrap();
    let files = assets(&[("scripts/lib/a.spk", "fn f() { }"), ("data/notes.txt", "x")]);
    let check = |src: &str| -> Vec<String> {
        runtime
            .compile_in(files.as_ref(), "scripts/main.spk", src)
            .err()
            .unwrap_or_default()
            .into_iter()
            .map(|d| d.message)
            .collect()
    };
    assert!(check("import \"scripts/lib/a.spk\"\nfn g() { a.f() }").is_empty());
    assert!(check("import \"./scripts/lib/a.spk\"\nfn g() { a.f() }").is_empty());
    let e = check("import \"../secret.spk\"");
    assert!(e[0].starts_with("cannot import `../secret.spk`:"), "{e:?}");
    let e = check("import \"/etc/passwd.spk\"");
    assert!(
        e[0].starts_with("cannot import `/etc/passwd.spk`:"),
        "{e:?}"
    );
    let e = check("import \"data/notes.txt\" as notes");
    assert!(e[0].contains("must have the `.spk` extension"), "{e:?}");
    let e = check("import \"scripts/lib/missing.spk\"");
    assert!(
        e[0].starts_with("cannot import `scripts/lib/missing.spk`:"),
        "{e:?}"
    );
    // Without assets, only the Ember library can be imported.
    let e = runtime
        .compile("scripts/main.spk", "import \"scripts/lib/a.spk\"")
        .unwrap_err();
    assert!(
        e[0].message.contains("not a module of the Ember library"),
        "{e:?}"
    );
    assert!(
        runtime
            .compile(
                "scripts/main.spk",
                "import \"ember/behavior_tree.spk\" as bt\nfn f() -> bt.Status { return bt.check(true) }"
            )
            .is_ok()
    );
}

#[test]
fn check_all_resolves_imports() {
    let runtime = ScriptRuntime::new(1_000_000).unwrap();
    let files = assets(&[
        ("scripts/lib/combat.spk", COMBAT),
        ("scripts/enemy.spk", ENEMY),
        ("scripts/bad.spk", "import \"scripts/lib/none.spk\""),
    ]);
    let diags = runtime.check_all(files.as_ref());
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].path, "scripts/bad.spk");
}

const LIBRARY_USER: &str = "\
import \"ember/state_machine.spk\" as fsm
import \"ember/behavior_tree.spk\" as bt
enum Mode { Idle, Chase, Rest }
var brain = fsm.start(Mode.Idle)
export var changes_log: str = \"\"
export var entered: int = 0
export var changes: int = 0
export var ticks: int = 0
export var tree: str = \"\"

fn on_start() {
    brain.on_enter = fn(now, before) { entered += 1 }
    brain.on_exit = fn(before, next) { changes_log += f\"{before}>{next} \" }
}

fn sees() -> bool { return ticks >= 2 }
fn chase() -> bt.Status {
    tree += \"c\"
    return bt.Status.Running
}
fn patrol() -> bt.Status {
    tree += \"p\"
    return bt.Status.Success
}

fn on_update(dt: float) {
    ticks += 1
    brain.update(dt)
    match brain.state {
        Idle => if sees() { brain.go(Mode.Chase) }
        Chase => if brain.frames >= 2 { brain.go(Mode.Rest) }
        Rest => if brain.after(0.04) { brain.go(brain.previous) }
    }
    changes = brain.changes
    let s = bt.selector([
        fn() => bt.sequence([fn() => bt.check(sees()), fn() => chase()]),
        fn() => patrol(),
    ])
    tree += f\"{s};\"
}
";

#[test]
fn the_ember_library_state_machine_and_behavior_tree() {
    let mut s = sim_with(
        &scene(&[("Brain", "scripts/brain.spk")]),
        assets(&[("scripts/brain.spk", LIBRARY_USER)]),
    );
    let brain = id(&s, "Brain");
    let problems: Vec<String> = log_lines(&s, LogLevel::Error)
        .into_iter()
        .chain(log_lines(&s, LogLevel::Warn))
        .collect();
    assert!(problems.is_empty(), "{problems:?}");
    s.step_frames(7, DT);
    assert_eq!(
        export(&s, brain, "changes_log"),
        Value::str("Mode.Idle>Mode.Chase Mode.Chase>Mode.Rest Mode.Rest>Mode.Chase ")
    );
    assert_eq!(export(&s, brain, "entered"), Value::Int(3));
    assert_eq!(export(&s, brain, "changes"), Value::Int(3));
    // The editor's live view finds the machine and reads its state.
    let machines = s.state.state_machines();
    assert_eq!(machines.len(), 1, "{machines:?}");
    let m = &machines[0];
    assert_eq!(
        (m.entity, m.index, m.variable.as_str()),
        (brain, 0, "brain")
    );
    assert_eq!(m.script, "scripts/brain.spk");
    assert_eq!(m.machine.changes, 3);
    assert_eq!(m.machine.state, "Chase");
    assert_eq!(m.machine.previous, "Rest");
    assert_eq!(m.machine.frames, 0, "changed this frame: {m:?}");
    s.step_frames(1, DT);
    let m = &s.state.state_machines()[0];
    assert_eq!(m.machine.frames, 1);
    assert!((m.machine.elapsed - DT).abs() < 1e-9, "{m:?}");
    let tree = export(&s, brain, "tree");
    assert!(
        tree.as_str()
            .unwrap()
            .starts_with("pStatus.Success;cStatus.Running;cStatus.Running;"),
        "{tree:?}"
    );
}

/// A project's own `Machine` struct is not mistaken for the library's.
#[test]
fn only_library_machines_are_listed() {
    let own = "struct Machine { state: str, previous: str, elapsed: float, frames: int, changes: int }\nvar m = Machine { state: \"a\", previous: \"a\", elapsed: 0.0, frames: 0, changes: 0 }\nimport \"ember/state_machine.spk\" as fsm\nvar words = fsm.start(\"idle\")\nfn on_update(dt: float) { words.update(dt) }";
    let mut s = sim_with(
        &scene(&[("Own", "scripts/own.spk")]),
        assets(&[("scripts/own.spk", own)]),
    );
    s.step_frames(2, DT);
    let machines = s.state.state_machines();
    let names: Vec<&str> = machines.iter().map(|m| m.variable.as_str()).collect();
    assert_eq!(names, ["words"], "{machines:?}");
    assert_eq!(
        machines[0].machine.state, "idle",
        "string states as written"
    );
    assert_eq!(machines[0].machine.frames, 2);
}

#[test]
fn a_project_file_takes_the_place_of_a_library_module() {
    let user = "\
import \"ember/state_machine.spk\"
export var got: int = 0
fn on_start() { got = state_machine.answer() }
";
    let s = sim_with(
        &scene(&[("User", "scripts/user.spk")]),
        assets(&[
            ("scripts/user.spk", user),
            (
                "ember/state_machine.spk",
                "fn answer() -> int { return 42 }",
            ),
        ]),
    );
    let user = id(&s, "User");
    assert_eq!(export(&s, user, "got"), Value::Int(42));
}
