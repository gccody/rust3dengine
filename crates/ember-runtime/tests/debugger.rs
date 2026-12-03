//! The script debugger in a running simulation: a breakpoint stops the
//! frame in the middle of a hook, the frame does nothing while paused,
//! continuing finishes the frame exactly as an undebugged run would, and
//! stepping, error pauses, hot reload and nested editor actions behave.

use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{EntityId, Script, World};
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

/// A scene of `count` entities named `E0..`, each running `path`.
fn scene(count: usize, path: &str) -> (SceneFile, Vec<EntityId>) {
    let mut w = World::new();
    let ids = (0..count)
        .map(|i| {
            let id = w.spawn_named(format!("E{i}"));
            w.insert(id, Script::new(path)).unwrap();
            id
        })
        .collect();
    (
        SceneFile::from_world(&w, "Test", SceneSettings::default()),
        ids,
    )
}

fn sim(scene: &SceneFile, files: &[(&str, &str)]) -> Simulation {
    Simulation::new(
        scene,
        assets(files),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap()
}

fn int(sim: &Simulation, id: EntityId, name: &str) -> i64 {
    sim.state
        .script_export(id, name)
        .and_then(|v: Value| v.as_int())
        .unwrap_or_else(|| panic!("no int export {name}"))
}

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| e.message.clone())
        .collect()
}

const COUNTER: &str = "export var n: int = 0
export var after: int = 0
fn on_update(dt: float) {
    n += 1
    let doubled = n * 2
    after = doubled
}
";

#[test]
fn breakpoint_stops_the_frame_and_continue_finishes_it() {
    let (sc, ids) = scene(2, "c.spk");
    let mut s = sim(&sc, &[("c.spk", COUNTER)]);
    s.scripts_mut().set_breakpoints("c.spk", &[6]).unwrap();
    s.frame(DT);
    assert!(s.is_debug_paused());
    let pause = s.debug_pause().unwrap();
    assert_eq!(pause.reason, "breakpoint");
    assert_eq!(pause.entity, ids[0].0);
    assert_eq!(pause.entity_name, "E0");
    assert_eq!(pause.frames[0].line, 6);
    assert_eq!(pause.frames[0].path, "c.spk");
    assert!(pause.stack_text().contains("at on_update (c.spk:6:"));

    // Mid-hook: `n` was incremented, `after` not yet written; E1 untouched.
    assert_eq!(int(&s, ids[0], "n"), 1);
    assert_eq!(int(&s, ids[0], "after"), 0);
    assert_eq!(int(&s, ids[1], "n"), 0);
    let scopes = s.debug_scopes(0).unwrap();
    let doubled = scopes.locals.iter().find(|v| v.name == "doubled").unwrap();
    assert_eq!(doubled.value, "2");
    assert_eq!(scopes.globals[0].name, "self");
    assert_eq!(s.debug_watch(0, "n").unwrap().value, "1");
    assert!(s.debug_scopes(5).is_err());

    // The frame does nothing while paused.
    let frame = s.state.time.frame;
    s.frame(DT);
    s.frame(DT);
    assert_eq!(s.state.time.frame, frame);
    assert_eq!(int(&s, ids[1], "n"), 0);

    // Continue: E1 hits the same breakpoint, then the frame completes.
    assert!(s.debug_resume(Resume::Continue));
    assert_eq!(s.debug_pause().unwrap().entity, ids[1].0);
    assert_eq!(int(&s, ids[0], "after"), 2);
    assert!(!s.debug_resume(Resume::Continue));
    assert!(!s.is_debug_paused());
    assert_eq!(int(&s, ids[1], "after"), 2);
    assert!(s.debug_pause().is_none());
    assert!(!s.debug_resume(Resume::Continue));

    // Without breakpoints the game runs freely again.
    s.scripts_mut().set_breakpoints("c.spk", &[]).unwrap();
    s.step_frames(3, DT);
    assert_eq!(int(&s, ids[0], "n"), 4);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

/// A game with physics, messages, spawning and destruction, so that every
/// kind of hook runs.
const BUSY: &str = r#"struct Ping { v: int }
export var log: str = ""
export var t: int = 0
fn on_start() {
    log += " 1"
}
fn on_fixed_update(dt: float) {
    t += 1
}
fn on_update(dt: float) {
    log += " 2"
    if self.name == "E0" {
        world.find("E1").send(Ping { v: t })
    }
    if t == 3 and self.name == "E1" {
        let e = world.spawn("Child")
        e.add_script("busy.spk")
    }
    if t == 5 and self.name == "Child" {
        world.destroy(self)
    }
}
fn on_message(msg: Ping) {
    log += f" m{msg.v}"
}
fn on_destroy() {
    log += " 9"
}
"#;

fn logs(s: &Simulation) -> Vec<String> {
    let mut out = Vec::new();
    let mut ids = s.state.world.entities();
    ids.sort();
    for id in ids {
        if let Some(v) = s.state.script_export(id, "log") {
            out.push(format!("{}: {v:?}", s.state.world.name(id)));
        }
    }
    out
}

#[test]
fn stepping_through_every_hook_matches_an_undebugged_run() {
    let (sc, _) = scene(2, "busy.spk");
    let files = [("busy.spk", BUSY)];

    let mut plain = sim(&sc, &files);
    plain.step_frames(8, DT);
    assert!(errors(&plain).is_empty(), "{:?}", errors(&plain));
    let plain_logs = logs(&plain);
    assert!(
        plain_logs.iter().any(|l| l.contains(" m")),
        "{plain_logs:?}"
    );

    let mut debugged = sim(&sc, &files);
    let lines: Vec<u32> = (1..=30).collect();
    debugged
        .scripts_mut()
        .set_breakpoints("busy.spk", &lines)
        .unwrap();
    let mut pauses = 0;
    for _ in 0..8 {
        debugged.frame(DT);
        while debugged.is_debug_paused() {
            pauses += 1;
            assert!(pauses < 10_000, "runaway");
            let how = match pauses % 4 {
                0 => Resume::Continue,
                1 => Resume::StepOver,
                2 => Resume::StepInto,
                _ => Resume::StepOut,
            };
            debugged.debug_resume(how);
        }
    }
    assert!(pauses > 50, "only {pauses} pauses");
    assert_eq!(plain_logs, logs(&debugged));
    assert_eq!(plain.state.time.frame, debugged.state.time.frame);
    assert!(errors(&debugged).is_empty(), "{:?}", errors(&debugged));
}

#[test]
fn step_over_moves_line_by_line_and_into_the_next_hook() {
    let (sc, ids) = scene(1, "c.spk");
    let mut s = sim(&sc, &[("c.spk", COUNTER)]);
    s.scripts_mut().set_breakpoints("c.spk", &[4]).unwrap();
    s.frame(DT);
    assert_eq!(s.debug_pause().unwrap().frames[0].line, 4);
    s.scripts_mut().set_breakpoints("c.spk", &[]).unwrap();
    let mut lines = Vec::new();
    for _ in 0..2 {
        assert!(s.debug_resume(Resume::StepOver));
        let p = s.debug_pause().unwrap();
        assert_eq!(p.reason, "step");
        lines.push(p.frames[0].line);
    }
    assert_eq!(lines, [5, 6]);
    // Stepping past the end of the hook completes the frame; the step
    // stops at the next script line that runs, in the next frame.
    assert!(!s.debug_resume(Resume::StepOver));
    assert_eq!(int(&s, ids[0], "after"), 2);
    assert_eq!(s.state.time.frame, 1);
    s.frame(DT);
    let p = s.debug_pause().unwrap();
    assert_eq!((p.reason.as_str(), p.frames[0].line), ("step", 4));
    assert_eq!(s.state.time.frame, 2);
    assert!(!s.debug_resume(Resume::Continue));
}

#[test]
fn pause_on_error_shows_the_failing_line_and_continue_reports_it() {
    let src = "export var reached: int = 0
fn on_update(dt: float) {
    let xs: [int] = []
    let i = 3
    reached = xs[i]
}
";
    let (sc, ids) = scene(1, "e.spk");
    let mut s = sim(&sc, &[("e.spk", src)]);
    s.scripts_mut().set_pause_on_error(true);
    s.frame(DT);
    assert!(s.is_debug_paused());
    let p = s.debug_pause().unwrap();
    assert_eq!(p.reason, "error");
    assert!(p.error.as_deref().unwrap().contains("index"), "{p:?}");
    assert_eq!(p.frames[0].line, 5);
    let scopes = s.debug_scopes(0).unwrap();
    assert!(
        scopes
            .locals
            .iter()
            .any(|v| v.name == "i" && v.value == "3")
    );
    assert!(errors(&s).is_empty());
    assert!(!s.debug_resume(Resume::StepOver));
    assert_eq!(errors(&s).len(), 1, "{:?}", errors(&s));
    assert_eq!(int(&s, ids[0], "reached"), 0);
}

#[test]
fn hot_reload_waits_for_the_paused_frame() {
    let (sc, ids) = scene(1, "c.spk");
    let mut s = sim(&sc, &[("c.spk", COUNTER)]);
    s.scripts_mut().set_breakpoints("c.spk", &[6]).unwrap();
    s.frame(DT);
    assert!(s.is_debug_paused());
    // Errors are still reported immediately.
    assert!(
        s.hot_reload("c.spk", "fn on_update(dt: float) { nope }")
            .is_err()
    );
    let changed = COUNTER.replace("n * 2", "n * 10");
    assert_eq!(s.hot_reload("c.spk", &changed).unwrap(), 0);
    s.scripts_mut().set_breakpoints("c.spk", &[]).unwrap();
    // The paused call finishes with the old code...
    assert!(!s.debug_resume(Resume::Continue));
    assert_eq!(int(&s, ids[0], "after"), 2);
    // ...and the next frame runs the new one.
    s.frame(DT);
    assert_eq!(int(&s, ids[0], "after"), 20);
}

#[test]
fn editor_actions_while_paused_run_to_completion() {
    let src = "export var n: int = 0
fn on_update(dt: float) {
    n += 1
}
fn on_destroy() {
    n += 1000
}
";
    let (sc, ids) = scene(2, "d.spk");
    let mut s = sim(&sc, &[("d.spk", src)]);
    s.scripts_mut().set_breakpoints("d.spk", &[3, 6]).unwrap();
    s.frame(DT);
    assert_eq!(s.debug_pause().unwrap().entity, ids[0].0);
    // Destroying the other entity runs its on_destroy without pausing on
    // the breakpoint inside it.
    let removed = s.destroy_now(ids[1]);
    assert_eq!(removed, [ids[1]]);
    assert!(s.is_debug_paused());
    assert_eq!(s.debug_pause().unwrap().entity, ids[0].0);
    assert!(!s.debug_resume(Resume::Continue));
    assert_eq!(int(&s, ids[0], "n"), 1);
    assert!(!s.state.world.contains(ids[1]));
}

#[test]
fn destroying_the_paused_entity_abandons_its_call() {
    let (sc, ids) = scene(2, "c.spk");
    let mut s = sim(&sc, &[("c.spk", COUNTER)]);
    s.scripts_mut().set_breakpoints("c.spk", &[6]).unwrap();
    s.frame(DT);
    assert_eq!(s.debug_pause().unwrap().entity, ids[0].0);
    s.destroy_now(ids[0]);
    // The rest of the frame continues with the next entity.
    s.scripts_mut().set_breakpoints("c.spk", &[]).unwrap();
    if s.is_debug_paused() {
        assert!(!s.debug_resume(Resume::Continue));
    }
    s.frame(DT);
    assert_eq!(int(&s, ids[1], "after"), 4);
    assert!(!s.state.world.contains(ids[0]));
}

#[test]
fn pause_request_stops_at_the_next_line() {
    let (sc, ids) = scene(1, "c.spk");
    let mut s = sim(&sc, &[("c.spk", COUNTER)]);
    s.frame(DT);
    s.scripts_mut().request_pause();
    s.frame(DT);
    let p = s.debug_pause().unwrap();
    assert_eq!(p.reason, "pause");
    assert_eq!(p.frames[0].line, 4);
    assert_eq!(int(&s, ids[0], "n"), 1);
    assert!(!s.debug_resume(Resume::Continue));
    assert_eq!(int(&s, ids[0], "n"), 2);
}

#[test]
fn breakpoints_in_initializers_are_not_hit() {
    let src = "fn seed() -> int {
    return 7
}
var seeded: int = seed()
export var n: int = 0
fn on_start() {
    n = seeded + 1
}
";
    let (sc, ids) = scene(1, "i.spk");
    let mut s = sim(&sc, &[("i.spk", src)]);
    s.scripts_mut().set_breakpoints("i.spk", &[2, 7]).unwrap();
    s.start();
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    // The initializer ran to completion; `on_start` stopped.
    assert!(s.is_debug_paused());
    assert_eq!(s.debug_pause().unwrap().frames[0].line, 7);
    assert_eq!(s.debug_watch(0, "seeded").unwrap().value, "7");
    assert_eq!(int(&s, ids[0], "n"), 0);
    assert!(!s.debug_resume(Resume::Continue));
    assert_eq!(int(&s, ids[0], "n"), 8);
}
