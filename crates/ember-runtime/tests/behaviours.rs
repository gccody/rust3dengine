//! Several scripts per entity and how they reach each other: run order,
//! per-script fields, messages dispatched by type, typed script handles,
//! signals connected in the scene (also inside prefab instances) and in
//! code, hot reload, the debugger stopping in a connected function, and
//! the warnings for connections that cannot work.

use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::prefab::PrefabCache;
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{EntityId, FieldValue, Script, ScriptEntry, SignalConnection, World};
use ember_runtime::spark::{Resume, Value};
use ember_runtime::{LogLevel, Simulation};

const DT: f64 = 1.0 / 60.0;

fn assets(files: &[(&str, &str)]) -> Arc<dyn AssetSource> {
    let mut w = PakWriter::new();
    for (p, text) in files {
        w.add(p, text.as_bytes().to_vec()).unwrap();
    }
    Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap())
}

fn sim_of(w: &World, files: &[(&str, &str)]) -> Simulation {
    let scene = SceneFile::from_world(w, "Test", SceneSettings::default());
    Simulation::new(
        &scene,
        assets(files),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap()
}

fn log(sim: &Simulation) -> Vec<String> {
    sim.state.log.entries().map(|e| e.message.clone()).collect()
}

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| e.message.clone())
        .collect()
}

fn warnings(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Warn)
        .map(|e| e.message.clone())
        .collect()
}

fn scripts(paths: &[&str]) -> Script {
    let mut entries: Vec<ScriptEntry> = paths.iter().map(|p| ScriptEntry::new(*p)).collect();
    let first = entries.remove(0);
    let mut s = Script::from_entries(vec![first]).unwrap();
    for e in entries {
        s.push(e);
    }
    s
}

#[test]
fn every_script_of_an_entity_runs_in_list_order() {
    let a = "export var speed = 1.0\nfn on_start() { print(f\"a start {speed}\") }\nfn on_update(dt: float) { print(\"a update\") }\nfn on_destroy() { print(\"a destroy\") }";
    let b = "export var speed = 2.0\nexport var only_b = 7\nfn on_start() { print(f\"b start {speed}\") }\nfn on_update(dt: float) { print(\"b update\") }\nfn on_destroy() { print(\"b destroy\") }";
    let mut w = World::new();
    let first = w.spawn_named("First");
    let mut s = scripts(&["a.spk", "b.spk"]);
    s.more[0]
        .fields
        .insert("speed".into(), FieldValue::Float(5.0));
    w.insert(first, s).unwrap();
    let second = w.spawn_named("Second");
    w.insert(second, Script::new("a.spk")).unwrap();
    let mut sim = sim_of(&w, &[("a.spk", a), ("b.spk", b)]);
    sim.start();
    sim.frame(DT);
    assert_eq!(
        log(&sim),
        [
            "a start 1.0",
            "b start 5.0",
            "a start 1.0",
            "a update",
            "b update",
            "a update"
        ]
    );
    assert_eq!(sim.state.script_paths(first), ["a.spk", "b.spk"]);
    // Exports per script; the entity-wide lookup takes the first.
    let b_fields = sim.state.script_exports_at(first, 1);
    assert_eq!(b_fields[0], ("speed".to_string(), Value::Float(5.0)));
    assert_eq!(
        sim.state.script_export(first, "speed"),
        Some(Value::Float(1.0))
    );
    assert_eq!(
        sim.state.script_export(first, "only_b"),
        Some(Value::Int(7))
    );
    sim.state
        .set_script_export_at(first, 1, "speed", Value::Float(9.0))
        .unwrap();
    assert_eq!(
        sim.state.script_exports_at(first, 1)[0].1,
        Value::Float(9.0)
    );

    // Disabling the first script destroys only its instance.
    sim.state.log.clear();
    sim.state.world.get_mut::<Script>(first).unwrap().disabled = true;
    sim.frame(DT);
    let l = log(&sim);
    assert!(l.contains(&"a destroy".to_string()), "{l:?}");
    assert!(!l.contains(&"b destroy".to_string()), "{l:?}");
    assert_eq!(sim.state.script_paths(first), ["b.spk"]);
    // Adding a script at run time starts it without touching the others.
    sim.state.log.clear();
    sim.state
        .world
        .get_mut::<Script>(first)
        .unwrap()
        .push(ScriptEntry::new("a.spk"));
    sim.frame(DT);
    assert_eq!(sim.state.script_paths(first), ["b.spk", "a.spk"]);
    assert!(log(&sim).contains(&"a start 1.0".to_string()));
    assert!(!log(&sim).contains(&"b start 5.0".to_string()));
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
}

#[test]
fn messages_reach_every_script_with_a_handler_for_their_type() {
    let types = "enum Hit { Small, Big(int) }\nstruct Heal { amount: int }";
    let armor =
        "import \"types.spk\"\nexport var hits = 0\nfn on_message(h: types.Hit) { hits += 1 }";
    let health = "import \"types.spk\"\nexport var hp = 10\n\
        fn on_message(h: types.Hit) { match h {\n Small => hp -= 1\n Big(n) => hp -= n\n} }\n\
        fn on_message(h: types.Heal, from: entity) { hp += h.amount }";
    let sender = "import \"types.spk\"\nexport var target: entity\nfn on_start() {\n target.send(types.Hit.Big(3))\n target.send(types.Heal { amount: 1 })\n target.send(\"nobody\")\n}";
    let mut w = World::new();
    let knight = w.spawn_named("Knight");
    w.insert(knight, scripts(&["armor.spk", "health.spk"]))
        .unwrap();
    let s = w.spawn_named("Sender");
    let mut sc = Script::new("sender.spk");
    sc.fields
        .insert("target".into(), FieldValue::Entity(knight));
    w.insert(s, sc).unwrap();
    let mut sim = sim_of(
        &w,
        &[
            ("types.spk", types),
            ("armor.spk", armor),
            ("health.spk", health),
            ("sender.spk", sender),
        ],
    );
    sim.start();
    sim.frame(DT);
    assert_eq!(sim.state.script_export(knight, "hits"), Some(Value::Int(1)));
    assert_eq!(sim.state.script_export(knight, "hp"), Some(Value::Int(8)));
    let w = warnings(&sim);
    assert!(
        w.iter()
            .any(|m| m.contains("`str` was dropped") && m.contains("accept `Hit`, `Heal`")),
        "{w:?}"
    );
}

const HEALTH: &str = "\
export var hp = 10.0
pub let max = 10.0
signal died(by: entity)
signal hurt(amount: float)
pub fn damage(amount: float, by: entity) -> bool {
    hp -= amount
    hurt.emit(amount)
    if hp <= 0.0 {
        died.emit(by)
        return true
    }
    return false
}
pub fn heal() { hp = max }
";

#[test]
fn handles_read_write_and_call_other_scripts() {
    let sword = "\
import \"health.spk\"
export var target: entity
pub var events: [str] = []
fn on_start() {
    let h = target.script(health)
    events.push(f\"valid {h.valid()} {self.script(health).valid()}\")
    h.hp = 4.0
    events.push(f\"hp {h.hp} max {h.max}\")
    let killed = h.damage(5.0, self)
    events.push(f\"killed {killed} hp {h.hp}\")
    h.heal()
    events.push(f\"healed {h.hp}\")
}
fn has(e: entity) -> bool { return e.has_field(\"hp\") }
pub fn poke() { target.script(health).hp = 1.0 }
";
    let mut w = World::new();
    let knight = w.spawn_named("Knight");
    w.insert(knight, Script::new("health.spk")).unwrap();
    let s = w.spawn_named("Sword");
    let mut sc = Script::new("sword.spk");
    sc.fields
        .insert("target".into(), FieldValue::Entity(knight));
    w.insert(s, sc).unwrap();
    let mut sim = sim_of(&w, &[("health.spk", HEALTH), ("sword.spk", sword)]);
    sim.start();
    let log = sim.state.script_global(s, "events").unwrap().to_string();
    assert_eq!(
        log,
        r#"["valid true false", "hp 4.0 max 10.0", "killed true hp -1.0", "healed 10.0"]"#,
        "{:?}",
        errors(&sim)
    );
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
}

#[test]
fn handle_errors_name_the_entity_and_the_script() {
    let a = "\
import \"b.spk\"
export var other: entity
var last = \"\"
pub fn ping() -> int { return other.script(b).pong() }
fn on_start() { last = str(other.script(b).level) }
";
    let b = "\
import \"a.spk\"
export var other: entity
pub var level = 3
pub fn pong() -> int { return other.script(a).ping() }
";
    let mut w = World::new();
    let ea = w.spawn_named("A");
    let eb = w.spawn_named("B");
    let mut sa = Script::new("a.spk");
    sa.fields.insert("other".into(), FieldValue::Entity(ea));
    w.insert(ea, sa).unwrap();
    let mut sb = Script::new("b.spk");
    sb.fields.insert("other".into(), FieldValue::Entity(ea));
    w.insert(eb, sb).unwrap();
    let mut sim = sim_of(&w, &[("a.spk", a), ("b.spk", b)]);
    sim.start();
    // `a` asks itself for `b`: the entity does not run it.
    let e = errors(&sim);
    assert!(
        e.iter()
            .any(|m| m.contains("does not run the `b` script") && m.contains("\"A\"")),
        "{e:?}"
    );
    // Re-entering a running instance (a → b → a) is refused clearly.
    sim.state.log.clear();
    sim.state
        .set_script_export(ea, "other", Value::Entity(eb.0))
        .unwrap();
    sim.state
        .set_script_export(eb, "other", Value::Entity(ea.0))
        .unwrap();
    let r = sim.call_script_function(ea, "ping", &[]);
    let msg = r.unwrap_err();
    assert!(msg.contains("while that script is running"), "{msg}");
}

const DOOR: &str = "\
signal opened(by: entity)
export var opens = 0
fn on_update(dt: float) {
    if opens == 0 {
        opens += 1
        opened.emit(self)
    }
}
";

const LAMP: &str = "\
export var lit = 0
export var tag = \"\"
pub var events: [str] = []
pub fn turn_on(by: entity, label: str) {
    lit += 1
    tag = label
    events.push(f\"on {label}\")
}
pub fn count() { events.push(\"count\") }
";

fn connection(target: EntityId, function: &str, args: Vec<FieldValue>) -> SignalConnection {
    SignalConnection {
        signal: "opened".into(),
        target,
        function: function.into(),
        args,
        ..SignalConnection::default()
    }
}

#[test]
fn scene_connections_call_the_target_right_after_the_emit() {
    let mut w = World::new();
    let door = w.spawn_named("Door");
    let lamp = w.spawn_named("Lamp");
    let mut s = Script::new("door.spk");
    s.connections.push(connection(
        lamp,
        "turn_on",
        vec![FieldValue::Str("hall".into())],
    ));
    s.connections.push(connection(lamp, "count", Vec::new()));
    w.insert(door, s).unwrap();
    w.insert(lamp, Script::new("lamp.spk")).unwrap();
    let mut sim = sim_of(&w, &[("door.spk", DOOR), ("lamp.spk", LAMP)]);
    sim.start();
    sim.frame(DT);
    assert_eq!(
        sim.state.script_export(lamp, "lit"),
        Some(Value::Int(1)),
        "{:?}",
        log(&sim)
    );
    assert_eq!(
        sim.state.script_global(lamp, "events").unwrap().to_string(),
        r#"["on hall", "count"]"#
    );
    let rec = sim.state.recent_signals();
    assert_eq!(rec.len(), 2);
    assert_eq!(rec[0].signal, "opened");
    assert_eq!(rec[0].target, lamp);
    // Names as they were, for the debugger once entities are destroyed.
    assert_eq!(
        (rec[0].source_name.as_str(), rec[0].target_name.as_str()),
        ("Door", "Lamp")
    );
    assert!(rec[0].editor);
    assert!(warnings(&sim).is_empty(), "{:?}", warnings(&sim));

    // Hot reload of the target keeps the connection working with the
    // new code.
    sim.hot_reload("lamp.spk", &LAMP.replace("lit += 1", "lit += 10"))
        .unwrap();
    sim.state
        .set_script_export(door, "opens", Value::Int(0))
        .unwrap();
    sim.frame(DT);
    assert_eq!(sim.state.script_export(lamp, "lit"), Some(Value::Int(11)));
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
}

#[test]
fn connections_made_in_code_follow_the_scene_ones() {
    let listener = "\
import \"door.spk\"
export var the_door: entity
pub var heard: [str] = []
fn on_start() { the_door.script(door).opened.connect(on_open) }
fn on_open(by: entity) {
    heard.push(f\"open by {by == the_door}\")
    the_door.script(door).opened.disconnect(on_open)
}
";
    let mut w = World::new();
    let door = w.spawn_named("Door");
    w.insert(door, Script::new("door.spk")).unwrap();
    let l = w.spawn_named("Listener");
    let mut s = Script::new("listener.spk");
    s.fields.insert("the_door".into(), FieldValue::Entity(door));
    w.insert(l, s).unwrap();
    let mut sim = sim_of(&w, &[("door.spk", DOOR), ("listener.spk", listener)]);
    sim.start();
    assert_eq!(sim.state.code_connections().len(), 1);
    sim.frame(DT);
    assert_eq!(
        sim.state.script_global(l, "heard").unwrap().to_string(),
        r#"["open by true"]"#,
        "{:?}",
        errors(&sim)
    );
    assert!(sim.state.code_connections().is_empty());
    // Destroying an entity drops the connections that touch it.
    sim.call_script_function(l, "on_start", &[]).unwrap();
    assert_eq!(sim.state.code_connections().len(), 1);
    sim.state.destroy(l);
    sim.frame(DT);
    assert!(sim.state.code_connections().is_empty());
}

#[test]
fn lambdas_connect_to_signals_and_go_away_on_reload() {
    let listener = "\
import \"door.spk\"
export var the_door: entity
pub var heard: [str] = []
fn on_start() {
    let tag = \"first\"
    the_door.script(door).opened.connect(fn(by: entity) {
        heard.push(f\"{tag} {by == the_door}\")
    })
}
";
    let mut w = World::new();
    let door = w.spawn_named("Door");
    w.insert(door, Script::new("door.spk")).unwrap();
    let l = w.spawn_named("Listener");
    let mut s = Script::new("listener.spk");
    s.fields.insert("the_door".into(), FieldValue::Entity(door));
    w.insert(l, s).unwrap();
    let mut sim = sim_of(&w, &[("door.spk", DOOR), ("listener.spk", listener)]);
    sim.start();
    assert_eq!(sim.state.code_connections().len(), 1);
    sim.frame(DT);
    assert_eq!(
        sim.state.script_global(l, "heard").unwrap().to_string(),
        r#"["first true"]"#,
        "{:?}",
        errors(&sim)
    );
    // The lambda belongs to the old code: a reload of the listener drops
    // its connection.
    sim.hot_reload("listener.spk", &listener.replace("first", "second"))
        .unwrap();
    assert!(sim.state.code_connections().is_empty());
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
}

#[test]
fn interface_handles_reach_any_script_that_implements_the_interface() {
    let shared = "interface Damageable {\n    fn hurt(amount: float)\n}\n";
    let barrel = "\
import \"shared.spk\"
implements shared.Damageable
pub var hp = 10.0
pub fn hurt(amount: float) { hp -= amount }
";
    let crate_src = "\
import \"shared.spk\"
implements shared.Damageable
pub var dents = 0
pub fn hurt(amount: float) { dents += 1 }
";
    let sword = "\
import \"shared.spk\"
export var a: entity
export var b: entity
export var c: entity
pub var results: [str] = []
fn on_start() {
    for e in [a, b, c] {
        let d = e.script(shared.Damageable)
        if d.valid() {
            d.hurt(4.0)
            results.push(\"hit\")
        } else {
            results.push(\"skip\")
        }
    }
}
";
    let mut w = World::new();
    let a = w.spawn_named("Barrel");
    w.insert(a, Script::new("barrel.spk")).unwrap();
    let b = w.spawn_named("Crate");
    w.insert(b, Script::new("crate.spk")).unwrap();
    let c = w.spawn_named("Rock");
    let s = w.spawn_named("Sword");
    let mut script = Script::new("sword.spk");
    script.fields.insert("a".into(), FieldValue::Entity(a));
    script.fields.insert("b".into(), FieldValue::Entity(b));
    script.fields.insert("c".into(), FieldValue::Entity(c));
    w.insert(s, script).unwrap();
    let mut sim = sim_of(
        &w,
        &[
            ("shared.spk", shared),
            ("barrel.spk", barrel),
            ("crate.spk", crate_src),
            ("sword.spk", sword),
        ],
    );
    sim.start();
    sim.frame(DT);
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    assert_eq!(
        sim.state.script_global(s, "results").unwrap().to_string(),
        r#"["hit", "hit", "skip"]"#
    );
    assert_eq!(sim.state.script_global(a, "hp"), Some(Value::Float(6.0)));
    assert_eq!(sim.state.script_global(b, "dents"), Some(Value::Int(1)));
}

#[test]
fn prefab_instances_connect_to_their_own_entities() {
    // A prefab "Door" with a child "Lamp", the door's signal connected to
    // the lamp: every instance's door lights its own lamp.
    let files = [("door.spk", DOOR), ("lamp.spk", LAMP)];
    let mut pw = World::new();
    let door = pw.spawn_named("Door");
    let lamp = pw.spawn_named("Lamp");
    pw.set_parent(lamp, Some(door)).unwrap();
    let mut s = Script::new("door.spk");
    s.connections.push(connection(
        lamp,
        "turn_on",
        vec![FieldValue::Str("prefab".into())],
    ));
    pw.insert(door, s).unwrap();
    pw.insert(lamp, Script::new("lamp.spk")).unwrap();
    let mut cache = PrefabCache::new(assets(&files));
    let created = cache
        .create_prefab(&mut pw, door, "prefabs/door.prefab.ron")
        .unwrap();
    let spawner = "\
var doors: [entity] = []
fn on_start() {
    doors.push(world.instantiate(\"prefabs/door.prefab.ron\", vec3(0.0, 0.0, 0.0)))
    doors.push(world.instantiate(\"prefabs/door.prefab.ron\", vec3(5.0, 0.0, 0.0)))
}
";
    let mut w = World::new();
    let sp = w.spawn_named("Spawner");
    w.insert(sp, Script::new("spawner.spk")).unwrap();
    let mut sim = sim_of(
        &w,
        &[
            files[0],
            files[1],
            ("spawner.spk", spawner),
            ("prefabs/door.prefab.ron", created.text.as_str()),
        ],
    );
    sim.start();
    sim.step_frames(2, DT);
    let doors: Vec<EntityId> = match sim.state.script_global(sp, "doors").unwrap() {
        Value::Array(a) => a
            .borrow()
            .iter()
            .map(|v| EntityId(v.as_entity().unwrap()))
            .collect(),
        other => panic!("{other:?}"),
    };
    assert_eq!(doors.len(), 2);
    for d in doors {
        let lamp = sim.state.world.children(d)[0];
        assert_eq!(
            sim.state.script_export(lamp, "lit"),
            Some(Value::Int(1)),
            "{:?}",
            log(&sim)
        );
    }
    assert!(warnings(&sim).is_empty(), "{:?}", warnings(&sim));
}

#[test]
fn broken_connections_warn_once_at_play() {
    let mut w = World::new();
    let door = w.spawn_named("Door");
    let lamp = w.spawn_named("Lamp");
    let mut s = Script::new("door.spk");
    // Wrong argument type, unknown function, unknown signal.
    s.connections
        .push(connection(lamp, "turn_on", vec![FieldValue::Int(3)]));
    s.connections.push(connection(lamp, "explode", Vec::new()));
    s.connections.push(SignalConnection {
        signal: "closed".into(),
        ..connection(lamp, "count", Vec::new())
    });
    w.insert(door, s).unwrap();
    w.insert(lamp, Script::new("lamp.spk")).unwrap();
    let mut sim = sim_of(&w, &[("door.spk", DOOR), ("lamp.spk", LAMP)]);
    sim.start();
    sim.step_frames(3, DT);
    let warns = warnings(&sim);
    let check = |needle: &str| {
        assert_eq!(
            warns.iter().filter(|m| m.contains(needle)).count(),
            1,
            "`{needle}` in {warns:#?}"
        );
    };
    check("`turn_on` does not take the signal's values (by: entity)");
    check("no script of \"Lamp\" has a `pub fn explode`");
    check("declares no signal `closed`");
    assert_eq!(sim.state.script_export(lamp, "lit"), Some(Value::Int(0)));
}

#[test]
fn the_debugger_stops_in_a_connected_function() {
    let mut w = World::new();
    let door = w.spawn_named("Door");
    let lamp = w.spawn_named("Lamp");
    let mut s = Script::new("door.spk");
    s.connections.push(connection(
        lamp,
        "turn_on",
        vec![FieldValue::Str("x".into())],
    ));
    w.insert(door, s).unwrap();
    w.insert(lamp, Script::new("lamp.spk")).unwrap();
    let mut sim = sim_of(&w, &[("door.spk", DOOR), ("lamp.spk", LAMP)]);
    sim.start();
    sim.set_breakpoints("lamp.spk", &[5]).unwrap();
    sim.frame(DT);
    let pause = sim.debug_pause().expect("paused in turn_on");
    assert_eq!(pause.entity, lamp.0);
    assert_eq!(pause.frames[0].function, "turn_on");
    assert!(!sim.debug_resume(Resume::Continue));
    assert_eq!(sim.state.script_export(lamp, "lit"), Some(Value::Int(1)));
}

#[test]
fn signal_feedback_loops_are_cut_off() {
    let ping = "\
signal again()
export var n = 0
fn on_start() { again.emit() }
pub fn bounce() {
    n += 1
    again.emit()
}
";
    let mut w = World::new();
    let e = w.spawn_named("Loop");
    let mut s = Script::new("ping.spk");
    s.connections.push(SignalConnection {
        signal: "again".into(),
        target: e,
        function: "bounce".into(),
        ..SignalConnection::default()
    });
    w.insert(e, s).unwrap();
    let mut sim = sim_of(&w, &[("ping.spk", ping)]);
    sim.start();
    sim.frame(DT);
    assert!(
        warnings(&sim)
            .iter()
            .any(|m| m.contains("signal budget exceeded")),
        "{:?}",
        warnings(&sim)
    );
}

const DYING_HEALTH: &str = "\
signal died()
export var health = 1.0
pub fn hurt(damage: float) {
    health -= damage
    if health <= 0.0 {
        died.emit()
        world.destroy(self)
    }
}
fn on_update(dt: float) { hurt(1.0) }
";

#[test]
fn a_self_destroying_emitter_reaches_handlers_on_itself_and_others() {
    // The Health template's pattern: `died.emit()` then `world.destroy(self)`.
    // The destroy waits for the end of the frame, so every connected
    // function runs: one on the dying entity (connected in code by a
    // sibling script, Lena's enemy brain), one on another entity
    // connected in code, and one connected in the editor.
    let brain = "\
import \"health.spk\"
fn on_start() { self.script(health).died.connect(on_died) }
fn on_died() { print(f\"{self.name} brain heard died\") }
";
    let score = "\
import \"health.spk\"
export var enemy: entity
pub var kills = 0
fn on_start() { enemy.script(health).died.connect(on_kill) }
fn on_kill() { kills += 1 }
pub fn editor_kill() { print(\"editor connection ran\") }
";
    let mut w = World::new();
    let enemy = w.spawn_named("Enemy");
    let board = w.spawn_named("Score");
    let mut s = scripts(&["health.spk", "brain.spk"]);
    if let Some(slot) = s.slot_mut(0) {
        slot.connections.push(SignalConnection {
            signal: "died".into(),
            target: board,
            function: "editor_kill".into(),
            ..SignalConnection::default()
        });
    }
    w.insert(enemy, s).unwrap();
    let mut sc = Script::new("score.spk");
    sc.fields.insert("enemy".into(), FieldValue::Entity(enemy));
    w.insert(board, sc).unwrap();
    let mut sim = sim_of(
        &w,
        &[
            ("health.spk", DYING_HEALTH),
            ("brain.spk", brain),
            ("score.spk", score),
        ],
    );
    sim.start();
    sim.frame(DT);
    let log = log(&sim);
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    assert!(
        log.iter().any(|l| l == "Enemy brain heard died"),
        "same-entity handler: {log:?}"
    );
    assert!(
        log.iter().any(|l| l == "editor connection ran"),
        "editor connection: {log:?}"
    );
    assert_eq!(sim.state.script_global(board, "kills"), Some(Value::Int(1)));
    // The emitter is gone at the end of the frame, with its connections.
    assert!(!sim.state.world.contains(enemy));
    assert!(sim.state.code_connections().is_empty());
}
