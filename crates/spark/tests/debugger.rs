//! The debugger: line breakpoints, stepping, pause on error, pause
//! requests, inspection of paused calls (stack, locals, globals, watches)
//! and the guarantee that pausing never changes what a script computes.

use spark::{
    CallOutcome, Debugger, Delivery, HookId, HostRegistry, Instance, Message, MessageTarget,
    Module, PauseReason, Resume, SourceMap, Type, Value, Vm, VmConfig, compile,
    compile_with_imports, render_all,
};
use std::rc::Rc;

#[derive(Default)]
struct Ctx {
    log: Vec<String>,
}

struct Setup {
    module: Rc<Module<Ctx>>,
    update: HookId,
    start: HookId,
}

fn registry() -> (HostRegistry<Ctx>, HookId, HookId) {
    let mut r: HostRegistry<Ctx> = HostRegistry::new();
    r.function("game", "log", &[Type::Str], Type::Unit, |c: &mut Ctx, a| {
        c.log.push(a[0].as_str().unwrap_or_default().to_string());
        Ok(Value::Unit)
    })
    .unwrap();
    let hooks = r.register_standard_hooks().unwrap();
    r.enable_messages("on_message").unwrap();
    (r, hooks.on_update, hooks.on_start)
}

fn build(src: &str) -> Setup {
    let (reg, update, start) = registry();
    match compile(src, "main.spk", &reg) {
        Ok(m) => Setup {
            module: Rc::new(m),
            update,
            start,
        },
        Err(d) => panic!("{}", render_all(&d, src, "main.spk")),
    }
}

fn instance(s: &Setup, vm: &mut Vm, ctx: &mut Ctx) -> Instance<Ctx> {
    let mut inst = Instance::new(Rc::clone(&s.module), 7);
    inst.init_globals(vm, ctx).unwrap();
    inst
}

fn debugger(path: &str, lines: &[u32]) -> Debugger {
    let mut d = Debugger::new();
    d.set_breakpoints(path, lines.iter().copied()).unwrap();
    d
}

fn line(inst: &Instance<Ctx>, vm: &Vm) -> u32 {
    inst.paused_stack(vm).first().map_or(0, |f| f.line)
}

fn local(inst: &Instance<Ctx>, vm: &Vm, frame: usize, name: &str) -> Option<Value> {
    inst.paused_locals(vm, frame)?
        .into_iter()
        .rev()
        .find(|v| v.name == name)
        .map(|v| v.value)
}

const SCRIPT: &str = "\
var total = 0
fn add(a: int, b: int) -> int {
    let s = a + b
    return s
}
fn on_update(dt: float) {
    let x = 1
    let y = add(x, 2)
    total += y
    game.log(\"total \" + str(total))
}
";

#[test]
fn breakpoint_pauses_and_continue_finishes_identically() {
    let s = build(SCRIPT);
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    vm.set_debugger(Some(debugger("main.spk", &[8])));
    let out = inst
        .call_hook_debuggable(&mut vm, s.update, &[Value::Float(0.5)], &mut ctx)
        .unwrap();
    assert_eq!(out, CallOutcome::Paused);
    assert!(vm.is_paused());
    assert!(inst.is_paused(&vm));
    assert_eq!(vm.pause_reason(), Some(&PauseReason::Breakpoint));
    let stack = inst.paused_stack(&vm);
    assert_eq!(stack.len(), 1);
    assert_eq!(stack[0].function, "on_update");
    assert_eq!(stack[0].path, "main.spk");
    assert_eq!(stack[0].line, 8);
    // `dt` and `x` are in scope; `y` is not initialized yet.
    let names: Vec<String> = inst
        .paused_locals(&vm, 0)
        .unwrap()
        .into_iter()
        .map(|v| format!("{}: {} = {}", v.name, v.ty, v.value))
        .collect();
    assert_eq!(names, vec!["dt: float = 0.5", "x: int = 1"]);
    let globals = inst.debug_globals();
    assert_eq!(globals[0].name, "self");
    assert_eq!(globals[0].value, Value::Entity(7));
    assert_eq!(globals[1].name, "total");
    assert!(ctx.log.is_empty(), "nothing after the breakpoint ran");

    let out = inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap();
    assert_eq!(out, CallOutcome::Done(Value::Unit));
    assert!(!vm.is_paused());
    assert_eq!(ctx.log, vec!["total 3"]);
    // The breakpoint hits again on the next call.
    let out = inst
        .call_hook_debuggable(&mut vm, s.update, &[Value::Float(0.5)], &mut ctx)
        .unwrap();
    assert_eq!(out, CallOutcome::Paused);
    inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap();
    assert_eq!(ctx.log, vec!["total 3", "total 6"]);
}

#[test]
fn stepping_over_into_and_out() {
    let s = build(SCRIPT);
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    vm.set_debugger(Some(debugger("main.spk", &[8])));
    let call = |inst: &mut Instance<Ctx>, vm: &mut Vm, ctx: &mut Ctx| {
        inst.call_hook_debuggable(vm, s.update, &[Value::Float(0.1)], ctx)
            .unwrap()
    };
    assert_eq!(call(&mut inst, &mut vm, &mut ctx), CallOutcome::Paused);
    // Step over the call to `add`: next line of on_update.
    assert_eq!(
        inst.resume(&mut vm, &mut ctx, Resume::StepOver).unwrap(),
        CallOutcome::Paused
    );
    assert_eq!(vm.pause_reason(), Some(&PauseReason::Step));
    assert_eq!(line(&inst, &vm), 9);
    assert_eq!(local(&inst, &vm, 0, "y"), Some(Value::Int(3)));
    inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap();

    // Step into `add`, inspect the caller frame, then step out.
    assert_eq!(call(&mut inst, &mut vm, &mut ctx), CallOutcome::Paused);
    inst.resume(&mut vm, &mut ctx, Resume::StepInto).unwrap();
    let stack = inst.paused_stack(&vm);
    assert_eq!(stack.len(), 2);
    assert_eq!((stack[0].function.as_str(), stack[0].line), ("add", 3));
    assert_eq!(
        (stack[1].function.as_str(), stack[1].line),
        ("on_update", 8)
    );
    assert_eq!(local(&inst, &vm, 0, "a"), Some(Value::Int(1)));
    assert_eq!(local(&inst, &vm, 0, "s"), None, "not declared yet");
    assert_eq!(local(&inst, &vm, 1, "x"), Some(Value::Int(1)));
    assert_eq!(local(&inst, &vm, 1, "y"), None);
    assert!(inst.paused_locals(&vm, 2).is_none());
    inst.resume(&mut vm, &mut ctx, Resume::StepInto).unwrap();
    assert_eq!(line(&inst, &vm), 4);
    assert_eq!(local(&inst, &vm, 0, "s"), Some(Value::Int(3)));
    // Step Out stops at the call site (Rider, Visual Studio), then Step
    // Over finishes the calling line.
    inst.resume(&mut vm, &mut ctx, Resume::StepOut).unwrap();
    assert_eq!(line(&inst, &vm), 8);
    assert_eq!(inst.paused_stack(&vm).len(), 1);
    assert_eq!(vm.pause_reason(), Some(&PauseReason::Step));
    inst.resume(&mut vm, &mut ctx, Resume::StepOver).unwrap();
    assert_eq!(line(&inst, &vm), 9);
    assert_eq!(
        inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap(),
        CallOutcome::Done(Value::Unit)
    );
    assert_eq!(ctx.log, vec!["total 3", "total 6"]);
}

#[test]
fn a_step_past_the_end_of_a_call_stops_in_the_next_call() {
    let s = build(SCRIPT);
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    vm.set_debugger(Some(debugger("main.spk", &[10])));
    let args = [Value::Float(0.1)];
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.update, &args, &mut ctx)
            .unwrap(),
        CallOutcome::Paused
    );
    // Step over the last line: the hook returns.
    assert_eq!(
        inst.resume(&mut vm, &mut ctx, Resume::StepOver).unwrap(),
        CallOutcome::Done(Value::Unit)
    );
    assert!(vm.debugger().unwrap().is_stepping());
    // The next call stops at its first line.
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.update, &args, &mut ctx)
            .unwrap(),
        CallOutcome::Paused
    );
    assert_eq!(line(&inst, &vm), 7);
    assert_eq!(vm.pause_reason(), Some(&PauseReason::Step));
    inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap();
}

#[test]
fn without_breakpoints_debuggable_calls_just_run() {
    let s = build(SCRIPT);
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    let args = [Value::Float(0.1)];
    // No debugger attached.
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.update, &args, &mut ctx)
            .unwrap(),
        CallOutcome::Done(Value::Unit)
    );
    // A debugger with breakpoints elsewhere.
    vm.set_debugger(Some(debugger("other.spk", &[8])));
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.update, &args, &mut ctx)
            .unwrap(),
        CallOutcome::Done(Value::Unit)
    );
    // Breakpoints never pause the ordinary call API.
    vm.set_debugger(Some(debugger("main.spk", &[8])));
    inst.call_hook_id(&mut vm, s.update, &args, &mut ctx)
        .unwrap();
    assert!(!vm.is_paused());
    // A hook the script does not define.
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.start, &[], &mut ctx)
            .unwrap(),
        CallOutcome::Done(Value::Unit)
    );
    assert_eq!(ctx.log, vec!["total 3", "total 6", "total 9"]);
}

#[test]
fn pause_on_error_keeps_the_faulting_frame() {
    let s = build(
        "fn div(a: int, b: int) -> int {\n    let q = a / b\n    return q\n}\nfn on_update(dt: float) {\n    let zero = 0\n    game.log(str(div(10, zero)))\n}\n",
    );
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    // Off by default: the call fails as usual.
    vm.set_debugger(Some(Debugger::new()));
    let args = [Value::Float(0.1)];
    let err = inst
        .call_hook_debuggable(&mut vm, s.update, &args, &mut ctx)
        .unwrap_err();
    assert!(err.message.contains("division by zero"));

    vm.debugger_mut().unwrap().set_pause_on_error(true);
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.update, &args, &mut ctx)
            .unwrap(),
        CallOutcome::Paused
    );
    let Some(PauseReason::Error(e)) = vm.pause_reason() else {
        panic!("expected an error pause, got {:?}", vm.pause_reason());
    };
    assert!(e.message.contains("division by zero"));
    let stack = inst.paused_stack(&vm);
    assert_eq!((stack[0].function.as_str(), stack[0].line), ("div", 2));
    assert_eq!(
        (stack[1].function.as_str(), stack[1].line),
        ("on_update", 7)
    );
    assert_eq!(local(&inst, &vm, 0, "b"), Some(Value::Int(0)));
    assert_eq!(local(&inst, &vm, 1, "zero"), Some(Value::Int(0)));
    // Resuming fails the call with the error; stepping does too.
    let err = inst
        .resume(&mut vm, &mut ctx, Resume::StepOver)
        .unwrap_err();
    assert!(err.message.contains("division by zero"));
    assert_eq!(err.line(), 2);
    assert!(!vm.is_paused());
    // The VM is reusable.
    inst.call(&mut vm, "div", &[Value::Int(9), Value::Int(3)], &mut ctx)
        .unwrap();
}

#[test]
fn budget_faults_can_pause_and_resume_keeps_the_budget() {
    let s = build(
        "fn on_update(dt: float) {\n    var i = 0\n    while true {\n        i += 1\n    }\n}\n",
    );
    let mut ctx = Ctx::default();
    let mut vm = Vm::with_config(VmConfig {
        instruction_budget: Some(10_000),
        ..VmConfig::default()
    });
    let mut inst = instance(&s, &mut vm, &mut ctx);
    vm.set_debugger(Some(debugger("main.spk", &[4])));
    let args = [Value::Float(0.1)];
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.update, &args, &mut ctx)
            .unwrap(),
        CallOutcome::Paused
    );
    // Clear the breakpoint, pause on the budget fault instead.
    let d = vm.debugger_mut().unwrap();
    d.clear_breakpoints();
    d.set_pause_on_error(true);
    assert_eq!(
        inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap(),
        CallOutcome::Paused
    );
    let Some(PauseReason::Error(e)) = vm.pause_reason() else {
        panic!("expected the budget fault");
    };
    assert!(e.message.contains("budget"), "{}", e.message);
    assert!(local(&inst, &vm, 0, "i").and_then(|v| v.as_int()).unwrap() > 100);
    assert!(inst.resume(&mut vm, &mut ctx, Resume::Continue).is_err());
}

#[test]
fn breakpoints_in_imported_modules() {
    let (reg, update, _) = registry();
    let util = "fn twice(n: int) -> int {\n    let r = n * 2\n    return r\n}\n";
    let src = "import \"scripts/util.spk\"\nfn on_update(dt: float) {\n    game.log(str(util.twice(21)))\n}\n";
    let mut files = SourceMap::new().with("scripts/util.spk", util);
    let module = Rc::new(compile_with_imports(src, "scripts/main.spk", &reg, &mut files).unwrap());
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut inst = Instance::new(Rc::clone(&module), 1);
    inst.init_globals(&mut vm, &mut ctx).unwrap();
    vm.set_debugger(Some(debugger("scripts/util.spk", &[3])));
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, update, &[Value::Float(0.0)], &mut ctx)
            .unwrap(),
        CallOutcome::Paused
    );
    let stack = inst.paused_stack(&vm);
    assert_eq!(stack[0].path, "scripts/util.spk");
    assert_eq!(stack[0].function, "util.twice");
    assert_eq!(stack[1].path, "scripts/main.spk");
    assert_eq!(local(&inst, &vm, 0, "r"), Some(Value::Int(42)));
    inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap();
    assert_eq!(ctx.log, vec!["42"]);
}

#[test]
fn other_calls_run_normally_while_a_call_is_paused() {
    let s = build(SCRIPT);
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut a = instance(&s, &mut vm, &mut ctx);
    let mut b = instance(&s, &mut vm, &mut ctx);
    vm.set_debugger(Some(debugger("main.spk", &[9])));
    let args = [Value::Float(0.1)];
    assert_eq!(
        a.call_hook_debuggable(&mut vm, s.update, &args, &mut ctx)
            .unwrap(),
        CallOutcome::Paused
    );
    // Another instance's debuggable call cannot pause while `a` is paused.
    assert_eq!(
        b.call_hook_debuggable(&mut vm, s.update, &args, &mut ctx)
            .unwrap(),
        CallOutcome::Done(Value::Unit)
    );
    b.call(&mut vm, "add", &[Value::Int(100), Value::Int(1)], &mut ctx)
        .unwrap();
    // `b` cannot resume `a`'s call.
    assert!(b.resume(&mut vm, &mut ctx, Resume::Continue).is_err());
    assert!(b.paused_stack(&vm).is_empty());
    assert!(b.paused_locals(&vm, 0).is_none());
    // `a`'s registers survived.
    assert_eq!(local(&a, &vm, 0, "y"), Some(Value::Int(3)));
    a.resume(&mut vm, &mut ctx, Resume::Continue).unwrap();
    assert_eq!(ctx.log, vec!["total 3", "total 3"]);
    assert_eq!(a.get_global("total"), Some(&Value::Int(3)));
}

#[test]
fn pause_requests_and_abandoning() {
    let s = build(SCRIPT);
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    let mut d = Debugger::new();
    d.request_pause();
    vm.set_debugger(Some(d));
    let args = [Value::Float(0.1)];
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.update, &args, &mut ctx)
            .unwrap(),
        CallOutcome::Paused
    );
    assert_eq!(vm.pause_reason(), Some(&PauseReason::Requested));
    assert_eq!(line(&inst, &vm), 7);
    assert!(vm.abandon_paused());
    assert!(!vm.abandon_paused());
    assert!(inst.resume(&mut vm, &mut ctx, Resume::Continue).is_err());
    // Nothing of the abandoned call ran; the instance keeps working.
    assert!(ctx.log.is_empty());
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.update, &args, &mut ctx)
            .unwrap(),
        CallOutcome::Done(Value::Unit)
    );
    assert_eq!(ctx.log, vec!["total 3"]);
}

#[test]
fn pausing_inside_a_mut_method_on_a_global_keeps_the_write_back() {
    let s = build(
        "struct Counter {\n    n: int\n    mut fn bump(by: int) {\n        this.n += by\n    }\n}\nvar c = Counter { n: 1 }\nfn on_update(dt: float) {\n    c.bump(5)\n    game.log(str(c.n))\n}\n",
    );
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    vm.set_debugger(Some(debugger("main.spk", &[4])));
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.update, &[Value::Float(0.1)], &mut ctx)
            .unwrap(),
        CallOutcome::Paused
    );
    let stack = inst.paused_stack(&vm);
    assert_eq!(stack[0].function, "Counter.bump");
    let this = local(&inst, &vm, 0, "this").unwrap();
    assert_eq!(this.to_string(), "Counter { n: 1 }");
    assert_eq!(inst.eval_watch(&vm, Some(0), "this.n"), Ok(Value::Int(1)));
    assert_eq!(inst.eval_watch(&vm, Some(0), "by"), Ok(Value::Int(5)));
    inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap();
    assert_eq!(ctx.log, vec!["6"]);
    assert_eq!(
        inst.get_global("c").unwrap().to_string(),
        "Counter { n: 6 }"
    );
}

#[test]
fn locals_follow_their_scopes() {
    let s = build(
        "enum Shape { Circle(float), Square(float) }\nfn on_update(dt: float) {\n    let items = [1, 2]\n    for i, v in items {\n        let doubled = v * 2\n        game.log(str(doubled))\n    }\n    let sh = Shape.Square(2.0)\n    match sh {\n        Circle(r) => game.log(\"circle\")\n        Square(side) => {\n            game.log(str(side))\n        }\n    }\n    for k in 0..1 {\n        game.log(\"k\")\n    }\n    game.log(\"end\")\n}\n",
    );
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    vm.set_debugger(Some(debugger("main.spk", &[6, 12, 16, 18])));
    let names = |inst: &Instance<Ctx>, vm: &Vm| -> Vec<String> {
        inst.paused_locals(vm, 0)
            .unwrap()
            .into_iter()
            .map(|v| v.name)
            .collect()
    };
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.update, &[Value::Float(0.1)], &mut ctx)
            .unwrap(),
        CallOutcome::Paused
    );
    assert_eq!(names(&inst, &vm), ["dt", "items", "v", "i", "doubled"]);
    assert_eq!(local(&inst, &vm, 0, "i"), Some(Value::Int(0)));
    assert_eq!(local(&inst, &vm, 0, "doubled"), Some(Value::Int(2)));
    inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap();
    assert_eq!(local(&inst, &vm, 0, "i"), Some(Value::Int(1)));
    assert_eq!(local(&inst, &vm, 0, "doubled"), Some(Value::Int(4)));
    inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap();
    assert_eq!(line(&inst, &vm), 12);
    assert_eq!(names(&inst, &vm), ["dt", "items", "sh", "side"]);
    assert_eq!(local(&inst, &vm, 0, "side"), Some(Value::Float(2.0)));
    assert_eq!(inst.eval_watch(&vm, Some(0), "sh.0"), Ok(Value::Float(2.0)));
    inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap();
    assert_eq!(names(&inst, &vm), ["dt", "items", "sh", "k"]);
    inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap();
    assert_eq!(names(&inst, &vm), ["dt", "items", "sh"]);
    assert_eq!(inst.eval_watch(&vm, Some(0), "items[1]"), Ok(Value::Int(2)));
    assert_eq!(
        inst.eval_watch(&vm, Some(0), "items.len"),
        Ok(Value::Int(2))
    );
    assert!(inst.eval_watch(&vm, Some(0), "doubled").is_err());
    assert_eq!(inst.eval_watch(&vm, None, "self"), Ok(Value::Entity(7)));
    let tree = inst.paused_locals(&vm, 0).unwrap()[1].tree();
    assert_eq!(tree.children.len(), 2);
    assert_eq!(tree.children[0].name, "[0]");
    inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap();
    assert_eq!(ctx.log, vec!["2", "4", "2.0", "k", "end"]);
}

#[test]
fn message_handlers_can_pause() {
    let s = build(
        "fn on_message(n: int, from: entity) {\n    let got = n + 1\n    game.log(str(got))\n}\n",
    );
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    vm.set_debugger(Some(debugger("main.spk", &[3])));
    let msg = Message {
        sender: 3,
        target: MessageTarget::Entity(7),
        value: Value::Int(41),
        site: None,
        trace: Vec::new(),
    };
    assert_eq!(
        inst.deliver_message_debuggable(&mut vm, &msg, &mut ctx)
            .unwrap(),
        CallOutcome::Paused
    );
    assert_eq!(local(&inst, &vm, 0, "from"), Some(Value::Entity(3)));
    assert_eq!(local(&inst, &vm, 0, "got"), Some(Value::Int(42)));
    inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap();
    assert_eq!(ctx.log, vec!["42"]);
    let wrong = Message {
        value: Value::str("x"),
        ..msg
    };
    assert_eq!(
        inst.deliver_message_debuggable(&mut vm, &wrong, &mut ctx)
            .unwrap(),
        CallOutcome::Done(Delivery::TypeMismatch)
    );
}

#[test]
fn stepping_through_a_whole_call_matches_a_normal_run() {
    // Step into every line of a recursive script; the result and output
    // must equal a run without the debugger.
    let src = "var acc: [int] = []\nfn fib(n: int) -> int {\n    if n < 2 {\n        return n\n    }\n    return fib(n - 1) + fib(n - 2)\n}\nfn on_update(dt: float) {\n    for i in 0..6 {\n        acc.push(fib(i))\n    }\n    game.log(str(acc))\n}\n";
    let s = build(src);
    let mut plain_ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut plain = instance(&s, &mut vm, &mut plain_ctx);
    plain
        .call_hook_id(&mut vm, s.update, &[Value::Float(0.1)], &mut plain_ctx)
        .unwrap();

    let mut ctx = Ctx::default();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    vm.set_debugger(Some(debugger("main.spk", &[9])));
    let mut out = inst
        .call_hook_debuggable(&mut vm, s.update, &[Value::Float(0.1)], &mut ctx)
        .unwrap();
    let mut pauses = 0;
    while out == CallOutcome::Paused {
        pauses += 1;
        assert!(pauses < 10_000);
        out = inst.resume(&mut vm, &mut ctx, Resume::StepInto).unwrap();
    }
    assert!(pauses > 50, "{pauses}");
    assert_eq!(ctx.log, plain_ctx.log);
    assert_eq!(ctx.log, vec!["[0, 1, 1, 2, 3, 5]"]);
}

#[test]
fn stepping_from_an_error_pause_leaves_no_step_behind() {
    let s = build(
        "fn on_start() {\n    game.log(\"start\")\n}\nfn on_update(dt: float) {\n    let a = [1]\n    game.log(str(a[3]))\n}\n",
    );
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    let mut d = Debugger::new();
    d.set_pause_on_error(true);
    vm.set_debugger(Some(d));
    let args = [Value::Float(0.1)];
    for how in [Resume::StepOver, Resume::StepInto, Resume::StepOut] {
        assert_eq!(
            inst.call_hook_debuggable(&mut vm, s.update, &args, &mut ctx)
                .unwrap(),
            CallOutcome::Paused
        );
        assert!(matches!(vm.pause_reason(), Some(PauseReason::Error(_))));
        assert!(inst.resume(&mut vm, &mut ctx, how).is_err());
        assert!(
            !vm.debugger().unwrap().is_stepping(),
            "{how:?} after an error left a step"
        );
        // An unrelated hook runs through.
        assert_eq!(
            inst.call_hook_debuggable(&mut vm, s.start, &[], &mut ctx)
                .unwrap(),
            CallOutcome::Done(Value::Unit)
        );
    }
    assert_eq!(ctx.log, vec!["start", "start", "start"]);
}

#[test]
fn recursion_steps_by_frame() {
    let s = build(
        "fn fact(n: int) -> int {\n    if n <= 1 {\n        return 1\n    }\n    let r = n * fact(n - 1)\n    return r\n}\nfn on_update(dt: float) {\n    game.log(str(fact(4)))\n}\n",
    );
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    // Stop in the innermost call (n == 1).
    vm.set_debugger(Some(debugger("main.spk", &[3])));
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.update, &[Value::Float(0.1)], &mut ctx)
            .unwrap(),
        CallOutcome::Paused
    );
    let stack = inst.paused_stack(&vm);
    let names: Vec<(&str, u32)> = stack
        .iter()
        .map(|f| (f.function.as_str(), f.line))
        .collect();
    assert_eq!(
        names,
        vec![
            ("fact", 3),
            ("fact", 5),
            ("fact", 5),
            ("fact", 5),
            ("on_update", 9)
        ]
    );
    // Each frame shows its own `n`.
    for (frame, n) in [(0, 1), (1, 2), (2, 3), (3, 4)] {
        assert_eq!(local(&inst, &vm, frame, "n"), Some(Value::Int(n)));
    }
    vm.debugger_mut().unwrap().clear_breakpoints();
    // Step out lands in the caller's frame of the same function, at the
    // call site; step over stays in that frame until it returns, which
    // stops at the call site one frame further out.
    inst.resume(&mut vm, &mut ctx, Resume::StepOut).unwrap();
    assert_eq!(inst.paused_stack(&vm).len(), 4);
    assert_eq!(line(&inst, &vm), 5);
    inst.resume(&mut vm, &mut ctx, Resume::StepOver).unwrap();
    assert_eq!(line(&inst, &vm), 6);
    assert_eq!(local(&inst, &vm, 0, "r"), Some(Value::Int(2)));
    inst.resume(&mut vm, &mut ctx, Resume::StepOver).unwrap();
    assert_eq!(inst.paused_stack(&vm).len(), 3);
    assert_eq!(line(&inst, &vm), 5);
    inst.resume(&mut vm, &mut ctx, Resume::StepOver).unwrap();
    assert_eq!(line(&inst, &vm), 6);
    assert_eq!(local(&inst, &vm, 0, "r"), Some(Value::Int(6)));
    inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap();
    assert_eq!(ctx.log, vec!["24"]);
}

#[test]
fn breakable_lines_are_the_lines_with_code() {
    let s = build(
        "// header\nvar total: int = start()\nfn start() -> int {\n    return 3\n}\n\nfn on_update(dt: float) {\n    let x = 1\n\n    total += x\n}\n",
    );
    let lines: Vec<u32> = s.module.breakable_lines("main.spk").into_iter().collect();
    assert_eq!(lines, vec![4, 8, 10]);
    assert!(s.module.breakable_lines("other.spk").is_empty());
}

#[test]
fn watches_read_the_scripts_constants_and_enums() {
    // Constants are inlined by the compiler; watches still know them, and
    // the script's enum variants compare with the paused values.
    let s = build(
        "const MAX_HP: int = 100\nconst NAME: str = \"hero\"\nenum State { Idle, Hit(float) }\nvar hp: int = 40\nvar state: State = State.Idle\nfn on_update(dt: float) {\n    let names = [\"a\", \"b\"]\n    game.log(str(names.len()))\n}\n",
    );
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    vm.set_debugger(Some(debugger("main.spk", &[8])));
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.update, &[Value::Float(0.1)], &mut ctx)
            .unwrap(),
        CallOutcome::Paused
    );
    let w = |e: &str| inst.eval_watch(&vm, Some(0), e);
    assert_eq!(w("hp < MAX_HP"), Ok(Value::Bool(true)));
    assert_eq!(w("MAX_HP - hp"), Ok(Value::Int(60)));
    assert_eq!(
        w("f\"{NAME}: {hp}/{MAX_HP}\""),
        Ok(Value::str("hero: 40/100"))
    );
    assert_eq!(w("state == State.Idle"), Ok(Value::Bool(true)));
    assert_eq!(w("state == State.Hit(1)"), Ok(Value::Bool(false)));
    assert_eq!(w("names.join(\",\")"), Ok(Value::str("a,b")));
    assert!(w("State.Run").unwrap_err().contains("no variant"));
    inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap();
    assert_eq!(ctx.log, vec!["2"]);
}

#[test]
fn step_out_of_the_top_level_call_continues_instead_of_stopping_elsewhere() {
    let s = build(
        "fn on_start() {\n    game.log(\"start\")\n}\nfn on_update(dt: float) {\n    game.log(\"update\")\n}\n",
    );
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    vm.set_debugger(Some(debugger("main.spk", &[5])));
    let args = [Value::Float(0.1)];
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.update, &args, &mut ctx)
            .unwrap(),
        CallOutcome::Paused
    );
    vm.debugger_mut().unwrap().clear_breakpoints();
    // Out of `on_update`: no script caller, so the step is over...
    inst.resume(&mut vm, &mut ctx, Resume::StepOut).unwrap();
    assert!(!vm.debugger().unwrap().is_stepping());
    // ...and the next hook runs through instead of pausing.
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.start, &[], &mut ctx)
            .unwrap(),
        CallOutcome::Done(Value::Unit)
    );
    // A step over past the end still stops at the next line that runs.
    vm.debugger_mut()
        .unwrap()
        .set_breakpoints("main.spk", [5])
        .unwrap();
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.update, &args, &mut ctx)
            .unwrap(),
        CallOutcome::Paused
    );
    vm.debugger_mut().unwrap().clear_breakpoints();
    inst.resume(&mut vm, &mut ctx, Resume::StepOver).unwrap();
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.start, &[], &mut ctx)
            .unwrap(),
        CallOutcome::Paused
    );
    assert_eq!(line(&inst, &vm), 2);
}

#[test]
fn skipping_a_breakpoint_keeps_the_step_that_was_pending() {
    let s = build(SCRIPT);
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    let args = [Value::Float(0.5)];
    // A breakpoint inside `add` hit while stepping over the call to it:
    // skipping it finishes the step over on the next line of `on_update`.
    vm.set_debugger(Some(debugger("main.spk", &[8, 3])));
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.update, &args, &mut ctx)
            .unwrap(),
        CallOutcome::Paused
    );
    assert_eq!(line(&inst, &vm), 8);
    inst.resume(&mut vm, &mut ctx, Resume::StepOver).unwrap();
    assert_eq!(vm.pause_reason(), Some(&PauseReason::Breakpoint));
    assert_eq!(line(&inst, &vm), 3);
    inst.resume(&mut vm, &mut ctx, Resume::Skip).unwrap();
    assert_eq!(vm.pause_reason(), Some(&PauseReason::Step));
    assert_eq!(line(&inst, &vm), 9);
    assert_eq!(local(&inst, &vm, 0, "y"), Some(Value::Int(3)));
    // A step landing on a line with a breakpoint stops there either way.
    vm.debugger_mut()
        .unwrap()
        .set_breakpoints("main.spk", [10])
        .unwrap();
    inst.resume(&mut vm, &mut ctx, Resume::StepOver).unwrap();
    assert_eq!(vm.pause_reason(), Some(&PauseReason::Breakpoint));
    inst.resume(&mut vm, &mut ctx, Resume::Skip).unwrap();
    assert_eq!(vm.pause_reason(), Some(&PauseReason::Step));
    assert_eq!(line(&inst, &vm), 10);
    assert!(ctx.log.is_empty());
    // Without a pending step, skipping is Continue.
    vm.debugger_mut()
        .unwrap()
        .set_breakpoints("main.spk", [8])
        .unwrap();
    inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap();
    assert_eq!(
        inst.call_hook_debuggable(&mut vm, s.update, &args, &mut ctx)
            .unwrap(),
        CallOutcome::Paused
    );
    assert_eq!(
        inst.resume(&mut vm, &mut ctx, Resume::Skip).unwrap(),
        CallOutcome::Done(Value::Unit)
    );
    assert_eq!(ctx.log, vec!["total 3", "total 6"]);
    assert!(!vm.debugger().unwrap().is_stepping());
}

#[test]
fn steps_go_through_array_methods_into_their_callbacks() {
    // `map` is Spark code compiled into the script, but not the user's:
    // Step Into on the call stops in the lambda, Step Out of the lambda
    // returns to the calling line, and nothing stops inside `map`.
    let src = "\
fn on_update(dt: float) {
    let xs = [1, 2]
    let ys = xs.map(fn(x) {
        let doubled = x * 2
        return doubled
    })
    game.log(f\"{ys}\")
}
";
    let s = build(src);
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut inst = instance(&s, &mut vm, &mut ctx);
    vm.set_debugger(Some(debugger("main.spk", &[3])));
    let out = inst
        .call_hook_debuggable(&mut vm, s.update, &[Value::Float(0.1)], &mut ctx)
        .unwrap();
    assert_eq!(out, CallOutcome::Paused);
    assert_eq!(line(&inst, &vm), 3);
    inst.resume(&mut vm, &mut ctx, Resume::StepInto).unwrap();
    let stack = inst.paused_stack(&vm);
    assert_eq!(stack[0].line, 4, "{stack:?}");
    assert_eq!(stack[0].path, "main.spk");
    assert!(
        stack.iter().any(|f| f.function.starts_with("array.map")),
        "{stack:?}"
    );
    assert_eq!(local(&inst, &vm, 0, "x"), Some(Value::Int(1)));
    // Stepping on goes through the lambda's lines only.
    inst.resume(&mut vm, &mut ctx, Resume::StepInto).unwrap();
    assert_eq!(line(&inst, &vm), 5);
    inst.resume(&mut vm, &mut ctx, Resume::StepInto).unwrap();
    assert_eq!(
        line(&inst, &vm),
        4,
        "the second element {:?}",
        inst.paused_stack(&vm)
    );
    assert_eq!(local(&inst, &vm, 0, "x"), Some(Value::Int(2)));
    inst.resume(&mut vm, &mut ctx, Resume::StepOut).unwrap();
    assert_eq!(line(&inst, &vm), 3, "the call site of `map`");
    assert_eq!(inst.paused_stack(&vm).len(), 1);
    inst.resume(&mut vm, &mut ctx, Resume::StepOver).unwrap();
    assert_eq!(line(&inst, &vm), 7);
    assert_eq!(
        inst.resume(&mut vm, &mut ctx, Resume::Continue).unwrap(),
        CallOutcome::Done(Value::Unit)
    );
    assert_eq!(ctx.log, vec!["[2, 4]"]);
}
