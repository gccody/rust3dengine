//! The `debug.*` methods driven through the RPC dispatcher, as an agent
//! would: breakpoints saved with the project, a game paused mid-frame,
//! stepping, locals, watches and errors for bad parameters.

use serde_json::{Value, json};

use super::super::methods::{Effects, dispatch};
use super::super::server::RpcError;
use crate::core::EditorCore;

const SCRIPT: &str = "export var n: int = 0
export var total: int = 0
fn add(a: int, b: int) -> int {
    let sum = a + b
    return sum
}
fn on_update(dt: float) {
    n += 1
    let doubled = add(n, n)
    total += doubled
}
";

fn try_call(core: &mut EditorCore, method: &str, params: Value) -> Result<Value, RpcError> {
    dispatch(core, None, method, &params, &mut Effects::default())
}

fn call(core: &mut EditorCore, method: &str, params: Value) -> Value {
    try_call(core, method, params.clone())
        .unwrap_or_else(|e| panic!("{method}({params}) failed: {e:?}"))
}

/// A project with one scripted entity; returns its id.
fn game() -> (tempfile::TempDir, EditorCore, u64) {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    call(
        &mut core,
        "script.write",
        json!({"path": "scripts/c.spk", "source": SCRIPT}),
    );
    let id = call(
        &mut core,
        "entity.create",
        json!({"name": "Counter", "components": {"script": {"path": "scripts/c.spk"}}}),
    )["id"]
        .as_u64()
        .unwrap();
    (dir, core, id)
}

#[test]
fn agent_debugs_a_running_script() {
    let (dir, mut core, id) = game();
    let r = call(
        &mut core,
        "debug.set_breakpoints",
        json!({"path": "scripts/c.spk", "lines": [10, 9, 9]}),
    );
    assert_eq!(r, json!({"path": "scripts/c.spk", "lines": [9, 10]}));
    let r = call(
        &mut core,
        "debug.toggle_breakpoint",
        json!({"path": "scripts/c.spk", "line": 10}),
    );
    assert_eq!(r["set"], false);
    // Saved with the project.
    let saved = std::fs::read_to_string(dir.path().join(".ember/debug.json")).unwrap();
    assert!(saved.contains("scripts/c.spk"), "{saved}");

    // Nothing to inspect before playing.
    assert!(try_call(&mut core, "debug.continue", json!({})).is_err());
    assert!(try_call(&mut core, "debug.locals", json!({})).is_err());
    let watches = call(
        &mut core,
        "debug.set_watches",
        json!({"watches": ["n", "total"]}),
    );
    assert_eq!(watches["watches"][0]["error"], "the game is not running");

    call(&mut core, "play.start", json!({}));
    call(&mut core, "play.step", json!({"frames": 5}));
    let play = call(&mut core, "play.state", json!({}));
    assert_eq!(play["debug_paused"], true);
    // The breakpoint stopped the first frame; the other frames never ran.
    assert_eq!(play["frame"], 1);
    let state = call(&mut core, "debug.state", json!({}));
    assert_eq!(state["paused"], true);
    assert_eq!(state["pause"]["reason"], "breakpoint");
    assert_eq!(state["pause"]["entity"], id);
    assert_eq!(state["pause"]["entity_name"], "Counter");
    assert_eq!(state["pause"]["frames"][0]["line"], 9);
    assert_eq!(state["breakpoints"], json!({"scripts/c.spk": [9]}));
    // play.step is refused while a script is paused.
    assert!(try_call(&mut core, "play.step", json!({})).is_err());
    // Exports of the paused script stay readable.
    let fields = call(&mut core, "script.fields", json!({"id": id}));
    assert_eq!(fields["n"], 1);

    // Step into `add`: two frames on the stack.
    let state = call(&mut core, "debug.step_into", json!({}));
    let frames = state["pause"]["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["function"], "add");
    assert_eq!(frames[0]["line"], 4);
    assert_eq!(frames[1]["function"], "on_update");
    let stack = call(&mut core, "debug.stack", json!({}));
    let text = stack["text"].as_str().unwrap();
    assert!(text.contains("at add (scripts/c.spk:4:"), "{text}");
    assert!(text.contains("at on_update (scripts/c.spk:9:"), "{text}");

    let locals = call(&mut core, "debug.locals", json!({"frame": 0}));
    let names: Vec<&str> = locals["locals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["a", "b"]);
    assert_eq!(locals["locals"][0]["value"], "1");
    assert_eq!(locals["globals"][0]["name"], "self");
    let caller = call(&mut core, "debug.locals", json!({"frame": 1}));
    assert_eq!(caller["frame"], 1);
    assert!(try_call(&mut core, "debug.locals", json!({"frame": 9})).is_err());
    assert!(try_call(&mut core, "debug.locals", json!({"frame": -1})).is_err());

    let v = call(&mut core, "debug.evaluate", json!({"expr": "a"}));
    assert_eq!(v["value"], "1");
    let v = call(
        &mut core,
        "debug.evaluate",
        json!({"expr": "n", "frame": 1}),
    );
    assert_eq!(v["value"], "1");
    assert!(try_call(&mut core, "debug.evaluate", json!({"expr": "add(1, 2)"})).is_err());
    let w = call(&mut core, "debug.watches", json!({}));
    assert_eq!(w["watches"][0]["value"]["value"], "1");
    assert_eq!(w["watches"][1]["value"]["value"], "0");

    // Step out: back in on_update at the call site (the calling line, as
    // in Rider and Visual Studio); Step Over finishes it. Stepping over
    // the last line finishes the frame.
    let state = call(&mut core, "debug.step_out", json!({}));
    assert_eq!(state["pause"]["frames"][0]["function"], "on_update");
    assert_eq!(state["pause"]["frames"][0]["line"], 9);
    let state = call(&mut core, "debug.step_over", json!({}));
    assert_eq!(state["pause"]["frames"][0]["line"], 10);
    let state = call(&mut core, "debug.step_over", json!({}));
    assert_eq!(state["paused"], false);
    let fields = call(&mut core, "script.fields", json!({"id": id}));
    assert_eq!(fields["total"], 2);

    // The step stops at the first line of the next frame.
    call(&mut core, "play.step", json!({}));
    let state = call(&mut core, "debug.state", json!({}));
    assert_eq!(state["pause"]["reason"], "step");
    assert_eq!(state["pause"]["frames"][0]["line"], 8);
    // Continue runs to the breakpoint; clearing it lets the game run.
    let state = call(&mut core, "debug.continue", json!({}));
    assert_eq!(state["pause"]["reason"], "breakpoint");
    call(&mut core, "debug.clear_breakpoints", json!({}));
    call(&mut core, "debug.continue", json!({}));
    call(&mut core, "play.step", json!({"frames": 3}));
    let fields = call(&mut core, "script.fields", json!({"id": id}));
    assert_eq!(fields["n"], 5);

    // A pause request stops at the next line.
    call(&mut core, "debug.pause", json!({}));
    call(&mut core, "play.step", json!({}));
    let state = call(&mut core, "debug.state", json!({}));
    assert_eq!(state["pause"]["reason"], "pause");
    call(&mut core, "debug.continue", json!({}));

    // The debugger log tells the user where it stopped.
    let log = call(&mut core, "log.read", json!({}));
    assert!(
        log.to_string()
            .contains("paused (breakpoint) at scripts/c.spk:9")
    );
    call(&mut core, "play.stop", json!({}));
    assert_eq!(call(&mut core, "debug.state", json!({}))["playing"], false);
}

#[test]
fn coroutines_are_listed_while_playing() {
    let (_dir, mut core, id) = game();
    call(
        &mut core,
        "script.write",
        json!({"path": "scripts/c.spk", "source": "fn on_start() { start(blink, 3) }\nfn blink(n: int) {\n    for i in 0..n {\n        wait(10.0)\n    }\n}\n"}),
    );
    // Not playing: nothing to list.
    assert!(try_call(&mut core, "debug.coroutines", json!({})).is_err());
    call(&mut core, "play.start", json!({}));
    call(&mut core, "play.step", json!({}));
    let r = call(&mut core, "debug.coroutines", json!({"entity": id}));
    let list = r["coroutines"].as_array().unwrap();
    assert_eq!(list.len(), 1, "{r}");
    assert_eq!(list[0]["function"], "blink");
    assert_eq!(list[0]["kind"], "seconds");
    assert_eq!(list[0]["line"], 4);
    assert_eq!(list[0]["entity_name"], "Counter");
    let all = call(&mut core, "debug.coroutines", json!({}));
    assert_eq!(all["coroutines"], r["coroutines"]);
    let none = call(&mut core, "debug.coroutines", json!({"entity": id + 1000}));
    assert_eq!(none["coroutines"], json!([]));
    assert!(try_call(&mut core, "debug.coroutines", json!({"entity": "x"})).is_err());
}

#[test]
fn state_machines_show_their_state_and_latest_transitions() {
    let (_dir, mut core, id) = game();
    call(
        &mut core,
        "script.write",
        json!({"path": "scripts/c.spk", "source": "import \"ember/state_machine.spk\" as fsm\nenum Mode { Idle, Chase }\nvar brain = fsm.start(Mode.Idle)\nvar ticks = 0\nfn on_update(dt: float) {\n    ticks += 1\n    brain.update(dt)\n    if ticks == 3 { brain.go(Mode.Chase) }\n}\n"}),
    );
    let r = call(&mut core, "debug.state_machines", json!({}));
    assert_eq!(r, json!({"playing": false, "machines": []}));
    call(&mut core, "play.start", json!({}));
    let r = call(&mut core, "debug.state_machines", json!({"entity": id}));
    let m = &r["machines"][0];
    assert_eq!(m["variable"], "brain", "{r}");
    assert_eq!(m["state"], "Idle");
    assert_eq!(m["entity_name"], "Counter");
    assert_eq!(m["recent"], json!([]));
    call(&mut core, "play.step", json!({"frames": 5}));
    let r = call(&mut core, "debug.state_machines", json!({}));
    let m = &r["machines"][0];
    assert_eq!(m["state"], "Chase", "{r}");
    assert_eq!(m["changes"], 1);
    let t = &m["recent"][0];
    assert_eq!(
        (t["from"].as_str(), t["to"].as_str()),
        (Some("Idle"), Some("Chase"))
    );
    let after = t["after"].as_f64().unwrap();
    assert!(
        (after - 2.0 / 60.0).abs() < 1e-6,
        "time in Idle before the change: {r}"
    );
    let elapsed = m["elapsed"].as_f64().unwrap();
    assert!(
        (elapsed - 2.0 / 60.0).abs() < 1e-6,
        "time in Chase so far: {r}"
    );
    let none = call(
        &mut core,
        "debug.state_machines",
        json!({"entity": id + 1000}),
    );
    assert_eq!(none["machines"], json!([]));
    assert!(try_call(&mut core, "debug.state_machines", json!({"entity": "x"})).is_err());
}

#[test]
fn runtime_errors_pause_when_enabled() {
    let (_dir, mut core, _) = game();
    call(
        &mut core,
        "script.write",
        json!({"path": "scripts/c.spk", "source": "fn on_update(dt: float) {\n    let xs: [int] = []\n    let k = xs[2]\n}\n"}),
    );
    call(&mut core, "debug.pause_on_error", json!({"enabled": true}));
    call(&mut core, "play.start", json!({}));
    call(&mut core, "play.step", json!({}));
    let state = call(&mut core, "debug.state", json!({}));
    assert_eq!(state["pause"]["reason"], "error");
    assert!(state["pause"]["error"].as_str().unwrap().contains("index"));
    assert_eq!(state["pause"]["frames"][0]["line"], 3);
    assert_eq!(state["pause_on_error"], true);
    let state = call(&mut core, "debug.continue", json!({}));
    assert_eq!(state["paused"], false);
}

#[test]
fn settings_survive_reopening_the_project() {
    let (dir, mut core, _) = game();
    call(
        &mut core,
        "debug.set_breakpoints",
        json!({"path": "scripts/c.spk", "lines": [4]}),
    );
    call(&mut core, "debug.pause_on_error", json!({"enabled": true}));
    call(
        &mut core,
        "debug.set_watches",
        json!({"watches": [" n ", ""]}),
    );
    drop(core);
    let mut core = EditorCore::open(dir.path(), false).unwrap();
    let state = call(&mut core, "debug.state", json!({}));
    assert_eq!(state["breakpoints"], json!({"scripts/c.spk": [4]}));
    assert_eq!(state["pause_on_error"], true);
    assert_eq!(state["watches"], json!(["n"]));
    // A corrupt file is ignored with a warning.
    std::fs::write(dir.path().join(".ember/debug.json"), "{oops").unwrap();
    let mut core = EditorCore::open(dir.path(), false).unwrap();
    let state = call(&mut core, "debug.state", json!({}));
    assert_eq!(state["breakpoints"], json!({}));
}

#[test]
fn bad_parameters_are_rejected() {
    let (_dir, mut core, _) = game();
    for (method, params) in [
        ("debug.set_breakpoints", json!({"path": "scripts/c.spk"})),
        (
            "debug.set_breakpoints",
            json!({"path": "scripts/c.spk", "lines": [0]}),
        ),
        (
            "debug.set_breakpoints",
            json!({"path": "scripts/c.spk", "lines": ["x"]}),
        ),
        (
            "debug.set_breakpoints",
            json!({"path": "../outside.spk", "lines": [1]}),
        ),
        (
            "debug.set_breakpoints",
            json!({"path": "scenes/main.scene.ron", "lines": [1]}),
        ),
        (
            "debug.set_breakpoints",
            json!({"path": "scripts/c.spk", "lines": (1..=2000).collect::<Vec<_>>()}),
        ),
        ("debug.toggle_breakpoint", json!({"path": "scripts/c.spk"})),
        ("debug.clear_breakpoints", json!({"path": 3})),
        ("debug.pause_on_error", json!({})),
        ("debug.set_watches", json!({"watches": [1]})),
        ("debug.set_watches", json!({"watches": ["x".repeat(300)]})),
        ("debug.set_watches", json!({"watches": vec!["x"; 65]})),
        ("debug.evaluate", json!({})),
        ("debug.pause", json!({})),
        ("debug.stack", json!({})),
    ] {
        assert!(
            try_call(&mut core, method, params.clone()).is_err(),
            "{method}({params}) should fail"
        );
    }
    assert_eq!(
        call(&mut core, "debug.state", json!({}))["breakpoints"],
        json!({})
    );
}

#[test]
fn breakpoints_snap_to_code_follow_writes_and_survive_save_failures() {
    let (dir, mut core, _) = game();
    // Line 6 is a closing brace, line 7 a declaration: both snap to the
    // first statement of on_update (line 8).
    let r = call(
        &mut core,
        "debug.set_breakpoints",
        json!({"path": "scripts/c.spk", "lines": [6, 7]}),
    );
    assert_eq!(r["lines"], json!([8]));
    let r = call(
        &mut core,
        "debug.toggle_breakpoint",
        json!({"path": "scripts/c.spk", "line": 3}),
    );
    assert_eq!(
        (r["line"].clone(), r["set"].clone()),
        (json!(4), json!(true))
    );
    // Writing the script moves them with their statements.
    call(
        &mut core,
        "script.write",
        json!({"path": "scripts/c.spk", "source": format!("// header\n{SCRIPT}")}),
    );
    let state = call(&mut core, "debug.state", json!({}));
    assert_eq!(state["breakpoints"], json!({"scripts/c.spk": [5, 9]}));

    // Asking for a pause while one is in effect gets a clear answer.
    call(&mut core, "play.start", json!({}));
    call(&mut core, "play.step", json!({}));
    assert_eq!(call(&mut core, "debug.state", json!({}))["paused"], true);
    let err = try_call(&mut core, "debug.pause", json!({})).unwrap_err();
    assert!(format!("{err:?}").contains("already paused"), "{err:?}");
    call(&mut core, "play.stop", json!({}));

    // A settings file that cannot be written is a warning: the change
    // still applies.
    let settings = dir.path().join(".ember/debug.json");
    std::fs::remove_file(&settings).unwrap();
    std::fs::create_dir_all(settings.join("blocked")).unwrap();
    let r = call(
        &mut core,
        "debug.set_breakpoints",
        json!({"path": "scripts/c.spk", "lines": [9]}),
    );
    assert_eq!(r["lines"], json!([9]));
    let state = call(&mut core, "debug.state", json!({}));
    assert_eq!(state["breakpoints"], json!({"scripts/c.spk": [9]}));
    let log = call(&mut core, "log.read", json!({}));
    assert!(
        log.to_string().contains("debugger settings not saved"),
        "{log}"
    );
}

#[test]
fn conditional_breakpoints_and_logpoints_move_with_their_lines() {
    let (dir, mut core, _) = game();
    let r = call(
        &mut core,
        "debug.set_breakpoint_rule",
        json!({"path": "scripts/c.spk", "line": 9, "condition": "n == 3"}),
    );
    assert_eq!(
        r,
        json!({"path": "scripts/c.spk", "line": 9, "rule": {"condition": "n == 3"}})
    );
    // A line inserted above moves the breakpoint and its rule together.
    call(
        &mut core,
        "script.write",
        json!({"path": "scripts/c.spk", "source": format!("// counter\n{SCRIPT}")}),
    );
    let state = call(&mut core, "debug.state", json!({}));
    assert_eq!(state["breakpoints"], json!({"scripts/c.spk": [10]}));
    assert_eq!(
        state["rules"],
        json!({"scripts/c.spk": {"10": {"condition": "n == 3"}}})
    );
    // A logpoint on `total += doubled` (line 11) never stops.
    call(
        &mut core,
        "debug.set_breakpoint_rule",
        json!({"path": "scripts/c.spk", "line": 11, "log": "total {total} + {doubled}"}),
    );
    call(&mut core, "play.start", json!({}));
    call(&mut core, "play.step", json!({"frames": 5}));
    let state = call(&mut core, "debug.state", json!({}));
    assert_eq!(state["pause"]["frames"][0]["line"], 10);
    assert_eq!(
        call(&mut core, "debug.evaluate", json!({"expr": "n"}))["value"],
        "3"
    );
    let state = call(&mut core, "debug.continue", json!({}));
    assert_eq!(state["paused"], false);
    let log = call(&mut core, "log.read", json!({}));
    let logged: Vec<&str> = log["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["source"] == "scripts/c.spk:11")
        .filter_map(|e| e["message"].as_str())
        .collect();
    assert_eq!(logged, vec!["total 0 + 2", "total 2 + 4", "total 6 + 6"]);
    call(&mut core, "play.stop", json!({}));

    // A watch over a name the paused line cannot see is "not in scope".
    call(&mut core, "debug.set_watches", json!({"watches": ["sum"]}));
    call(
        &mut core,
        "debug.set_breakpoint_rule",
        json!({"path": "scripts/c.spk", "line": 10}),
    );
    call(&mut core, "play.start", json!({}));
    call(&mut core, "play.step", json!({}));
    let w = call(&mut core, "debug.watches", json!({}));
    assert_eq!(w["watches"][0]["out_of_scope"], true, "{w}");
    call(&mut core, "play.stop", json!({}));

    // No rule fields: a plain breakpoint again; removing it drops the rule.
    let state = call(&mut core, "debug.state", json!({}));
    assert_eq!(
        state["rules"],
        json!({"scripts/c.spk": {"11": {"log": "total {total} + {doubled}"}}})
    );
    assert!(
        try_call(
            &mut core,
            "debug.set_breakpoint_rule",
            json!({"path": "scripts/c.spk", "line": 11, "hit_count": {"every": 0}}),
        )
        .is_err()
    );
    assert!(
        try_call(
            &mut core,
            "debug.set_breakpoint_rule",
            json!({"path": "scripts/c.spk", "line": 11, "hit_count": 3}),
        )
        .is_err()
    );
    call(
        &mut core,
        "debug.set_breakpoint_rule",
        json!({"path": "scripts/c.spk", "line": 11, "hit_count": {"at_least": 2}}),
    );
    drop(core);
    let mut core = EditorCore::open(dir.path(), false).unwrap();
    let state = call(&mut core, "debug.state", json!({}));
    assert_eq!(
        state["rules"],
        json!({"scripts/c.spk": {"11": {"hit_count": {"at_least": 2}}}})
    );
    call(
        &mut core,
        "debug.toggle_breakpoint",
        json!({"path": "scripts/c.spk", "line": 11}),
    );
    let state = call(&mut core, "debug.state", json!({}));
    assert_eq!(state["rules"], json!({}));
}

#[test]
fn functions_called_through_script_handles_are_debugged_in_place() {
    let (_dir, mut core, caller) = game();
    call(
        &mut core,
        "script.write",
        json!({"path": "scripts/target.spk", "source": "export var hits: int = 0
pub fn hit(amount: int) -> int {
    hits += amount
    let left = 10 - hits
    return left
}
"}),
    );
    call(
        &mut core,
        "script.write",
        json!({"path": "scripts/c.spk", "source": "import \"scripts/target.spk\"
export var got: int = 0
fn on_update(dt: float) {
    let t = world.find(\"Target\").script(target)
    got = t.hit(3)
    got += 1
}
"}),
    );
    let target = call(
        &mut core,
        "entity.create",
        json!({"name": "Target", "components": {"script": {"path": "scripts/target.spk"}}}),
    )["id"]
        .as_u64()
        .unwrap();
    // A breakpoint inside the called function stops there, with the
    // caller's frame below it.
    call(
        &mut core,
        "debug.set_breakpoints",
        json!({"path": "scripts/target.spk", "lines": [4]}),
    );
    call(&mut core, "play.start", json!({}));
    call(&mut core, "play.step", json!({}));
    let state = call(&mut core, "debug.state", json!({}));
    assert_eq!(state["pause"]["reason"], "breakpoint", "{state}");
    assert_eq!(state["pause"]["entity"], target);
    assert_eq!(state["pause"]["script"], "scripts/target.spk");
    let frames = state["pause"]["frames"].as_array().unwrap();
    let at: Vec<(&str, &str, u64)> = frames
        .iter()
        .map(|f| {
            (
                f["function"].as_str().unwrap(),
                f["path"].as_str().unwrap(),
                f["line"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        at,
        [
            ("hit", "scripts/target.spk", 4),
            ("on_update", "scripts/c.spk", 5)
        ]
    );
    // Locals and watches of both scripts.
    let v = call(&mut core, "debug.evaluate", json!({"expr": "hits"}));
    assert_eq!(v["value"], "3");
    let v = call(
        &mut core,
        "debug.evaluate",
        json!({"expr": "got", "frame": 1}),
    );
    assert_eq!(v["value"], "0");
    let locals = call(&mut core, "debug.locals", json!({"frame": 1}));
    assert!(locals.to_string().contains("\"t\""), "{locals}");
    // Step Out returns to the call site; Step Over finishes the line
    // with the result.
    let state = call(&mut core, "debug.step_out", json!({}));
    assert_eq!(state["pause"]["entity"], caller);
    assert_eq!(state["pause"]["frames"][0]["path"], "scripts/c.spk");
    assert_eq!(state["pause"]["frames"][0]["line"], 5);
    let state = call(&mut core, "debug.step_over", json!({}));
    assert_eq!(state["pause"]["frames"][0]["line"], 6);
    let v = call(&mut core, "debug.evaluate", json!({"expr": "got"}));
    assert_eq!(v["value"], "7");
    // Step Into from the calling line enters the other script.
    call(&mut core, "debug.clear_breakpoints", json!({}));
    call(&mut core, "debug.continue", json!({}));
    call(
        &mut core,
        "debug.set_breakpoints",
        json!({"path": "scripts/c.spk", "lines": [5]}),
    );
    call(&mut core, "play.step", json!({}));
    let state = call(&mut core, "debug.step_into", json!({}));
    assert_eq!(state["pause"]["frames"][0]["function"], "hit", "{state}");
    assert_eq!(state["pause"]["frames"][0]["line"], 3);
    call(&mut core, "debug.clear_breakpoints", json!({}));
    let state = call(&mut core, "debug.continue", json!({}));
    assert_eq!(state["paused"], false);
    let fields = call(&mut core, "script.fields", json!({"id": caller}));
    assert_eq!(fields["got"], 5);
    call(&mut core, "play.stop", json!({}));
}

#[test]
fn watches_are_live_while_the_game_runs() {
    let (_dir, mut core, id) = game();
    call(
        &mut core,
        "debug.set_watches",
        json!({"watches": ["n", "total + 1", "nope"]}),
    );
    call(&mut core, "play.start", json!({}));
    call(&mut core, "play.step", json!({"frames": 3}));
    // Nothing selected and no pause yet: nothing to read.
    core.selection.clear();
    let w = call(&mut core, "debug.watches", json!({}));
    assert!(
        w["watches"][0]["error"]
            .as_str()
            .unwrap()
            .contains("select an entity"),
        "{w}"
    );
    // The selected entity's script variables, every time they are asked.
    core.selection.set(Some(ember_runtime::core::EntityId(id)));
    assert_eq!(
        core.live_watch_context().map(|c| c.1),
        Some("Counter".to_string())
    );
    let w = call(&mut core, "debug.watches", json!({}));
    assert_eq!(w["watches"][0]["value"]["value"], "3", "{w}");
    assert_eq!(w["watches"][0]["live"], true);
    assert_eq!(w["watches"][1]["value"]["value"], "13");
    assert_eq!(w["watches"][2]["out_of_scope"], true);
    call(&mut core, "play.step", json!({"frames": 2}));
    let w = call(&mut core, "debug.watches", json!({}));
    assert_eq!(w["watches"][0]["value"]["value"], "5", "{w}");
    // Reading changed nothing.
    let fields = call(&mut core, "script.fields", json!({"id": id}));
    assert_eq!(fields["n"], 5);
    call(&mut core, "play.stop", json!({}));
    let w = call(&mut core, "debug.watches", json!({}));
    assert_eq!(w["watches"][0]["live"], false);
}
