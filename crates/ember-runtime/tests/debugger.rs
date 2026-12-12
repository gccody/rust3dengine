//! The script debugger in a running simulation: a breakpoint stops the
//! frame in the middle of a hook, the frame does nothing while paused,
//! continuing finishes the frame exactly as an undebugged run would, and
//! stepping, error pauses, hot reload and nested editor actions behave.

use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::input::Key;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{
    EntityId, FloatRange, ParticleEmitter, Script, ScriptEntry, Transform, World,
};
use ember_runtime::scripts::OriginKind;
use ember_runtime::spark::{Resume, Value};
use ember_runtime::{LogLevel, Simulation, particles};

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
    s.set_breakpoints("c.spk", &[6]).unwrap();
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
    s.set_breakpoints("c.spk", &[]).unwrap();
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
    debugged.set_breakpoints("busy.spk", &lines).unwrap();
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
    s.set_breakpoints("c.spk", &[4]).unwrap();
    s.frame(DT);
    assert_eq!(s.debug_pause().unwrap().frames[0].line, 4);
    s.set_breakpoints("c.spk", &[]).unwrap();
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
    s.set_pause_on_error(true);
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
fn pause_on_error_stops_after_a_send_to_an_unset_entity_and_continue_goes_on() {
    let src = "export var target: entity
export var after: int = 0
fn on_update(dt: float) {
    target.send(1)
    after += 1
}
";
    let (sc, ids) = scene(1, "e.spk");
    let mut s = sim(&sc, &[("e.spk", src)]);
    s.set_pause_on_error(true);
    s.frame(DT);
    assert!(s.is_debug_paused());
    let p = s.debug_pause().unwrap();
    assert_eq!(p.reason, "warning");
    assert!(p.error.as_deref().unwrap().contains("not set"), "{p:?}");
    assert_eq!(p.frames[0].line, 4);
    // Continue runs the rest of the hook.
    assert!(!s.debug_resume(Resume::Continue));
    assert_eq!(int(&s, ids[0], "after"), 1);
    assert!(errors(&s).is_empty());
    // Without the option the game only warns.
    s.set_pause_on_error(false);
    s.frame(DT);
    assert!(!s.is_debug_paused());
    assert_eq!(int(&s, ids[0], "after"), 2);
}

#[test]
fn hot_reload_waits_for_the_paused_frame() {
    let (sc, ids) = scene(1, "c.spk");
    let mut s = sim(&sc, &[("c.spk", COUNTER)]);
    s.set_breakpoints("c.spk", &[6]).unwrap();
    s.frame(DT);
    assert!(s.is_debug_paused());
    // Errors are still reported immediately.
    assert!(
        s.hot_reload("c.spk", "fn on_update(dt: float) { nope }")
            .is_err()
    );
    let changed = COUNTER.replace("n * 2", "n * 10");
    assert_eq!(s.hot_reload("c.spk", &changed).unwrap(), 0);
    s.set_breakpoints("c.spk", &[]).unwrap();
    // The paused call finishes with the old code...
    assert!(!s.debug_resume(Resume::Continue));
    assert_eq!(int(&s, ids[0], "after"), 2);
    // ...and the next frame runs the new one.
    s.frame(DT);
    assert_eq!(int(&s, ids[0], "after"), 20);
}

#[test]
fn a_fix_saved_while_paused_on_an_error_applies_before_the_frame_continues() {
    let broken = "export var reached: int = 0
fn on_update(dt: float) {
    let xs: [int] = []
    reached = xs[3]
}
";
    let fixed = "export var reached: int = 0
fn on_update(dt: float) {
    reached = 7
}
";
    let (sc, ids) = scene(3, "f.spk");
    let mut s = sim(&sc, &[("f.spk", broken)]);
    s.set_pause_on_error(true);
    s.frame(DT);
    assert!(s.is_debug_paused());
    assert_eq!(s.debug_pause().unwrap().entity, ids[0].0);
    // The user fixes and saves the script while paused, then continues once.
    assert_eq!(s.hot_reload("f.spk", fixed).unwrap(), 0);
    assert!(
        !s.debug_resume(Resume::Continue),
        "the other instances run the fix instead of stopping on the old error"
    );
    assert_eq!(
        errors(&s).len(),
        1,
        "only the paused call failed: {:?}",
        errors(&s)
    );
    assert_eq!(
        int(&s, ids[0], "reached"),
        0,
        "the paused call ended with its error"
    );
    assert_eq!(int(&s, ids[1], "reached"), 7);
    assert_eq!(int(&s, ids[2], "reached"), 7);
    s.frame(DT);
    assert!(!s.is_debug_paused());
    assert_eq!(int(&s, ids[0], "reached"), 7);
}

#[test]
fn a_fix_written_to_disk_while_paused_applies_before_the_frame_continues() {
    use ember_runtime::core::assets::FsAssetSource;
    let dir = tempfile::tempdir().unwrap();
    let broken = "export var reached: int = 0
fn on_update(dt: float) {
    let xs: [int] = []
    reached = xs[3]
}
";
    std::fs::write(dir.path().join("g.spk"), broken).unwrap();
    let (sc, ids) = scene(2, "g.spk");
    let mut s = Simulation::new(
        &sc,
        Arc::new(FsAssetSource::new(dir.path())),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    s.set_pause_on_error(true);
    s.frame(DT);
    assert!(s.is_debug_paused());
    // Saved by another program (an external code editor).
    std::fs::write(
        dir.path().join("g.spk"),
        "export var reached: int = 0\nfn on_update(dt: float) {\n    reached = 5\n}\n",
    )
    .unwrap();
    assert!(!s.debug_resume(Resume::Continue));
    assert_eq!(int(&s, ids[1], "reached"), 5);
}

#[test]
fn a_fix_that_does_not_compile_is_reported_when_the_game_continues() {
    use ember_runtime::core::assets::FsAssetSource;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("h.spk"), COUNTER).unwrap();
    let (sc, ids) = scene(1, "h.spk");
    let mut s = Simulation::new(
        &sc,
        Arc::new(FsAssetSource::new(dir.path())),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    s.set_breakpoints("h.spk", &[4]).unwrap();
    s.frame(DT);
    assert!(s.is_debug_paused());
    // Another program saves a version that does not compile.
    std::fs::write(
        dir.path().join("h.spk"),
        "fn on_update(dt: float) {\n    n += \n}\n",
    )
    .unwrap();
    s.set_breakpoints("h.spk", &[]).unwrap();
    assert!(!s.debug_resume(Resume::Continue));
    let errs = errors(&s);
    assert!(
        errs.iter().any(|e| e.contains("h.spk was not reloaded")),
        "{errs:?}"
    );
    assert!(int(&s, ids[0], "n") >= 1, "the old version kept running");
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
    s.set_breakpoints("d.spk", &[3, 6]).unwrap();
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
fn pause_request_stops_at_the_next_line() {
    let (sc, ids) = scene(1, "c.spk");
    let mut s = sim(&sc, &[("c.spk", COUNTER)]);
    s.frame(DT);
    s.request_debug_pause();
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
    s.set_breakpoints("i.spk", &[2, 7]).unwrap();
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

fn messages(s: &Simulation) -> Vec<String> {
    s.state.log.entries().map(|e| e.message.clone()).collect()
}

fn translation(s: &Simulation, id: EntityId) -> Vec3 {
    let snap = s.snapshot();
    let rec = snap.entities.iter().find(|r| r.id == id).unwrap();
    rec.transform.unwrap().translation
}

#[test]
fn loading_a_scene_while_paused_abandons_the_paused_call() {
    let a = "export var kind: str = \"a\"
export var hits: int = 0
fn on_update(dt: float) {
    hits += 1
    self.position = vec3(9, 9, 9)
}
";
    let b = "export var kind: str = \"b\"
export var hits: int = 0
fn on_update(dt: float) {
    hits += 1
}
";
    let (scene_a, _) = scene(2, "a.spk");
    let (scene_b, ids) = scene(2, "b.spk");
    let mut s = sim(&scene_a, &[("a.spk", a), ("b.spk", b)]);
    s.set_breakpoints("a.spk", &[5]).unwrap();
    s.frame(DT);
    assert!(s.is_debug_paused());
    s.load_scene(&scene_b).unwrap();
    assert!(!s.is_debug_paused(), "the paused call belonged to scene A");
    assert!(s.debug_pause().is_none());
    assert!(
        messages(&s).iter().any(|m| m.contains("abandoned")),
        "{:?}",
        messages(&s)
    );
    assert!(!s.debug_resume(Resume::Continue));
    s.frame(DT);
    for &id in &ids {
        // Scene B's own instances run, once per frame, and nothing of the
        // abandoned call leaked into them.
        assert_eq!(
            s.state.script_export(id, "kind"),
            Some(Value::str("b")),
            "entity {id}"
        );
        assert_eq!(int(&s, id, "hits"), 1, "entity {id}");
        assert_ne!(translation(&s, id), Vec3::splat(9.0), "entity {id}");
    }
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn destroying_the_paused_entity_runs_its_on_destroy_and_drops_the_call() {
    let src = "export var n: int = 0
export var after: int = 0
export var got: int = 0
fn on_update(dt: float) {
    n += 1
    after = n
}
fn on_destroy() {
    world.find(\"E1\").send(n + 100)
}
fn on_message(v: int) {
    got = v
}
";
    let (sc, ids) = scene(2, "c.spk");
    let mut s = sim(&sc, &[("c.spk", src)]);
    s.set_breakpoints("c.spk", &[6]).unwrap();
    s.frame(DT);
    assert_eq!(s.debug_pause().unwrap().entity, ids[0].0);
    s.destroy_now(ids[0]);
    assert!(!s.is_debug_paused());
    assert!(messages(&s).iter().any(|m| m.contains("abandoned")));
    s.set_breakpoints("c.spk", &[]).unwrap();
    // The rest of the paused frame runs with the next one.
    s.frame(DT);
    assert!(!s.state.world.contains(ids[0]));
    // on_destroy ran on the instance as the call left it (n == 1).
    assert_eq!(int(&s, ids[1], "got"), 101);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn exports_of_the_paused_instance_can_be_edited() {
    let (sc, ids) = scene(1, "c.spk");
    let mut s = sim(&sc, &[("c.spk", COUNTER)]);
    s.set_breakpoints("c.spk", &[5]).unwrap();
    s.frame(DT);
    assert!(s.is_debug_paused());
    assert_eq!(int(&s, ids[0], "n"), 1);
    s.state
        .set_script_export(ids[0], "n", Value::Int(100))
        .unwrap();
    assert_eq!(int(&s, ids[0], "n"), 100);
    assert!(!s.debug_resume(Resume::Continue));
    assert_eq!(int(&s, ids[0], "after"), 200);
}

#[test]
fn the_last_frame_stays_drawn_while_paused() {
    let src = "export var n: int = 0
fn on_update(dt: float) {
    n += 1
    ui.text(f\"n {n}\", vec2(10, 10), 16.0, vec3(1, 1, 1))
    debug.line(vec3(0, 0, 0), vec3(1, 0, 0), vec3(1, 0, 0))
}
";
    let (sc, _) = scene(1, "h.spk");
    let mut s = sim(&sc, &[("h.spk", src)]);
    s.frame(DT);
    let hud = s.hud_commands().to_vec();
    assert!(!hud.is_empty());
    assert_eq!(s.debug_lines().len(), 1);
    s.set_breakpoints("h.spk", &[4]).unwrap();
    s.frame(DT);
    assert!(s.is_debug_paused());
    // The paused frame cleared its own lists; the previous frame's show.
    assert!(s.state.ui.is_empty());
    assert_eq!(s.hud_commands(), hud.as_slice());
    assert_eq!(s.debug_lines().len(), 1);
    s.set_breakpoints("h.spk", &[]).unwrap();
    assert!(!s.debug_resume(Resume::Continue));
    assert!(!s.hud_commands().is_empty());
    assert_ne!(s.hud_commands(), hud.as_slice(), "the new frame's text");
}

#[test]
fn loaded_scene_is_logged_after_the_new_scene_started() {
    let starter = "fn on_start() {
    print(\"started b\")
}
";
    let (scene_a, _) = scene(1, "c.spk");
    let (scene_b, _) = scene(1, "s.spk");
    let ron = scene_b.to_ron().unwrap();
    let mut s = sim(
        &scene_a,
        &[
            ("c.spk", COUNTER),
            ("s.spk", starter),
            ("b.scene.ron", &ron),
        ],
    );
    s.frame(DT);
    s.state.requested_scene = Some("b.scene.ron".into());
    s.frame(DT);
    let log = messages(&s);
    let started = log.iter().position(|m| m.contains("started b"));
    let loaded = log
        .iter()
        .position(|m| m.contains("loaded scene b.scene.ron"));
    assert!(
        started.is_some() && loaded.is_some() && started < loaded,
        "{log:?}"
    );
}

/// Particles advance when a frame finishes: while a script is paused in
/// the middle of one they stay frozen, and continuing advances them by
/// exactly that frame.
#[test]
fn particles_freeze_while_a_script_is_paused() {
    let mut w = World::new();
    let id = w.spawn_named("Emitter");
    w.insert(id, Transform::default()).unwrap();
    w.insert(
        id,
        ParticleEmitter {
            rate: 200.0,
            lifetime: FloatRange { min: 1.0, max: 1.0 },
            seed: 7,
            ..ParticleEmitter::default()
        },
    )
    .unwrap();
    w.insert(id, Script::new("c.spk")).unwrap();
    let sc = SceneFile::from_world(&w, "Test", SceneSettings::default());
    let mut s = sim(&sc, &[("c.spk", COUNTER)]);
    let id = s
        .state
        .world
        .entities()
        .into_iter()
        .find(|&e| s.state.world.has::<ParticleEmitter>(e))
        .unwrap();
    let count = |s: &Simulation| particles::status(&s.state.world, id).1;
    s.step_frames(10, DT);
    let before = count(&s);
    assert!(before > 0);

    s.set_breakpoints("c.spk", &[6]).unwrap();
    s.frame(DT);
    assert!(s.is_debug_paused());
    for _ in 0..60 {
        s.absorb_paused_input();
        s.frame(DT);
    }
    assert_eq!(count(&s), before);

    s.set_breakpoints("c.spk", &[]).unwrap();
    assert!(!s.debug_resume(Resume::Continue));
    // 200 per second: three or four in one 1/60 s frame.
    let after = count(&s);
    assert!(
        (before + 3..=before + 4).contains(&after),
        "{before} -> {after}"
    );
}

/// Hosts call `absorb_paused_input` every frame while the game does not
/// run; a frame stopped in the debugger is only suspended, so the rest of
/// it still sees the keys and text it was given.
#[test]
fn input_of_the_paused_frame_survives_absorbing() {
    let src = "export var presses: int = 0
export var typed: int = 0
fn on_update(dt: float) {
    let first = presses
    if input.key_pressed(\"Space\") { presses += 1 }
    if input.text() == \"a\" { typed += 1 }
}
";
    let (sc, ids) = scene(1, "k.spk");
    let mut s = sim(&sc, &[("k.spk", src)]);
    s.frame(DT);
    s.set_breakpoints("k.spk", &[4]).unwrap();
    s.state.input.press_key(Key::Space);
    s.state.input.push_text("a");
    s.frame(DT);
    assert!(s.is_debug_paused());
    for _ in 0..3 {
        s.absorb_paused_input();
        s.frame(DT);
    }
    s.set_breakpoints("k.spk", &[]).unwrap();
    assert!(!s.debug_resume(Resume::Continue));
    assert_eq!(int(&s, ids[0], "presses"), 1);
    assert_eq!(int(&s, ids[0], "typed"), 1);
    // The edges were consumed by that frame.
    s.frame(DT);
    assert_eq!(int(&s, ids[0], "presses"), 1);
    assert_eq!(int(&s, ids[0], "typed"), 1);
}

/// Messages to inactive entities are dropped by the resumable frame too,
/// and an entity deactivated by an earlier `on_start` of the same pass
/// starts only once it is active.
#[test]
fn the_debuggable_frame_skips_inactive_entities() {
    let manager = "fn on_start() {
    let t = world.find(\"E1\")
    t.active = false
    t.send(1)
}
";
    let panel = "export var started: int = 0
export var hits: int = 0
fn on_start() {
    started += 1
}
fn on_message(n: int) {
    hits += n
}
";
    let mut w = World::new();
    let m = w.spawn_named("E0");
    w.insert(m, Script::new("m.spk")).unwrap();
    let p = w.spawn_named("E1");
    w.insert(p, Script::new("p.spk")).unwrap();
    let sc = SceneFile::from_world(&w, "Test", SceneSettings::default());
    let mut s = sim(&sc, &[("m.spk", manager), ("p.spk", panel)]);
    s.set_debugging(true);
    s.frame(DT);
    s.frame(DT);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    assert_eq!(int(&s, p, "started"), 0);
    assert_eq!(int(&s, p, "hits"), 0);
    assert_eq!(s.state.message_stats().dropped_inactive, 1);
}

#[test]
fn watches_read_entity_properties_like_the_script() {
    // A local entity (`other`), as in `on_collision(other: entity)`.
    let src = "export var target: entity
fn on_start() {
    target = world.find(\"E1\")
}
fn on_update(dt: float) {
    let other = target
    let far = other.position.y + 1.0
}
";
    let (sc, ids) = scene(2, "w.spk");
    let mut s = sim(&sc, &[("w.spk", src)]);
    s.set_breakpoints("w.spk", &[7]).unwrap();
    s.frame(DT);
    assert!(s.is_debug_paused(), "{:?}", errors(&s));
    let paused = s.debug_pause().unwrap().entity;
    let me = if paused == ids[0].0 { "E0" } else { "E1" };
    assert_eq!(s.debug_watch(0, "other.name").unwrap().value, "\"E1\"");
    assert_eq!(
        s.debug_watch(0, "self.name").unwrap().value,
        format!("\"{me}\"")
    );
    assert_eq!(
        s.debug_watch(0, "other.position.y + 2").unwrap().value,
        "2.0"
    );
    assert_eq!(
        s.debug_watch(0, "other.name + \"!\" == \"E1!\"")
            .unwrap()
            .value,
        "true"
    );
    // Host methods could change the game: refused with the reason.
    let err = s.debug_watch(0, "other.has_tag(\"x\")").unwrap_err();
    assert!(err.contains("do not call"), "{err}");
    let err = s.debug_watch(0, "other.nope").unwrap_err();
    assert!(err.contains("no property `nope`"), "{err}");
    // The paused call is intact after the watches.
    assert!(s.is_debug_paused());
    assert!(s.debug_watch(0, "far").is_err(), "not yet assigned");
    s.debug_resume(Resume::Continue);
    s.set_breakpoints("w.spk", &[]).unwrap();
    s.frame(DT);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn watches_read_public_variables_through_script_handles() {
    let health = "pub var health: int = 7
export var armor: float = 1.5
var secret: int = 3
pub fn hit() { health -= 1 }
";
    let shield = "pub var armor: float = 4.0\n";
    let src = "import \"health.spk\"
fn on_update(dt: float) {
    let other = world.find(\"Target\")
    let h = other.script(health)
    let left = h.health - 1
}
";
    let mut w = World::new();
    let me = w.spawn_named("Me");
    w.insert(me, Script::new("w.spk")).unwrap();
    let target = w.spawn_named("Target");
    let mut scripts = Script::new("health.spk");
    scripts.push(ScriptEntry::new("shield.spk"));
    w.insert(target, scripts).unwrap();
    let sc = SceneFile::from_world(&w, "Test", SceneSettings::default());
    let mut s = sim(
        &sc,
        &[
            ("w.spk", src),
            ("health.spk", health),
            ("shield.spk", shield),
        ],
    );
    s.set_breakpoints("w.spk", &[5]).unwrap();
    s.frame(DT);
    assert!(s.is_debug_paused(), "{:?}", errors(&s));
    assert_eq!(s.debug_watch(0, "h.health").unwrap().value, "7");
    assert_eq!(s.debug_watch(0, "h.health * 2").unwrap().value, "14");
    assert_eq!(
        s.debug_watch(0, "h.entity.name").unwrap().value,
        "\"Target\""
    );
    // Private variables stay private, as in the compiler.
    let err = s.debug_watch(0, "h.secret").unwrap_err();
    assert!(err.contains("no property `secret`"), "{err}");
    // Two scripts with the member: named, not guessed.
    let err = s.debug_watch(0, "h.armor").unwrap_err();
    assert!(err.contains("health.spk, shield.spk"), "{err}");
    s.debug_resume(Resume::Continue);
    s.set_breakpoints("w.spk", &[]).unwrap();
    s.frame(DT);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn breakpoint_conditions_hit_counts_and_logpoints() {
    use ember_runtime::scripts::{BreakpointRule, HitCount};
    use std::collections::BTreeMap;
    let (sc, ids) = scene(1, "c.spk");
    let mut s = sim(&sc, &[("c.spk", COUNTER)]);
    let rule = |r: BreakpointRule| BTreeMap::from([(6, r)]);
    s.set_breakpoints("c.spk", &[6]).unwrap();

    // A condition: only the frame where it holds stops.
    s.set_breakpoint_rules(
        "c.spk",
        &rule(BreakpointRule {
            condition: Some("n == 3".into()),
            ..BreakpointRule::default()
        }),
    )
    .unwrap();
    s.step_frames(2, DT);
    assert!(!s.is_debug_paused());
    s.frame(DT);
    assert!(s.is_debug_paused());
    assert_eq!(int(&s, ids[0], "n"), 3);
    assert!(!s.debug_resume(Resume::Continue));

    // A hit count (counted from the rule's change): the second hit stops.
    s.set_breakpoint_rules(
        "c.spk",
        &rule(BreakpointRule {
            hit_count: Some(HitCount::Equals(2)),
            ..BreakpointRule::default()
        }),
    )
    .unwrap();
    s.frame(DT);
    assert!(!s.is_debug_paused());
    s.frame(DT);
    assert!(s.is_debug_paused());
    assert_eq!(int(&s, ids[0], "n"), 5);
    assert!(!s.debug_resume(Resume::Continue));
    s.frame(DT);
    assert!(!s.is_debug_paused(), "only the second hit stops");

    // A logpoint logs with the frame's values and never stops.
    s.set_breakpoint_rules(
        "c.spk",
        &rule(BreakpointRule {
            log: Some("n={n} d={doubled} {{x}} {nope}".into()),
            ..BreakpointRule::default()
        }),
    )
    .unwrap();
    s.step_frames(2, DT);
    assert!(!s.is_debug_paused());
    let logged: Vec<(String, String)> = s
        .state
        .log
        .entries()
        .filter(|e| e.source == "c.spk:6")
        .map(|e| (format!("{:?}", e.level), e.message.clone()))
        .collect();
    assert_eq!(logged.len(), 2, "{logged:?}");
    assert_eq!(logged[1].1, "n=8 d=16 {x} <nope: no variable named `nope`>");
    assert_eq!(int(&s, ids[0], "after"), 16);

    // A condition that cannot be checked stops and says why.
    s.set_breakpoint_rules(
        "c.spk",
        &rule(BreakpointRule {
            condition: Some("n + 1".into()),
            ..BreakpointRule::default()
        }),
    )
    .unwrap();
    s.frame(DT);
    assert!(s.is_debug_paused());
    let warned = s
        .state
        .log
        .entries()
        .any(|e| e.level == LogLevel::Warn && e.message.contains("not a bool"));
    assert!(warned);
    assert!(!s.debug_resume(Resume::Continue));
    assert!(
        s.set_breakpoint_rules(
            "c.spk",
            &rule(BreakpointRule {
                hit_count: Some(HitCount::Every(0)),
                ..BreakpointRule::default()
            }),
        )
        .is_err()
    );
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

/// Priya's report: stopped in a function a signal called, the stack had
/// one frame and stepping off its end landed in an unrelated script.
#[test]
fn a_signal_handler_shows_its_emitter_and_stepping_off_it_does_not_wander() {
    let door = "\
signal opened(by: entity)
export var ticks: int = 0
fn on_update(dt: float) {
    ticks += 1
    announce()
}
fn announce() {
    opened.emit(self)
}
";
    let alarm = "\
import \"door.spk\"
export var gate: entity
export var heard: int = 0
fn on_start() {
    gate.script(door).opened.connect(on_open)
}
fn on_open(by: entity) {
    heard += 1
    let twice = heard * 2
}
";
    let other = "\
export var n: int = 0
fn on_update(dt: float) {
    n += 1
}
";
    let mut w = World::new();
    let d = w.spawn_named("Door");
    w.insert(d, Script::new("door.spk")).unwrap();
    let a = w.spawn_named("Alarm");
    let mut script = Script::new("alarm.spk");
    script
        .fields
        .insert("gate".into(), ember_runtime::core::FieldValue::Entity(d));
    w.insert(a, script).unwrap();
    let o = w.spawn_named("Other");
    w.insert(o, Script::new("other.spk")).unwrap();
    let sc = SceneFile::from_world(&w, "Test", SceneSettings::default());
    let mut s = sim(
        &sc,
        &[
            ("door.spk", door),
            ("alarm.spk", alarm),
            ("other.spk", other),
        ],
    );
    s.set_breakpoints("alarm.spk", &[8]).unwrap();
    s.frame(DT);
    let p = s.debug_pause().expect("paused in the connected function");
    assert_eq!((p.entity, p.frames[0].line), (a.0, 8));
    assert_eq!(p.frames.len(), 1, "the connected function runs on its own");
    let origin = p.origin.clone().expect("the emitter is shown");
    assert_eq!(
        (origin.kind, origin.name.as_str()),
        (OriginKind::Signal, "opened")
    );
    assert_eq!((origin.source, origin.source_name.as_str()), (d.0, "Door"));
    let where_: Vec<(&str, u32)> = origin
        .frames
        .iter()
        .map(|f| (f.function.as_str(), f.line))
        .collect();
    assert_eq!(where_, [("announce", 8), ("on_update", 5)]);
    assert!(
        p.stack_text()
            .contains("called by signal `opened` emitted by entity"),
        "{}",
        p.stack_text()
    );
    // Step over to the end of the handler, then off it: the emitter has
    // returned, so the game goes on instead of stopping in `other.spk`.
    s.set_breakpoints("alarm.spk", &[]).unwrap();
    assert!(s.debug_resume(Resume::StepOver));
    assert_eq!(s.debug_pause().unwrap().frames[0].line, 9);
    assert!(!s.debug_resume(Resume::StepOver));
    assert!(!s.is_debug_paused());
    s.frame(DT);
    assert!(!s.is_debug_paused(), "{:?}", s.debug_pause());
    assert_eq!(int(&s, o, "n"), 2);
    assert_eq!(int(&s, a, "heard"), 2);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

/// The same for a message handler: the sender's lines are shown, and
/// stepping off the handler goes on with the game (the next receiver of a
/// broadcast is still where a step stops).
#[test]
fn a_message_handler_shows_its_sender_and_stepping_off_it_does_not_wander() {
    let sender = "\
import \"hits.spk\"
export var target: entity
fn on_update(dt: float) {
    strike()
}
fn strike() {
    target.send(hits.Hit { damage: 3 })
}
";
    let receiver = "\
import \"hits.spk\"
export var hp: int = 100
fn on_message(msg: hits.Hit) {
    hp -= msg.damage
    let left = hp
}
";
    let other = "\
export var n: int = 0
fn on_update(dt: float) {
    n += 1
}
";
    let mut w = World::new();
    let r = w.spawn_named("Target");
    w.insert(r, Script::new("receiver.spk")).unwrap();
    let a = w.spawn_named("Attacker");
    let mut script = Script::new("attacker.spk");
    script
        .fields
        .insert("target".into(), ember_runtime::core::FieldValue::Entity(r));
    w.insert(a, script).unwrap();
    let o = w.spawn_named("Other");
    w.insert(o, Script::new("other.spk")).unwrap();
    let sc = SceneFile::from_world(&w, "Test", SceneSettings::default());
    let mut s = sim(
        &sc,
        &[
            ("hits.spk", "struct Hit { damage: int }"),
            ("attacker.spk", sender),
            ("receiver.spk", receiver),
            ("other.spk", other),
        ],
    );
    s.set_breakpoints("receiver.spk", &[4]).unwrap();
    s.frame(DT);
    let p = s.debug_pause().expect("paused in the handler");
    assert_eq!((p.entity, p.frames[0].line), (r.0, 4));
    let origin = p.origin.clone().expect("the sender is shown");
    assert_eq!(
        (origin.kind, origin.name.as_str()),
        (OriginKind::Message, "hits.Hit")
    );
    assert_eq!(
        (origin.source, origin.source_name.as_str()),
        (a.0, "Attacker")
    );
    let where_: Vec<(&str, u32)> = origin
        .frames
        .iter()
        .map(|f| (f.function.as_str(), f.line))
        .collect();
    assert_eq!(where_, [("strike", 7), ("on_update", 4)]);
    assert!(
        p.stack_text()
            .contains("called by message `hits.Hit` sent by entity"),
        "{}",
        p.stack_text()
    );
    s.set_breakpoints("receiver.spk", &[]).unwrap();
    assert!(s.debug_resume(Resume::StepOver));
    assert_eq!(s.debug_pause().unwrap().frames[0].line, 5);
    assert!(!s.debug_resume(Resume::StepOver));
    assert!(!s.is_debug_paused());
    let said = s
        .state
        .log
        .entries()
        .any(|e| e.message.contains("stepped out of an `on_message` handler"));
    assert!(said, "the console says why the game went on");
    s.frame(DT);
    assert!(!s.is_debug_paused(), "{:?}", s.debug_pause());
    assert_eq!(int(&s, o, "n"), 2);
    assert_eq!(int(&s, r, "hp"), 94);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

const HANDLE_TARGET: &str = "export var hits: int = 0
pub fn hit(amount: int) -> int {
    hits += amount
    let left = 10 - hits
    return left
}
";

const HANDLE_CALLER: &str = "import \"target.spk\"
export var got: int = 0
export var after: int = 0
fn on_update(dt: float) {
    let t = world.find(\"Target\").script(target)
    got = t.hit(3)
    after = got + 1
}
";

/// A caller entity whose `on_update` calls `hit` of the target's script
/// through a handle.
fn handle_game() -> (Simulation, EntityId, EntityId) {
    let mut w = World::new();
    let caller = w.spawn_named("Caller");
    w.insert(caller, Script::new("caller.spk")).unwrap();
    let target = w.spawn_named("Target");
    w.insert(target, Script::new("target.spk")).unwrap();
    let sc = SceneFile::from_world(&w, "Test", SceneSettings::default());
    let s = sim(
        &sc,
        &[("caller.spk", HANDLE_CALLER), ("target.spk", HANDLE_TARGET)],
    );
    (s, caller, target)
}

fn frames(s: &Simulation) -> Vec<(String, u32)> {
    s.debug_pause()
        .unwrap()
        .frames
        .iter()
        .map(|f| (f.path.clone(), f.line))
        .collect()
}

#[test]
fn breakpoints_in_functions_called_through_handles_stop_with_the_whole_stack() {
    let (mut s, caller, target) = handle_game();
    s.set_breakpoints("target.spk", &[4]).unwrap();
    s.frame(DT);
    assert!(s.is_debug_paused(), "{:?}", errors(&s));
    let p = s.debug_pause().unwrap();
    assert_eq!(p.reason, "breakpoint");
    assert_eq!(p.entity, target.0);
    assert_eq!(p.script, "target.spk");
    // The called function, then the caller waiting at the handle call.
    assert_eq!(
        frames(&s),
        [("target.spk".to_string(), 4), ("caller.spk".to_string(), 6)]
    );
    assert_eq!(p.frames[0].function, "hit");
    // Locals and watches of both: frame 0 is `hit`, frame 1 `on_update`.
    let scopes = s.debug_scopes(0).unwrap();
    assert!(
        scopes
            .locals
            .iter()
            .any(|v| v.name == "amount" && v.value == "3")
    );
    assert!(
        scopes
            .globals
            .iter()
            .any(|v| v.name == "hits" && v.value == "3")
    );
    assert_eq!(s.debug_watch(0, "hits + amount").unwrap().value, "6");
    let outer = s.debug_scopes(1).unwrap();
    assert!(outer.locals.iter().any(|v| v.name == "t"), "{outer:?}");
    assert!(outer.globals.iter().any(|v| v.name == "got"));
    assert_eq!(s.debug_watch(1, "got").unwrap().value, "0");
    assert!(s.debug_scopes(2).is_err());
    // Exports of the paused callee stay readable.
    assert_eq!(int(&s, target, "hits"), 3);

    // Continue: the result reaches the caller, the frame completes.
    assert!(!s.debug_resume(Resume::Continue));
    assert_eq!(int(&s, caller, "got"), 7);
    assert_eq!(int(&s, caller, "after"), 8);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    // It stops again next frame, and the game goes on normally after.
    s.frame(DT);
    assert!(s.is_debug_paused());
    s.set_breakpoints("target.spk", &[]).unwrap();
    assert!(!s.debug_resume(Resume::Continue));
    assert_eq!(int(&s, caller, "got"), 4);
    s.frame(DT);
    assert_eq!(int(&s, caller, "got"), 1);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn step_into_enters_a_handle_call_and_step_out_returns_to_the_caller() {
    let (mut s, caller, _) = handle_game();
    s.set_breakpoints("caller.spk", &[6]).unwrap();
    s.frame(DT);
    assert_eq!(frames(&s), [("caller.spk".to_string(), 6)]);
    // Step Into: the first line of `hit` on the target.
    assert!(s.debug_resume(Resume::StepInto));
    assert_eq!(
        frames(&s),
        [("target.spk".to_string(), 3), ("caller.spk".to_string(), 6)]
    );
    assert!(s.debug_resume(Resume::StepOver));
    assert_eq!(frames(&s)[0], ("target.spk".to_string(), 4));
    // Step Out: back in the caller at the call site (the calling line,
    // right after the call returned, like Rider and Visual Studio); Step
    // Over then finishes the line, assigning the result.
    assert!(s.debug_resume(Resume::StepOut));
    assert_eq!(frames(&s), [("caller.spk".to_string(), 6)]);
    assert_eq!(s.debug_pause().unwrap().reason, "step");
    assert_eq!(int(&s, caller, "after"), 0);
    assert!(s.debug_resume(Resume::StepOver));
    assert_eq!(frames(&s), [("caller.spk".to_string(), 7)]);
    assert_eq!(int(&s, caller, "got"), 7);
    assert_eq!(int(&s, caller, "after"), 0);
    assert!(!s.debug_resume(Resume::Continue));
    assert_eq!(int(&s, caller, "after"), 8);

    // Stepping off the end of the called function also lands on the
    // call site.
    s.frame(DT);
    assert!(s.debug_resume(Resume::StepInto));
    let mut steps = 0;
    while frames(&s).len() > 1 && steps < 10 {
        assert!(s.debug_resume(Resume::StepOver));
        steps += 1;
    }
    assert_eq!(frames(&s), [("caller.spk".to_string(), 6)]);
    assert!(s.debug_resume(Resume::StepOver));
    assert_eq!(frames(&s), [("caller.spk".to_string(), 7)]);
    // Step Over a handle call does not stop inside it.
    s.set_breakpoints("caller.spk", &[]).unwrap();
    assert!(!s.debug_resume(Resume::Continue));
    s.set_breakpoints("caller.spk", &[6]).unwrap();
    s.frame(DT);
    assert!(s.debug_resume(Resume::StepOver));
    assert_eq!(frames(&s), [("caller.spk".to_string(), 7)]);
    assert!(!s.debug_resume(Resume::Continue));
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn an_error_in_a_paused_handle_call_fails_the_caller_at_the_call() {
    let target = "pub fn hit(amount: int) -> int {
    let zero = amount - amount
    return 10 / zero
}
";
    let mut w = World::new();
    let caller = w.spawn_named("Caller");
    w.insert(caller, Script::new("caller.spk")).unwrap();
    let t = w.spawn_named("Target");
    w.insert(t, Script::new("target.spk")).unwrap();
    let sc = SceneFile::from_world(&w, "Test", SceneSettings::default());
    let mut s = sim(
        &sc,
        &[("caller.spk", HANDLE_CALLER), ("target.spk", target)],
    );
    s.set_breakpoints("target.spk", &[3]).unwrap();
    s.frame(DT);
    assert!(s.is_debug_paused());
    assert!(!s.debug_resume(Resume::Continue));
    let errs = errors(&s);
    assert!(
        errs.iter()
            .any(|e| e.contains("in `target.hit`") && e.contains("division by zero")),
        "{errs:?}"
    );
    assert_eq!(int(&s, caller, "after"), 0);
    // The target's instance is back: the next call works up to the error.
    s.set_breakpoints("target.spk", &[]).unwrap();
    s.frame(DT);
    assert!(!s.is_debug_paused());
}

#[test]
fn loading_a_scene_while_a_handle_call_is_paused_abandons_both_calls() {
    let (mut s, _, _) = handle_game();
    s.set_breakpoints("target.spk", &[4]).unwrap();
    s.frame(DT);
    assert!(s.is_debug_paused());
    // The same scene again: fresh instances, nothing of the abandoned
    // calls leaks into them.
    let mut w = World::new();
    let caller = w.spawn_named("Caller");
    w.insert(caller, Script::new("caller.spk")).unwrap();
    let target = w.spawn_named("Target");
    w.insert(target, Script::new("target.spk")).unwrap();
    s.load_scene(&SceneFile::from_world(&w, "Test", SceneSettings::default()))
        .unwrap();
    assert!(!s.is_debug_paused());
    assert!(s.debug_pause().is_none());
    s.set_breakpoints("target.spk", &[]).unwrap();
    s.frame(DT);
    let caller = s.state.world.find_by_name("Caller").unwrap();
    let target = s.state.world.find_by_name("Target").unwrap();
    assert_eq!(int(&s, caller, "got"), 7);
    assert_eq!(int(&s, target, "hits"), 3);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn handle_calls_inside_handle_calls_pause_and_step_out_level_by_level() {
    let mid = "import \"target.spk\"
pub fn relay(n: int) -> int {
    let t = world.find(\"Target\").script(target)
    let r = t.hit(n)
    return r * 100
}
";
    let caller = "import \"mid.spk\"
export var got: int = 0
fn on_update(dt: float) {
    let m = world.find(\"Mid\").script(mid)
    got = m.relay(2)
    got += 1
}
";
    let mut w = World::new();
    let c = w.spawn_named("Caller");
    w.insert(c, Script::new("caller.spk")).unwrap();
    let m = w.spawn_named("Mid");
    w.insert(m, Script::new("mid.spk")).unwrap();
    let t = w.spawn_named("Target");
    w.insert(t, Script::new("target.spk")).unwrap();
    let sc = SceneFile::from_world(&w, "Test", SceneSettings::default());
    let mut s = sim(
        &sc,
        &[
            ("caller.spk", caller),
            ("mid.spk", mid),
            ("target.spk", HANDLE_TARGET),
        ],
    );
    s.set_breakpoints("target.spk", &[4]).unwrap();
    s.frame(DT);
    assert_eq!(
        frames(&s),
        [
            ("target.spk".to_string(), 4),
            ("mid.spk".to_string(), 4),
            ("caller.spk".to_string(), 5)
        ]
    );
    assert_eq!(s.debug_watch(1, "n").unwrap().value, "2");
    // Each Step Out stops at the call site one level up.
    assert!(s.debug_resume(Resume::StepOut));
    assert_eq!(
        frames(&s),
        [("mid.spk".to_string(), 4), ("caller.spk".to_string(), 5)]
    );
    assert!(s.debug_resume(Resume::StepOver));
    assert_eq!(frames(&s)[0], ("mid.spk".to_string(), 5));
    assert_eq!(s.debug_watch(0, "r").unwrap().value, "8");
    assert!(s.debug_resume(Resume::StepOut));
    assert_eq!(frames(&s), [("caller.spk".to_string(), 5)]);
    assert!(s.debug_resume(Resume::StepOver));
    assert_eq!(frames(&s), [("caller.spk".to_string(), 6)]);
    assert!(!s.debug_resume(Resume::Continue));
    assert_eq!(int(&s, c, "got"), 801);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn a_coroutine_waits_at_a_paused_handle_call_and_steps_back_into_it() {
    let caller_src = "import \"target.spk\"
export var got: int = 0
fn on_start() { start(drive) }
fn drive() {
    wait_frames(1)
    let t = world.find(\"Target\").script(target)
    got = t.hit(2)
    got += 100
}
";
    let mut w = World::new();
    let caller = w.spawn_named("Caller");
    w.insert(caller, Script::new("caller.spk")).unwrap();
    let target = w.spawn_named("Target");
    w.insert(target, Script::new("target.spk")).unwrap();
    let sc = SceneFile::from_world(&w, "Test", SceneSettings::default());
    let mut s = sim(
        &sc,
        &[("caller.spk", caller_src), ("target.spk", HANDLE_TARGET)],
    );
    s.set_breakpoints("target.spk", &[4]).unwrap();
    for _ in 0..3 {
        if s.is_debug_paused() {
            break;
        }
        s.frame(DT);
    }
    assert!(s.is_debug_paused(), "{:?}", errors(&s));
    assert_eq!(
        frames(&s),
        [("target.spk".to_string(), 4), ("caller.spk".to_string(), 7)]
    );
    assert_eq!(s.debug_pause().unwrap().frames[1].function, "drive");
    // Stepping past the end of `hit` lands on the coroutine's call site,
    // then on its next line.
    assert!(s.debug_resume(Resume::StepOver));
    assert!(s.debug_resume(Resume::StepOver));
    assert_eq!(frames(&s), [("caller.spk".to_string(), 7)]);
    assert!(s.debug_resume(Resume::StepOver));
    assert_eq!(frames(&s), [("caller.spk".to_string(), 8)]);
    assert_eq!(int(&s, caller, "got"), 8);
    assert!(!s.debug_resume(Resume::Continue));
    assert_eq!(int(&s, caller, "got"), 108);
    assert_eq!(int(&s, target, "hits"), 2);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn live_watches_read_a_running_entitys_scripts() {
    let (mut s, caller, target) = handle_game();
    s.frame(DT);
    assert!(!s.is_debug_paused());
    // Variables of the entity's scripts, entity properties, handles.
    assert_eq!(s.live_watch(caller, "got").unwrap().value, "7");
    assert_eq!(s.live_watch(caller, "after * 2").unwrap().value, "16");
    assert_eq!(s.live_watch(target, "hits").unwrap().value, "3");
    assert_eq!(
        s.live_watch(caller, "self.name").unwrap().value,
        "\"Caller\""
    );
    // Names no script of the entity has are "not in scope", like a
    // paused frame's.
    let e = s.live_watch(caller, "hits").unwrap_err();
    assert!(ember_runtime::spark::watch::is_unknown_name(&e), "{e}");
    // Only reading: no call, and the game is unchanged.
    assert!(s.live_watch(caller, "got = 3").is_err());
    assert!(s.live_watch(caller, "print(1)").is_err());
    assert_eq!(int(&s, caller, "got"), 7);
    // The next frame's values.
    s.frame(DT);
    assert_eq!(s.live_watch(caller, "got").unwrap().value, "4");
    // While paused, watches belong to the paused frame.
    s.set_breakpoints("target.spk", &[4]).unwrap();
    s.frame(DT);
    assert!(s.is_debug_paused());
    assert!(s.live_watch(caller, "got").is_err());
    s.set_breakpoints("target.spk", &[]).unwrap();
    assert!(!s.debug_resume(Resume::Continue));
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}
