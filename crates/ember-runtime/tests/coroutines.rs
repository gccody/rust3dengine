//! Coroutines in the running engine: the frame's coroutine pass after
//! `on_update`, deterministic order across entities, cancellation when the
//! entity is destroyed, frozen timers on inactive entities, time scale,
//! `wait_signal` on another entity's signal, the debugger (breakpoints in
//! a coroutine, the list of suspended coroutines), hot reload and errors.

use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{EntityId, Script, World};
use ember_runtime::spark::{Resume, Value};
use ember_runtime::{LogLevel, Simulation};

const DT: f64 = 0.1;

fn assets(files: &[(&str, &str)]) -> Arc<dyn AssetSource> {
    let mut w = PakWriter::new();
    for (p, text) in files {
        w.add(p, text.as_bytes().to_vec()).unwrap();
    }
    Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap())
}

/// A scene with one entity per `(name, script)`.
fn scene(entities: &[(&str, &str)]) -> (SceneFile, Vec<EntityId>) {
    let mut w = World::new();
    let ids = entities
        .iter()
        .map(|(name, path)| {
            let id = w.spawn_named(*name);
            w.insert(id, Script::new(*path)).unwrap();
            id
        })
        .collect();
    (
        SceneFile::from_world(&w, "Test", SceneSettings::default()),
        ids,
    )
}

fn sim(scene: &SceneFile, files: &[(&str, &str)]) -> Simulation {
    let mut s = Simulation::new(
        scene,
        assets(files),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    s.start();
    s
}

fn text(sim: &Simulation, id: EntityId, name: &str) -> String {
    sim.state
        .script_export(id, name)
        .and_then(|v: Value| v.as_str().map(str::to_string))
        .unwrap_or_else(|| panic!("no str export {name}"))
}

fn logs(sim: &Simulation, level: LogLevel) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == level)
        .map(|e| e.message.clone())
        .collect()
}

/// Lines `print`ed by script `path`, in order.
fn printed(sim: &Simulation, path: &str) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Info && e.source == path)
        .map(|e| e.message.clone())
        .collect()
}

const SEQUENCE: &str = r#"export var log: str = ""
export var frame: int = 0
fn on_update(dt: float) { frame += 1 }
fn on_start() {
    log += f"start@{frame} "
    wait(0.25)
    log += f"quarter@{frame} "
    wait_frames(2)
    log += f"two@{frame} "
    wait_until(frame >= 7)
    log += f"until@{frame}"
}
"#;

#[test]
fn on_start_sequences_over_frames_after_on_update() {
    let (sc, ids) = scene(&[("A", "a.spk")]);
    let mut s = sim(&sc, &[("a.spk", SEQUENCE)]);
    s.step_frames(10, DT);
    // 0.25 s at 0.1 s a frame: counted from the first frame after the
    // wait, done in the third (frame 3, after its `on_update`).
    assert_eq!(text(&s, ids[0], "log"), "start@0 quarter@3 two@5 until@7");
    assert!(
        logs(&s, LogLevel::Error).is_empty(),
        "{:?}",
        logs(&s, LogLevel::Error)
    );
    assert!(s.debug_coroutines(None).is_empty());
}

const ORDERED: &str = r#"fn on_start() {
    start(tick, "second")
    start(tick, "third")
    print(f"{self.name} first")
}
fn tick(what: str) {
    wait_frames(1)
    print(f"{self.name} {what}")
}
"#;

#[test]
fn coroutines_resume_in_entity_then_start_order() {
    let (sc, _) = scene(&[("a", "o.spk"), ("b", "o.spk")]);
    let mut s = sim(&sc, &[("o.spk", ORDERED)]);
    s.step_frames(3, DT);
    assert_eq!(
        printed(&s, "o.spk"),
        [
            "a first", "b first", "a second", "a third", "b second", "b third"
        ]
    );
}

const BLINKER: &str = r#"export var n: int = 0
fn on_start() { start(blink) }
fn blink() {
    while true {
        n += 1
        wait(0.1)
    }
}
"#;

#[test]
fn destroying_or_deactivating_the_entity_stops_or_freezes_its_coroutines() {
    let (sc, ids) = scene(&[("A", "b.spk"), ("B", "b.spk")]);
    let mut s = sim(&sc, &[("b.spk", BLINKER)]);
    s.step_frames(3, DT);
    let n = |s: &Simulation, i: usize| {
        s.state
            .script_export(ids[i], "n")
            .and_then(|v| v.as_int())
            .unwrap()
    };
    // `start` queues the coroutine: it first runs in frame 1's pass.
    assert_eq!((n(&s, 0), n(&s, 1)), (3, 3));
    assert_eq!(s.debug_coroutines(None).len(), 2);

    // Inactive: frozen, picks up where it was when switched back on.
    s.state.world.set_active(ids[0], false).unwrap();
    s.step_frames(3, DT);
    assert_eq!((n(&s, 0), n(&s, 1)), (3, 6));
    s.state.world.set_active(ids[0], true).unwrap();
    s.step_frames(1, DT);
    assert_eq!((n(&s, 0), n(&s, 1)), (4, 7));

    // Destroyed: its coroutines go with it.
    s.destroy_now(ids[1]);
    s.step_frames(2, DT);
    let left = s.debug_coroutines(None);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].entity, ids[0].0);
    assert!(
        logs(&s, LogLevel::Error).is_empty(),
        "{:?}",
        logs(&s, LogLevel::Error)
    );
}

const TIMES: &str = r#"export var scaled: int = 0
export var real: int = 0
fn on_start() {
    time.set_scale(0.0)
    start(by_game)
    start(by_real)
}
fn by_game() { wait(0.2); scaled = 1 }
fn by_real() { wait_realtime(0.2); real = 1 }
"#;

#[test]
fn wait_uses_game_time_and_wait_realtime_real_time() {
    let (sc, ids) = scene(&[("A", "t.spk")]);
    let mut s = sim(&sc, &[("t.spk", TIMES)]);
    s.step_frames(5, DT);
    let get = |name| s.state.script_export(ids[0], name).and_then(|v| v.as_int());
    assert_eq!(get("scaled"), Some(0), "game time is stopped");
    assert_eq!(get("real"), Some(1));
}

const DOOR: &str = r#"signal opened(by: entity)
export var frame: int = 0
fn on_update(dt: float) {
    frame += 1
    if frame == 3 { opened.emit(self) }
}
"#;

const GUARD: &str = r#"import "door.spk"
export var log: str = ""
fn on_start() {
    let d = world.find("Door").script(door)
    log += "waiting "
    wait_signal(d.opened)
    log += f"opened@{d.frame}"
}
"#;

#[test]
fn wait_signal_resumes_after_another_entity_emits() {
    let (sc, ids) = scene(&[("Door", "door.spk"), ("Guard", "guard.spk")]);
    let mut s = sim(&sc, &[("door.spk", DOOR), ("guard.spk", GUARD)]);
    s.step_frames(2, DT);
    assert_eq!(text(&s, ids[1], "log"), "waiting ");
    let waiting = s.debug_coroutines(Some(ids[1]));
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].kind, "signal");
    assert_eq!(waiting[0].function, "on_start");
    assert_eq!(waiting[0].line, 6);
    assert_eq!(waiting[0].entity_name, "Guard");
    s.step_frames(2, DT);
    // Emitted in frame 3's `on_update`, before that frame's pass.
    assert_eq!(text(&s, ids[1], "log"), "waiting opened@3");
    assert!(
        logs(&s, LogLevel::Error).is_empty(),
        "{:?}",
        logs(&s, LogLevel::Error)
    );
}

const STEPPED: &str = r#"export var log: str = ""
fn on_start() {
    log += "a"
    wait_frames(1)
    log += "b"
    log += "c"
}
"#;

#[test]
fn breakpoints_pause_inside_a_coroutine_and_the_frame_finishes_after() {
    let (sc, ids) = scene(&[("A", "s.spk")]);
    let mut s = Simulation::new(
        &sc,
        assets(&[("s.spk", STEPPED)]),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    s.set_breakpoints("s.spk", &[5]).unwrap();
    s.start();
    assert!(!s.is_debug_paused());
    s.frame(DT);
    assert!(s.is_debug_paused());
    let pause = s.debug_pause().unwrap();
    assert_eq!(pause.frames[0].line, 5);
    assert_eq!(pause.frames[0].function, "on_start");
    assert_eq!(text(&s, ids[0], "log"), "a");
    // The paused coroutine is listed as running.
    let list = s.debug_coroutines(None);
    assert_eq!(list.len(), 1);
    assert!(list[0].running);
    assert!(s.debug_resume(Resume::StepOver));
    assert_eq!(s.debug_pause().unwrap().frames[0].line, 6);
    assert!(!s.debug_resume(Resume::Continue));
    assert_eq!(text(&s, ids[0], "log"), "abc");
    assert!(s.debug_coroutines(None).is_empty());
}

#[test]
fn stepping_over_a_wait_stops_on_the_next_line_when_the_coroutine_resumes() {
    let (sc, ids) = scene(&[("A", "s.spk")]);
    let mut s = Simulation::new(
        &sc,
        assets(&[("s.spk", STEPPED)]),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    s.set_breakpoints("s.spk", &[4]).unwrap();
    s.start();
    assert!(s.is_debug_paused());
    assert_eq!(s.debug_pause().unwrap().frames[0].line, 4);
    // The step finishes the hook at its wait: the game runs on...
    assert!(!s.debug_resume(Resume::StepOver));
    assert_eq!(text(&s, ids[0], "log"), "a");
    // ...and stops on the next line when the coroutine resumes.
    s.frame(DT);
    assert_eq!(s.debug_pause().map(|p| p.frames[0].line), Some(5));
    assert!(!s.debug_resume(Resume::Continue));
    assert_eq!(text(&s, ids[0], "log"), "abc");
}

#[test]
fn hot_reload_stops_coroutines_with_a_warning() {
    let (sc, ids) = scene(&[("A", "b.spk")]);
    let mut s = sim(&sc, &[("b.spk", BLINKER)]);
    s.step_frames(2, DT);
    assert_eq!(s.debug_coroutines(None).len(), 1);
    s.hot_reload("b.spk", &BLINKER.replace("n += 1", "n += 2"))
        .unwrap();
    assert!(s.debug_coroutines(None).is_empty());
    let warned = logs(&s, LogLevel::Warn);
    assert!(
        warned
            .iter()
            .any(|m| m.contains("hot reload stopped 1 coroutine")),
        "{warned:?}"
    );
    let n = s.state.script_export(ids[0], "n").and_then(|v| v.as_int());
    s.step_frames(2, DT);
    assert_eq!(
        s.state.script_export(ids[0], "n").and_then(|v| v.as_int()),
        n
    );
}

const FAULTY: &str = r#"export var after: int = 0
var items: [int]
fn on_start() {
    wait_frames(1)
    after = items[3]
}
fn on_update(dt: float) { }
"#;

#[test]
fn a_coroutine_error_is_reported_with_its_line_and_ends_it() {
    let (sc, _) = scene(&[("A", "f.spk")]);
    let mut s = sim(&sc, &[("f.spk", FAULTY)]);
    s.step_frames(3, DT);
    let errors = logs(&s, LogLevel::Error);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("f.spk:5"), "{errors:?}");
    assert!(s.debug_coroutines(None).is_empty());
}

#[test]
fn per_frame_hooks_cannot_wait() {
    let rt = ember_runtime::ScriptRuntime::new(1_000_000).unwrap();
    for hook in ["on_update", "on_fixed_update", "on_late_update"] {
        let src = format!("fn {hook}(dt: float) {{ wait(1.0) }}");
        let errors = rt.compile("x.spk", &src).unwrap_err();
        assert!(
            errors[0].message.contains(hook),
            "{hook}: {}",
            errors[0].message
        );
    }
    // Event hooks run as coroutines.
    assert!(
        rt.compile("x.spk", "fn on_collision(other: entity) { wait(1.0) }")
            .is_ok()
    );
}
