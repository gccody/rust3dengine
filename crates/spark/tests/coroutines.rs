//! Coroutines: `wait*`, `start`, handles, scheduling order, cancellation,
//! the suspension rules of the checker, hot reload, the debugger, and the
//! same results with the JIT forced on.

use spark::{
    CallOutcome, CoOutcome, Debugger, HookId, HostRegistry, Instance, JitMode, Module, PauseReason,
    Resume, Type, Value, Vm, VmConfig, Wait, compile, render_all,
};
use std::rc::Rc;

#[derive(Default)]
struct Ctx {
    log: Vec<String>,
}

struct Setup {
    module: Rc<Module<Ctx>>,
    start: HookId,
    update: HookId,
    collision: HookId,
}

fn registry() -> (HostRegistry<Ctx>, HookId, HookId, HookId) {
    let mut r: HostRegistry<Ctx> = HostRegistry::new();
    r.function("game", "log", &[Type::Str], Type::Unit, |c: &mut Ctx, a| {
        c.log.push(a[0].as_str().unwrap_or_default().to_string());
        Ok(Value::Unit)
    })
    .unwrap();
    let hooks = r.register_standard_hooks().unwrap();
    r.enable_messages("on_message").unwrap();
    // Signals need script handles; emits are not delivered by this host
    // (the tests call `signal_emitted` themselves).
    r.enable_script_handles(|_, _, _| Ok(Value::Unit));
    (r, hooks.on_start, hooks.on_update, hooks.on_collision)
}

fn build(src: &str) -> Setup {
    let (reg, start, update, collision) = registry();
    match compile(src, "main.spk", &reg) {
        Ok(m) => Setup {
            module: Rc::new(m),
            start,
            update,
            collision,
        },
        Err(d) => panic!("{}", render_all(&d, src, "main.spk")),
    }
}

fn errors(src: &str) -> Vec<String> {
    let (reg, ..) = registry();
    match compile(src, "main.spk", &reg) {
        Ok(_) => panic!("expected errors"),
        Err(d) => d.into_iter().map(|d| d.message).collect(),
    }
}

fn vms() -> Vec<Vm> {
    let mut out = vec![Vm::with_config(VmConfig {
        jit: JitMode::Off,
        ..VmConfig::default()
    })];
    if JitMode::available() {
        out.push(Vm::with_config(VmConfig {
            jit: JitMode::Eager,
            ..VmConfig::default()
        }));
    }
    out
}

fn instance(s: &Setup, vm: &mut Vm, ctx: &mut Ctx) -> Instance<Ctx> {
    let mut inst = Instance::new(Rc::clone(&s.module), 7);
    inst.init_globals(vm, ctx).unwrap();
    inst
}

/// One frame: `on_update`, then the coroutine pass.
fn frame(s: &Setup, inst: &mut Instance<Ctx>, vm: &mut Vm, ctx: &mut Ctx, dt: f64) {
    vm.begin_frame();
    inst.call_hook_id(vm, s.update, &[Value::Float(dt)], ctx)
        .unwrap();
    inst.advance_coroutines(vm, dt, dt);
    while let Some(r) = inst.resume_next_coroutine(vm, ctx) {
        r.unwrap();
    }
}

const SEQUENCE: &str = "\
var frames = 0
fn on_start() {
    game.log(\"start\")
    wait_frames(1)
    game.log(f\"after one frame ({frames})\")
    wait(0.25)
    game.log(f\"after a quarter second ({frames})\")
    wait_until(frames >= 10)
    game.log(f\"frames reached 10 ({frames})\")
    step(3)
    game.log(\"done\")
}
fn step(n: int) {
    for i in 0..n {
        wait_frames(1)
        game.log(f\"step {i}\")
    }
}
fn on_update(dt: float) { frames += 1 }
";

#[test]
fn on_start_runs_as_a_sequence_over_frames() {
    for mut vm in vms() {
        let s = build(SEQUENCE);
        let mut ctx = Ctx::default();
        let mut inst = instance(&s, &mut vm, &mut ctx);
        inst.call_hook_id(&mut vm, s.start, &[], &mut ctx).unwrap();
        assert_eq!(ctx.log, ["start"]);
        assert!(inst.has_coroutines());
        for _ in 0..20 {
            frame(&s, &mut inst, &mut vm, &mut ctx, 0.1);
        }
        assert_eq!(
            ctx.log,
            [
                "start",
                // `on_start` ran before frame 1 (as in Unity, where
                // `Start` runs before the first `Update`): one frame later
                // is frame 1.
                "after one frame (1)",
                // 0.25 s at 0.1 s per frame, from frame 1 on: frame 4.
                "after a quarter second (4)",
                "frames reached 10 (10)",
                "step 0",
                "step 1",
                "step 2",
                "done",
            ]
        );
        assert!(!inst.has_coroutines());
    }
}

#[test]
fn start_returns_a_handle_that_can_be_stopped() {
    let src = "\
var h: coroutine
var ticks = 0
fn blink(times: int, label: str) {
    for i in 0..times {
        ticks += 1
        game.log(f\"{label} {i}\")
        wait_frames(1)
    }
}
fn on_start() {
    h = start(blink, 10, \"blink\")
    game.log(f\"running {h.running()}\")
}
fn on_update(dt: float) {
    if ticks == 3 { h.stop() }
}
fn check() -> bool { return h.running() }
";
    for mut vm in vms() {
        let s = build(src);
        let mut ctx = Ctx::default();
        let mut inst = instance(&s, &mut vm, &mut ctx);
        inst.call_hook_id(&mut vm, s.start, &[], &mut ctx).unwrap();
        // `start` queues: the body runs in the next pass.
        assert_eq!(ctx.log, ["running true"]);
        for _ in 0..10 {
            frame(&s, &mut inst, &mut vm, &mut ctx, 0.016);
        }
        assert_eq!(ctx.log, ["running true", "blink 0", "blink 1", "blink 2"]);
        assert_eq!(
            inst.call(&mut vm, "check", &[], &mut ctx).unwrap(),
            Value::Bool(false)
        );
        assert!(!inst.has_coroutines());
    }
}

#[test]
fn resumption_order_is_start_order_and_once_per_pass() {
    let src = "\
fn worker(name: str) {
    for i in 0..2 {
        game.log(f\"{name}{i}\")
        wait_frames(1)
    }
}
fn spawner() {
    game.log(\"spawner\")
    start(worker, \"c\")
    wait_frames(1)
}
fn on_start() {
    start(worker, \"a\")
    start(spawner)
    start(worker, \"b\")
}
";
    for mut vm in vms() {
        let s = build(src);
        let mut ctx = Ctx::default();
        let mut inst = instance(&s, &mut vm, &mut ctx);
        inst.call_hook_id(&mut vm, s.start, &[], &mut ctx).unwrap();
        frame(&s, &mut inst, &mut vm, &mut ctx, 0.016);
        // `c` was started during the pass: it runs in it, after `b`.
        assert_eq!(ctx.log, ["a0", "spawner", "b0", "c0"]);
        ctx.log.clear();
        frame(&s, &mut inst, &mut vm, &mut ctx, 0.016);
        assert_eq!(ctx.log, ["a1", "b1", "c1"]);
    }
}

#[test]
fn stop_coroutines_stops_everything_and_a_running_one_at_its_next_wait() {
    let src = "\
fn loop_forever(name: str) {
    while true {
        game.log(name)
        wait_frames(1)
    }
}
fn quitter() {
    game.log(\"quitter\")
    stop_coroutines()
    game.log(\"rest of this part still runs\")
    wait_frames(1)
    game.log(\"never\")
}
fn on_start() {
    start(loop_forever, \"x\")
    start(loop_forever, \"y\")
}
fn on_message(n: int) { start(quitter) }
";
    for mut vm in vms() {
        let s = build(src);
        let mut ctx = Ctx::default();
        let mut inst = instance(&s, &mut vm, &mut ctx);
        inst.call_hook_id(&mut vm, s.start, &[], &mut ctx).unwrap();
        frame(&s, &mut inst, &mut vm, &mut ctx, 0.016);
        assert_eq!(ctx.log, ["x", "y"]);
        inst.call(&mut vm, "on_message", &[Value::Int(1)], &mut ctx)
            .unwrap();
        frame(&s, &mut inst, &mut vm, &mut ctx, 0.016);
        frame(&s, &mut inst, &mut vm, &mut ctx, 0.016);
        assert_eq!(
            ctx.log,
            [
                "x",
                "y",
                "x",
                "y",
                "quitter",
                "rest of this part still runs"
            ]
        );
        assert!(!inst.has_coroutines());
        assert_eq!(inst.stop_coroutines(), 0);
    }
}

#[test]
fn event_hooks_that_wait_run_as_coroutines() {
    let src = "\
fn on_collision(other: entity) {
    game.log(\"hit\")
    wait(0.5)
    game.log(\"recovered\")
}
";
    let s = build(src);
    let mut vm = Vm::new();
    let mut ctx = Ctx::default();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    let r = inst
        .call_hook_id(&mut vm, s.collision, &[Value::Entity(3)], &mut ctx)
        .unwrap();
    assert_eq!(r, Value::Unit);
    inst.call_hook_id(&mut vm, s.collision, &[Value::Entity(3)], &mut ctx)
        .unwrap();
    assert_eq!(ctx.log, ["hit", "hit"]);
    let infos = inst.coroutines();
    assert_eq!(infos.len(), 2);
    assert_eq!(infos[0].function, "on_collision");
    assert_eq!(infos[0].line, 3);
    assert_eq!(infos[0].wait, Wait::Seconds(0.5));
    for _ in 0..6 {
        frame(&s, &mut inst, &mut vm, &mut ctx, 0.1);
    }
    assert_eq!(ctx.log, ["hit", "hit", "recovered", "recovered"]);
}

#[test]
fn wait_signal_resumes_when_the_signal_is_emitted() {
    let src = "\
signal opened(by: entity)
fn watcher() {
    game.log(\"waiting\")
    wait_signal(opened)
    game.log(\"opened\")
}
fn on_start() { start(watcher) }
";
    let s = build(src);
    let mut vm = Vm::new();
    let mut ctx = Ctx::default();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    inst.call_hook_id(&mut vm, s.start, &[], &mut ctx).unwrap();
    for _ in 0..3 {
        frame(&s, &mut inst, &mut vm, &mut ctx, 0.1);
    }
    assert_eq!(ctx.log, ["waiting"]);
    assert!(inst.waits_for_signals());
    // Another entity's or another signal's emission does not wake it.
    assert_eq!(inst.signal_emitted(8, "main.spk", "opened"), 0);
    assert_eq!(inst.signal_emitted(7, "main.spk", "closed"), 0);
    assert_eq!(inst.signal_emitted(7, "main.spk", "opened"), 1);
    frame(&s, &mut inst, &mut vm, &mut ctx, 0.1);
    assert_eq!(ctx.log, ["waiting", "opened"]);
    assert!(!inst.waits_for_signals());
}

#[test]
fn errors_end_the_coroutine_and_name_the_line() {
    let src = "\
fn bad() {
    wait_frames(1)
    let a = [1]
    game.log(str(a[5]))
}
fn on_start() { start(bad) }
";
    let s = build(src);
    let mut vm = Vm::new();
    let mut ctx = Ctx::default();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    inst.call_hook_id(&mut vm, s.start, &[], &mut ctx).unwrap();
    vm.begin_frame();
    inst.advance_coroutines(&vm, 0.1, 0.1);
    assert_eq!(
        inst.resume_next_coroutine(&mut vm, &mut ctx)
            .unwrap()
            .unwrap(),
        CoOutcome::Waiting(Wait::Frames(1))
    );
    assert!(inst.resume_next_coroutine(&mut vm, &mut ctx).is_none());
    vm.begin_frame();
    inst.advance_coroutines(&vm, 0.1, 0.1);
    let e = inst
        .resume_next_coroutine(&mut vm, &mut ctx)
        .unwrap()
        .unwrap_err();
    assert_eq!(e.line(), 4, "{e}");
    assert!(!inst.has_coroutines());
}

#[test]
fn every_resumption_has_its_own_budget() {
    let src = "\
fn grind() {
    while true {
        var n = 0
        for i in 0..5000 { n += i }
        wait_frames(1)
    }
}
fn on_start() { start(grind) }
";
    let s = build(src);
    let mut vm = Vm::with_config(VmConfig {
        instruction_budget: Some(40_000),
        ..VmConfig::default()
    });
    let mut ctx = Ctx::default();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    inst.call_hook_id(&mut vm, s.start, &[], &mut ctx).unwrap();
    for _ in 0..5 {
        frame(&s, &mut inst, &mut vm, &mut ctx, 0.016);
    }
    assert!(inst.has_coroutines());
}

#[test]
fn handles_of_other_scripts_are_refused() {
    let src = "\
var mine: coroutine
fn idle() { wait_frames(1000) }
fn on_start() { mine = start(idle) }
fn handle() -> coroutine { return mine }
fn poke(h: coroutine) -> bool { return h.running() }
fn kill(h: coroutine) { h.stop() }
";
    let s = build(src);
    let mut vm = Vm::new();
    let mut ctx = Ctx::default();
    let mut a = instance(&s, &mut vm, &mut ctx);
    let mut b = instance(&s, &mut vm, &mut ctx);
    a.call_hook_id(&mut vm, s.start, &[], &mut ctx).unwrap();
    let h = a.call(&mut vm, "handle", &[], &mut ctx).unwrap();
    assert_eq!(
        a.call(&mut vm, "poke", std::slice::from_ref(&h), &mut ctx)
            .unwrap(),
        Value::Bool(true)
    );
    let e = b
        .call(&mut vm, "kill", std::slice::from_ref(&h), &mut ctx)
        .unwrap_err();
    assert!(e.message.contains("another script"), "{e}");
    // The default handle is no coroutine.
    assert_eq!(
        b.call(&mut vm, "poke", &[Value::Int(0)], &mut ctx).unwrap(),
        Value::Bool(false)
    );
    a.call(&mut vm, "kill", std::slice::from_ref(&h), &mut ctx)
        .unwrap();
    assert_eq!(
        a.call(&mut vm, "poke", &[h], &mut ctx).unwrap(),
        Value::Bool(false)
    );
}

#[test]
fn hot_reload_stops_running_coroutines() {
    let s = build(SEQUENCE);
    let mut vm = Vm::new();
    let mut ctx = Ctx::default();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    inst.call_hook_id(&mut vm, s.start, &[], &mut ctx).unwrap();
    let s2 = build(&SEQUENCE.replace("\"done\"", "\"finished\""));
    let (new, report) = inst
        .migrate(Rc::clone(&s2.module), &mut vm, &mut ctx)
        .unwrap();
    assert_eq!(report.stopped_coroutines, 1);
    assert!(report.notes.iter().any(|n| n.contains("coroutine")));
    assert!(!new.has_coroutines());
    assert!(inst.has_coroutines());
}

#[test]
fn per_frame_hooks_methods_and_initializers_cannot_wait() {
    let e = errors("fn on_update(dt: float) {\n    pause()\n}\nfn pause() { wait(1.0) }");
    assert!(
        e.iter().any(|m| m.contains("`on_update` cannot wait")
            && m.contains("calls `pause` on line 2")),
        "{e:?}"
    );
    let e = errors("struct S { x: int\n fn go() { wait_frames(1) } }");
    assert!(
        e.iter().any(|m| m.contains("a method cannot wait")),
        "{e:?}"
    );
    let e = errors("pub fn value() -> int {\n wait(1.0)\n return 1\n}");
    assert!(
        e.iter()
            .any(|m| m.contains("`pub fn` that returns a value")),
        "{e:?}"
    );
    let e = errors("fn slow() -> int { wait(1.0)\n return 1 }\nvar x = slow()");
    assert!(e.iter().any(|m| m.contains("initializer of `x`")), "{e:?}");
    let e = errors("fn on_start() { start(nothing) }");
    assert!(
        e.iter().any(|m| m.contains("unknown variable `nothing`")),
        "{e:?}"
    );
    let e = errors("fn on_start() { start(5) }");
    assert!(
        e.iter().any(|m| m.contains("`start` expects a function")),
        "{e:?}"
    );
    let e = errors("fn f(a: int) { }\nfn on_start() { start(f, \"no\") }");
    assert!(!e.is_empty());
    let e = errors("var h: coroutine\nfn on_start() { h.pause() }");
    assert!(
        e.iter().any(|m| m.contains("unknown method `pause`")),
        "{e:?}"
    );
    let e = errors("fn on_start() { wait_signal(3) }");
    assert!(e.iter().any(|m| m.contains("expects a signal")), "{e:?}");
    // Functions written before coroutines existed keep working (with a
    // warning) and hide the builtin in their file.
    let s = build("fn start(n: int) -> int { return n }\nfn go() -> int { return start(4) }");
    assert!(
        s.module
            .warnings()
            .iter()
            .any(|w| w.message.contains("hides the coroutine builtin")),
        "{:?}",
        s.module.warnings()
    );
    // `pub fn`s that return nothing may wait: callers start them.
    build("pub fn open_slowly() { wait(1.0) }");
}

#[test]
fn invalid_wait_arguments_are_runtime_errors() {
    let src = "\
import \"main.spk\"
var other: main
fn nan() { wait(0.0 / 0.0) }
fn unset() { wait_signal(other.opened) }
signal opened()
fn on_start() { start(nan) }
";
    let (reg, ..) = registry();
    let mut res = spark::SourceMap::new();
    res.insert("main.spk", src);
    let m = match spark::compile_with_imports(src, "main.spk", &reg, &mut res) {
        Ok(m) => Rc::new(m),
        Err(d) => panic!("{}", render_all(&d, src, "main.spk")),
    };
    let mut vm = Vm::new();
    let mut ctx = Ctx::default();
    let mut inst = Instance::new(m, 7);
    inst.init_globals(&mut vm, &mut ctx).unwrap();
    inst.call(&mut vm, "on_start", &[], &mut ctx).unwrap();
    vm.begin_frame();
    inst.advance_coroutines(&vm, 0.1, 0.1);
    let e = inst
        .resume_next_coroutine(&mut vm, &mut ctx)
        .unwrap()
        .unwrap_err();
    assert!(e.message.contains("finite"), "{e}");
    let e = inst.call(&mut vm, "unset", &[], &mut ctx).unwrap_err();
    assert!(e.message.contains("not set"), "{e}");
}

#[test]
fn debugger_pauses_and_steps_inside_a_coroutine() {
    let src = "\
var stage = 0
fn intro() {
    stage = 1
    wait_frames(1)
    stage = 2
    stage = 3
    wait_frames(1)
    stage = 4
}
fn on_start() { start(intro) }
";
    let s = build(src);
    let mut vm = Vm::new();
    let mut d = Debugger::new();
    d.set_breakpoints("main.spk", [5]).unwrap();
    vm.set_debugger(Some(d));
    let mut ctx = Ctx::default();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    inst.call_hook_id(&mut vm, s.start, &[], &mut ctx).unwrap();
    vm.begin_frame();
    inst.advance_coroutines(&vm, 0.1, 0.1);
    let r = inst
        .resume_next_coroutine_debuggable(&mut vm, &mut ctx)
        .unwrap()
        .unwrap();
    assert_eq!(r, CallOutcome::Done(CoOutcome::Waiting(Wait::Frames(1))));
    assert!(
        inst.resume_next_coroutine_debuggable(&mut vm, &mut ctx)
            .is_none()
    );
    vm.begin_frame();
    inst.advance_coroutines(&vm, 0.1, 0.1);
    let r = inst
        .resume_next_coroutine_debuggable(&mut vm, &mut ctx)
        .unwrap()
        .unwrap();
    assert_eq!(r, CallOutcome::Paused);
    assert_eq!(vm.pause_reason(), Some(&PauseReason::Breakpoint));
    let stack = inst.paused_stack(&vm);
    assert_eq!((stack[0].function.as_str(), stack[0].line), ("intro", 5));
    assert!(inst.coroutines()[0].running);
    // Step over line 5, then continue to the next wait.
    assert_eq!(
        inst.resume(&mut vm, &mut ctx, Resume::StepOver).unwrap(),
        CallOutcome::Paused
    );
    assert_eq!(inst.paused_stack(&vm)[0].line, 6);
    assert_eq!(
        inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap(),
        CallOutcome::Done(Value::Unit)
    );
    assert_eq!(inst.get_global("stage"), Some(&Value::Int(3)));
    let infos = inst.coroutines();
    assert_eq!(infos.len(), 1);
    assert!(!infos[0].running);
    assert_eq!(infos[0].line, 7);
    vm.begin_frame();
    inst.advance_coroutines(&vm, 0.1, 0.1);
    while let Some(r) = inst.resume_next_coroutine_debuggable(&mut vm, &mut ctx) {
        r.unwrap();
    }
    assert_eq!(inst.get_global("stage"), Some(&Value::Int(4)));
    assert!(!inst.has_coroutines());
}

#[test]
fn coroutine_bodies_stay_interpreted_and_their_callees_compile() {
    if !JitMode::available() {
        return;
    }
    let src = "\
var total = 0
fn work(n: int) -> int {
    var s = 0
    for i in 0..n { s += i }
    return s
}
fn body() {
    for k in 0..3 {
        total += work(100)
        wait_frames(1)
    }
}
fn on_start() { start(body) }
fn on_update(dt: float) { }
";
    let s = build(src);
    let mut vm = Vm::with_config(VmConfig {
        jit: JitMode::Eager,
        ..VmConfig::default()
    });
    let mut ctx = Ctx::default();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    inst.call_hook_id(&mut vm, s.start, &[], &mut ctx).unwrap();
    for _ in 0..5 {
        frame(&s, &mut inst, &mut vm, &mut ctx, 0.016);
    }
    assert_eq!(inst.get_global("total"), Some(&Value::Int(3 * 4950)));
    let stats = s.module.jit_stats();
    assert!(stats.compiled >= 1, "{stats:?}");
    assert!(stats.refused >= 1, "{stats:?}");
}

#[test]
fn too_many_coroutines_is_a_runtime_error() {
    let src = "\
fn idle() { wait_frames(100000) }
fn spam() { for i in 0..5000 { start(idle) } }
";
    let s = build(src);
    let mut vm = Vm::new();
    let mut ctx = Ctx::default();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    let e = inst.call(&mut vm, "spam", &[], &mut ctx).unwrap_err();
    assert!(e.message.contains("too many coroutines"), "{e}");
}

#[test]
fn start_runs_lambdas_and_function_values_as_coroutines() {
    let src = "\
var frames = 0
fn on_start() {
    let name = \"door\"
    let delay = 2
    start(fn() {
        game.log(f\"{name} closing\")
        wait_frames(delay)
        game.log(f\"{name} closed at {frames}\")
    })
    let report: fn(str, int) = fn(what, n) => game.log(f\"{what} {n}\")
    start(report, \"value\", 7)
}
fn on_update(dt: float) { frames += 1 }
";
    for mut vm in vms() {
        let s = build(src);
        let mut ctx = Ctx::default();
        let mut inst = instance(&s, &mut vm, &mut ctx);
        inst.call_hook_id(&mut vm, s.start, &[], &mut ctx).unwrap();
        for _ in 0..4 {
            frame(&s, &mut inst, &mut vm, &mut ctx, 0.1);
        }
        assert_eq!(ctx.log, ["door closing", "value 7", "door closed at 3"]);
    }
}

#[test]
fn function_values_cannot_wait() {
    let errs = errors(
        "\
fn later() { wait(1.0) }
fn on_start() {
    let f = fn() { wait(1.0) }
    let g: fn() = later
    start(f)
    start(g)
}
",
    );
    assert!(
        errs.iter()
            .any(|e| e.contains("a lambda used as a value cannot wait")),
        "{errs:?}"
    );
    assert!(
        errs.iter()
            .any(|e| e.contains("`later` cannot be used as a value")),
        "{errs:?}"
    );
}
