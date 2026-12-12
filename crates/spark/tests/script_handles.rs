//! Script handles, `pub` members, signals and per-type message handlers:
//! what the checker accepts and rejects, and what reaches the host.
//!
//! The host here is a recorder: every script-handle operation is logged
//! with its arguments, and reads and calls answer from a small table, so
//! the tests see exactly which [`ScriptOp`]s a program performs.

use spark::{
    Diagnostic, HostRegistry, Instance, Module, ScriptOp, SourceMap, Type, Value, Vm,
    compile_with_imports, render_all, script_interface,
};
use std::rc::Rc;

/// The host context: the log of operations and the value of `health.hp`.
#[derive(Debug, Default)]
struct Host {
    log: Vec<String>,
    hp: f64,
    fail: bool,
    /// The emitting stack of each `emit` (`function:line`, innermost first).
    sites: Vec<Vec<String>>,
}

fn op_text(op: &ScriptOp) -> String {
    match op {
        ScriptOp::Valid => "valid".into(),
        ScriptOp::Get(n) => format!("get {n}"),
        ScriptOp::Set(n) => format!("set {n}"),
        ScriptOp::Call(n) => format!("call {n}"),
        ScriptOp::Emit(n) => format!("emit {n}"),
        ScriptOp::Connect {
            signal,
            target,
            function,
        } => format!("connect {signal} -> {target}:{function}"),
        ScriptOp::Disconnect {
            signal,
            target,
            function,
        } => format!("disconnect {signal} -> {target}:{function}"),
        ScriptOp::ConnectValue {
            signal,
            target,
            function,
        } => format!("connect {signal} -> {target}:{function} (value)"),
    }
}

fn registry(handles: bool) -> HostRegistry<Host> {
    let mut r = HostRegistry::new();
    r.register_standard_hooks().unwrap();
    r.enable_messages("on_message").unwrap();
    if handles {
        r.enable_script_handles(|host: &mut Host, call, args| {
            let args: Vec<String> = args.iter().map(ToString::to_string).collect();
            if matches!(call.op, ScriptOp::Emit(_)) {
                let site = call.site.iter();
                host.sites
                    .push(site.map(|f| format!("{}:{}", f.function, f.line)).collect());
            }
            host.log.push(format!(
                "{} {} [{}]",
                call.script,
                op_text(call.op),
                args.join(", ")
            ));
            if host.fail {
                return Err("the entity has no `health` script".into());
            }
            Ok(match call.op {
                ScriptOp::Valid => Value::Bool(true),
                ScriptOp::Get(_) => Value::Float(host.hp),
                ScriptOp::Call(f) if &**f == "damage" => Value::Float(host.hp - 1.0),
                _ => Value::Unit,
            })
        });
    }
    r
}

const HEALTH: &str = "\
export var hp = 10.0
pub let max = 20.0
var secret = 1
signal died(by: entity)
signal hurt(amount: float, by: entity)
pub fn damage(n: float) -> float {
    hp -= n
    if hp <= 0.0 { died.emit(self) }
    return hp
}
pub fn reset() { hp = max }
fn private_helper() { }
";

fn files(main: &str) -> SourceMap {
    SourceMap::new()
        .with("scripts/health.spk", HEALTH)
        .with("scripts/main.spk", main)
}

fn build_with(src: &str, handles: bool) -> Result<Module<Host>, Vec<Diagnostic>> {
    let reg = registry(handles);
    let mut files = files(src);
    compile_with_imports(src, "scripts/main.spk", &reg, &mut files)
}

fn build(src: &str) -> Rc<Module<Host>> {
    match build_with(src, true) {
        Ok(m) => Rc::new(m),
        Err(d) => panic!("{}", render_all(&d, src, "scripts/main.spk")),
    }
}

fn errors(src: &str) -> Vec<String> {
    match build_with(src, true) {
        Ok(_) => panic!("expected errors"),
        Err(d) => d
            .into_iter()
            .flat_map(|d| {
                let mut all = vec![d.message.clone()];
                all.extend(d.notes.iter().cloned());
                all
            })
            .collect(),
    }
}

fn assert_error(src: &str, needle: &str) {
    let errs = errors(src);
    assert!(
        errs.iter().any(|e| e.contains(needle)),
        "expected `{needle}` in {errs:#?}"
    );
}

fn run(src: &str, function: &str, args: &[Value], host: &mut Host) -> Value {
    let m = build(src);
    let mut vm = Vm::new();
    let mut inst = Instance::new(m, 5);
    inst.init_globals(&mut vm, host).unwrap();
    inst.call(&mut vm, function, args, host).unwrap()
}

#[test]
fn handles_read_write_and_call_through_the_host() {
    let src = "\
import \"scripts/health.spk\"
fn go(e: entity) -> float {
    let h = e.script(health)
    if not h.valid() { return -1.0 }
    h.hp = h.hp + 2.0
    h.hp += 1.0
    let m = h.max
    return h.damage(m)
}
";
    let mut host = Host {
        hp: 7.0,
        ..Host::default()
    };
    let r = run(src, "go", &[Value::Entity(9)], &mut host);
    assert_eq!(r, Value::Float(6.0));
    assert_eq!(
        host.log,
        [
            "scripts/health.spk valid [entity(9)]",
            "scripts/health.spk get hp [entity(9)]",
            "scripts/health.spk set hp [entity(9), 9.0]",
            "scripts/health.spk get hp [entity(9)]",
            "scripts/health.spk set hp [entity(9), 8.0]",
            "scripts/health.spk get max [entity(9)]",
            "scripts/health.spk call damage [entity(9), 7.0]",
        ]
    );
}

#[test]
fn handle_types_flow_through_variables_parameters_and_arrays() {
    let src = "\
import \"scripts/health.spk\"
var targets: [health] = []
export var boss: health
fn add(h: health) { targets.push(h) }
fn first() -> health { return targets[0] }
fn same(a: health, b: health) -> bool { return a == b }
fn owner(h: health) -> entity { return h.entity }
fn go(e: entity) -> bool {
    add(e.script(health))
    return same(first(), e.script(health)) and owner(first()) == e
}
";
    let mut host = Host::default();
    let r = run(src, "go", &[Value::Entity(3)], &mut host);
    assert_eq!(r, Value::Bool(true));
    assert!(host.log.is_empty(), "retyping must not call the host");
}

#[test]
fn emit_and_connect_reach_the_host() {
    let src = "\
import \"scripts/health.spk\"
signal opened(by: entity, code: int)
fn on_died(by: entity) { }
fn on_hurt(amount: float, by: entity) { }
pub fn ping(by: entity, code: int) { }
fn go(e: entity) {
    opened.emit(e, 4)
    let h = e.script(health)
    h.died.connect(on_died)
    h.hurt.connect(on_hurt)
    h.died.disconnect(on_died)
    opened.connect(ping)
}
";
    let mut host = Host::default();
    run(src, "go", &[Value::Entity(2)], &mut host);
    assert_eq!(
        host.log,
        [
            "scripts/main.spk emit opened [entity(5), entity(2), 4]",
            "scripts/health.spk connect died -> scripts/main.spk:on_died [entity(2), entity(5)]",
            "scripts/health.spk connect hurt -> scripts/main.spk:on_hurt [entity(2), entity(5)]",
            "scripts/health.spk disconnect died -> scripts/main.spk:on_died [entity(2), entity(5)]",
            "scripts/main.spk connect opened -> scripts/main.spk:ping [entity(5), entity(5)]",
        ]
    );
}

/// While a debugger is armed, an `emit` tells the host where it was
/// emitted and a `send` records the sender's stack (both are delivered
/// after the call returns, so a debugger stopped in the receiver shows
/// them); without one neither costs anything.
#[test]
fn emits_and_sends_carry_the_senders_stack_while_a_debugger_is_armed() {
    let src = "\
signal opened(by: entity)
fn ring(e: entity) {
    opened.emit(e)
    e.send(3)
}
fn go(e: entity) {
    ring(e)
}
";
    let m = build(src);
    let mut host = Host::default();
    let mut vm = Vm::new();
    let mut inst = Instance::new(m, 5);
    inst.init_globals(&mut vm, &mut host).unwrap();
    inst.call(&mut vm, "go", &[Value::Entity(2)], &mut host)
        .unwrap();
    assert_eq!(host.sites, [Vec::<String>::new()]);
    assert!(vm.take_messages()[0].trace.is_empty());
    // A breakpoint in another file arms the debugger for every call.
    let mut d = spark::Debugger::new();
    d.set_breakpoints("scripts/other.spk", [1]).unwrap();
    vm.set_debugger(Some(d));
    inst.call(&mut vm, "go", &[Value::Entity(2)], &mut host)
        .unwrap();
    assert_eq!(host.sites[1], ["ring:3", "go:7"]);
    let sent = vm.take_messages();
    let trace: Vec<(&str, u32)> = sent[0]
        .trace
        .iter()
        .map(|f| (f.function.as_str(), f.line))
        .collect();
    assert_eq!(trace, [("ring", 4), ("go", 7)]);
}

#[test]
fn connecting_to_another_scripts_function() {
    let src = "\
import \"scripts/health.spk\"
signal fell()
fn go(e: entity) { fell.connect(e.script(health).reset) }
";
    let mut host = Host::default();
    run(src, "go", &[Value::Entity(2)], &mut host);
    assert_eq!(
        host.log,
        ["scripts/main.spk connect fell -> scripts/health.spk:reset [entity(5), entity(2)]"]
    );
}

#[test]
fn host_errors_become_runtime_errors() {
    let src =
        "import \"scripts/health.spk\"\nfn go(e: entity) -> float { return e.script(health).hp }";
    let m = build(src);
    let mut vm = Vm::new();
    let mut host = Host {
        fail: true,
        ..Host::default()
    };
    let mut inst = Instance::new(m, 1);
    inst.init_globals(&mut vm, &mut host).unwrap();
    let err = inst
        .call(&mut vm, "go", &[Value::Entity(4)], &mut host)
        .unwrap_err();
    assert!(
        err.message.contains("the entity has no `health` script"),
        "{}",
        err.message
    );
}

#[test]
fn interface_lists_public_members_only() {
    let reg = registry(true);
    let mut files = SourceMap::new();
    let i = script_interface(HEALTH, "scripts/health.spk", &reg, &mut files).unwrap();
    let vars: Vec<_> = i
        .variables
        .iter()
        .map(|v| (v.name.as_str(), v.writable, v.exported))
        .collect();
    assert_eq!(vars, [("hp", true, true), ("max", false, false)]);
    let fns: Vec<_> = i
        .functions
        .iter()
        .map(|f| format!("{}{}", f.name, f.signature()))
        .collect();
    assert_eq!(fns, ["damage(n: float) -> float", "reset()"]);
    let sigs: Vec<_> = i
        .signals
        .iter()
        .map(|s| format!("{}{}", s.name, s.signature()))
        .collect();
    assert_eq!(
        sigs,
        ["died(by: entity)", "hurt(amount: float, by: entity)"]
    );
    assert_eq!(i.variable("hp").unwrap().ty, Type::Float);
}

#[test]
fn module_reports_its_own_interface() {
    let m = build(HEALTH);
    let i = m.interface();
    assert_eq!(i.functions.len(), 2);
    assert!(m.is_public_function("damage"));
    assert!(!m.is_public_function("private_helper"));
}

#[test]
fn scripts_may_import_each_other() {
    let a = "\
import \"scripts/b.spk\"
pub var score = 0
pub fn hit(other: b) { other.bump(self.script(a)) }
";
    let b = "\
import \"scripts/a.spk\"
pub fn bump(from: a) { from.score += 1 }
";
    let reg = registry(true);
    let mut files = SourceMap::new()
        .with("scripts/a.spk", a)
        .with("scripts/b.spk", b);
    let d = compile_with_imports(a, "scripts/a.spk", &reg, &mut files).unwrap_err();
    assert!(
        d[0].notes
            .iter()
            .any(|n| n.contains("import \"scripts/a.spk\"")),
        "{d:?}"
    );
    let a = format!("import \"scripts/a.spk\"\n{a}");
    files.insert("scripts/a.spk", a.clone());
    let m = compile_with_imports(&a, "scripts/a.spk", &reg, &mut files);
    assert!(m.is_ok(), "{:?}", m.err());
    let m = compile_with_imports(b, "scripts/b.spk", &reg, &mut files);
    assert!(m.is_ok(), "{:?}", m.err());
}

#[test]
fn a_script_may_name_its_own_type() {
    let src = "\
import \"scripts/main.spk\"
pub var level = 1
pub fn peer(e: entity) -> int { return e.script(main).level }
";
    let mut host = Host {
        hp: 0.0,
        ..Host::default()
    };
    let reg = registry(true);
    let mut files = SourceMap::new().with("scripts/main.spk", src);
    let m = compile_with_imports(src, "scripts/main.spk", &reg, &mut files);
    assert!(m.is_ok(), "{:?}", m.err());
    let _ = &mut host;
}

#[test]
fn modules_stay_modules() {
    let util = "const K = 3\nfn twice(n: int) -> int { return n * 2 }";
    let src = "import \"scripts/util.spk\"\nfn go() -> int { return util.twice(util.K) }";
    let reg = registry(true);
    let mut files = SourceMap::new().with("scripts/util.spk", util);
    let m = compile_with_imports(src, "scripts/main.spk", &reg, &mut files).unwrap();
    let mut vm = Vm::new();
    let mut host = Host::default();
    let mut inst = Instance::new(Rc::new(m), 1);
    inst.init_globals(&mut vm, &mut host).unwrap();
    assert_eq!(
        inst.call(&mut vm, "go", &[], &mut host).unwrap(),
        Value::Int(6)
    );
}

// ---- error paths ----

#[test]
fn unknown_members_are_reported_with_suggestions() {
    assert_error(
        "import \"scripts/health.spk\"\nfn f(e: entity) -> float { return e.script(health).hpp }",
        "no public member `hpp`",
    );
    assert_error(
        "import \"scripts/health.spk\"\nfn f(e: entity) -> float { return e.script(health).hpp }",
        "`hp`",
    );
    assert_error(
        "import \"scripts/health.spk\"\nfn f(e: entity) { e.script(health).secret = 2 }",
        "secret",
    );
    assert_error(
        "import \"scripts/health.spk\"\nfn f(e: entity) { e.script(health).private_helper() }",
        "private_helper",
    );
}

#[test]
fn pub_let_is_read_only_from_outside() {
    assert_error(
        "import \"scripts/health.spk\"\nfn f(e: entity) { e.script(health).max = 3.0 }",
        "read-only",
    );
}

#[test]
fn handle_arguments_are_type_checked() {
    assert_error(
        "import \"scripts/health.spk\"\nfn f(e: entity) { e.script(health).damage(\"a\") }",
        "expected `float`",
    );
    assert_error(
        "import \"scripts/health.spk\"\nfn f(e: entity) { e.script(health).hp = true }",
        "bool",
    );
    assert_error(
        "import \"scripts/health.spk\"\nfn f(e: entity) -> int { return e.script(health).damage(1.0) }",
        "float",
    );
}

#[test]
fn script_names_are_types_not_values() {
    assert_error(
        "import \"scripts/health.spk\"\nfn f() { let x = health }",
        "e.script(health)",
    );
    assert_error(
        "import \"scripts/health.spk\"\nfn f() { health.reset() }",
        "is a script",
    );
    assert_error(
        "import \"scripts/health.spk\"\nfn f(e: entity) -> health { return e }",
        "health",
    );
    assert_error(
        "import \"scripts/health.spk\"\nfn f(e: entity) { e.script(nothing) }",
        "nothing",
    );
}

#[test]
fn signals_are_checked() {
    // emit with wrong arguments
    assert_error(
        "signal opened(by: entity)\nfn f() { opened.emit(3) }",
        "expected `entity`",
    );
    // emitting another script's signal
    assert_error(
        "import \"scripts/health.spk\"\nfn f(e: entity) { e.script(health).died.emit(e) }",
        "emit",
    );
    // a signal is not a value
    assert_error(
        "signal opened(by: entity)\nfn f() { let s = opened }",
        "opened",
    );
    // incompatible handler
    assert_error(
        "import \"scripts/health.spk\"\nfn g(n: int) { }\nfn f(e: entity) { e.script(health).died.connect(g) }",
        "cannot be connected",
    );
    // duplicate signal
    assert_error("signal a()\nsignal a()\nfn f() { }", "duplicate signal `a`");
    // unknown signal method
    assert_error("signal a()\nfn f() { a.fire() }", "fire");
}

#[test]
fn hosts_without_handles_reject_script_imports() {
    let errs = match build_with("import \"scripts/health.spk\"\nfn f(e: entity) { }", false) {
        Ok(_) => panic!("expected errors"),
        Err(d) => d.into_iter().map(|d| d.message).collect::<Vec<_>>(),
    };
    assert!(
        errs.iter()
            .any(|e| e.contains("does not support script handles")),
        "{errs:?}"
    );
}

#[test]
fn errors_in_an_imported_script_are_reported_at_the_import() {
    let bad = "pub fn f() -> int { return 1 }\nexport var x: nope";
    let reg = registry(true);
    let src = "import \"scripts/bad.spk\"\nfn g() { }";
    let mut files = SourceMap::new().with("scripts/bad.spk", bad);
    let errs = compile_with_imports(src, "scripts/main.spk", &reg, &mut files).unwrap_err();
    assert!(
        errs.iter().any(|d| d.message.contains("bad")),
        "{:?}",
        errs.iter().map(|d| &d.message).collect::<Vec<_>>()
    );
}

#[test]
fn pub_is_only_for_functions_and_variables() {
    let reg = registry(true);
    let mut files = SourceMap::new();
    let errs = compile_with_imports("pub export var x = 1", "scripts/main.spk", &reg, &mut files)
        .unwrap_err();
    assert!(!errs.is_empty());
}

// ---- several message handlers ----

#[test]
fn messages_dispatch_by_type() {
    let src = "\
import \"msgs.spk\" as m
var log: [str] = []
fn on_message(h: m.Hit, from: entity) { log.push(\"hit\") }
fn on_message(h: m.Heal, from: entity) { log.push(f\"heal {h.amount}\") }
fn on_message(x: float, from: entity) { log.push(f\"float {x}\") }
fn joined() -> str {
    var out = \"\"
    for s in log {
        if out != \"\" { out += \", \" }
        out += s
    }
    return out
}
fn direct() { on_message(m.Heal { amount: 2 }, self) }
";
    let sender = "\
import \"msgs.spk\"
fn go(t: entity) {
    t.send(msgs.Hit.Big(3))
    t.send(msgs.Heal { amount: 5 })
    t.send(4)
    t.send(\"nope\")
}
";
    let reg = registry(true);
    let mut files = SourceMap::new().with(
        "msgs.spk",
        "enum Hit { Small, Big(int) }\nstruct Heal { amount: int }",
    );
    let r = Rc::new(compile_with_imports(src, "r.spk", &reg, &mut files).unwrap());
    let s = Rc::new(compile_with_imports(sender, "s.spk", &reg, &mut files).unwrap());
    let types: Vec<String> = r.message_types().map(|t| t.to_string()).collect();
    assert_eq!(types, ["Hit", "Heal", "float"]);
    let mut vm = Vm::new();
    let mut host = Host::default();
    let mut ri = Instance::new(Rc::clone(&r), 1);
    ri.init_globals(&mut vm, &mut host).unwrap();
    let mut si = Instance::new(s, 2);
    si.init_globals(&mut vm, &mut host).unwrap();
    si.call(&mut vm, "go", &[Value::Entity(1)], &mut host)
        .unwrap();
    let msgs = vm.take_messages();
    let outcomes: Vec<String> = msgs
        .iter()
        .map(|m| format!("{:?}", ri.deliver_message(&mut vm, m, &mut host).unwrap()))
        .collect();
    assert_eq!(outcomes[..3], ["Delivered", "Delivered", "Delivered"]);
    assert_ne!(outcomes[3], "Delivered");
    ri.call(&mut vm, "direct", &[], &mut host).unwrap();
    assert_eq!(
        ri.call(&mut vm, "joined", &[], &mut host).unwrap(),
        Value::Str("hit, heal 5, float 4.0, heal 2".into())
    );
}

#[test]
fn duplicate_message_types_are_rejected() {
    assert_error(
        "fn on_message(m: int, from: entity) { }\nfn on_message(m: int, from: entity) { }",
        "duplicate message handler for `int`",
    );
    assert_error(
        "fn on_message(m: int, from: entity) { }\nfn on_message(m: str, from: entity) { }\nfn f() { on_message(true, self) }",
        "no `on_message` handler of this script takes a `bool`",
    );
}

#[test]
fn other_functions_still_cannot_be_redefined() {
    assert_error("fn f() { }\nfn f() { }", "f");
}

#[test]
fn a_handle_call_that_pauses_on_the_host_pauses_the_caller_until_its_result() {
    // A host that "runs the function on its own VM and it paused": the
    // calling call pauses at the handle call and continues with the result
    // the host hands back.
    let mut r: HostRegistry<Host> = HostRegistry::new();
    let hooks = r.register_standard_hooks().unwrap();
    r.enable_script_handles(|host: &mut Host, call, _args| {
        host.log
            .push(format!("debugger: {}", call.debugger.is_some()));
        if call.debugger.is_some() {
            Err(spark::PAUSED_IN_CALL.to_string())
        } else {
            Ok(Value::Float(1.0))
        }
    });
    let src = "import \"scripts/health.spk\"
export var got: float = 0.0
fn on_update(dt: float) {
    let h = self.script(health)
    got = h.damage(2.0)
    got += 0.5
}
";
    let m = Rc::new(compile_with_imports(src, "scripts/main.spk", &r, &mut files(src)).unwrap());
    let mut host = Host::default();
    let mut vm = Vm::new();
    let mut inst = Instance::new(Rc::clone(&m), 5);
    inst.init_globals(&mut vm, &mut host).unwrap();
    // Without a debugger (and in plain calls) the host gets none.
    inst.call_hook_id(&mut vm, hooks.on_update, &[Value::Float(0.1)], &mut host)
        .unwrap();
    assert_eq!(inst.get_export("got").cloned(), Some(Value::Float(1.5)));
    // An unarmed debugger cannot stop anything: handle calls run plainly.
    vm.set_debugger(Some(spark::Debugger::new()));
    let out = inst
        .call_hook_debuggable(&mut vm, hooks.on_update, &[Value::Float(0.1)], &mut host)
        .unwrap();
    assert_eq!(out, spark::CallOutcome::Done(Value::Unit));
    // Armed (a breakpoint in a file this call never reaches), the host
    // gets the debugger.
    let mut armed = spark::Debugger::new();
    armed.set_breakpoints("scripts/elsewhere.spk", [1]).unwrap();
    vm.set_debugger(Some(armed));
    let out = inst
        .call_hook_debuggable(&mut vm, hooks.on_update, &[Value::Float(0.1)], &mut host)
        .unwrap();
    assert_eq!(out, spark::CallOutcome::Paused);
    assert_eq!(
        host.log,
        ["debugger: false", "debugger: false", "debugger: true"]
    );
    assert!(vm.is_awaiting_call());
    assert_eq!(inst.paused_stack(&vm)[0].line, 5);
    // It needs the result.
    assert!(
        inst.resume(&mut vm, &mut host, spark::Resume::Continue)
            .is_err()
    );
    let out = inst
        .resume_with_result(
            &mut vm,
            &mut host,
            spark::Resume::Continue,
            Ok(Value::Float(4.0)),
        )
        .unwrap();
    assert_eq!(out, spark::CallOutcome::Done(Value::Unit));
    assert_eq!(inst.get_export("got").cloned(), Some(Value::Float(4.5)));
    // An error result fails the call at the handle call.
    inst.call_hook_debuggable(&mut vm, hooks.on_update, &[Value::Float(0.1)], &mut host)
        .unwrap();
    let e = inst
        .resume_with_result(
            &mut vm,
            &mut host,
            spark::Resume::Continue,
            Err("in `health.damage`: boom".into()),
        )
        .unwrap_err();
    assert_eq!(e.message, "in `health.damage`: boom");
    assert_eq!(
        (e.trace[0].function.as_str(), e.trace[0].line),
        ("on_update", 5)
    );
    assert!(!vm.is_paused());
    // A call that does not wait cannot take a result.
    vm.set_debugger(Some({
        let mut d = spark::Debugger::new();
        d.set_breakpoints("scripts/main.spk", [4]).unwrap();
        d
    }));
    inst.call_hook_debuggable(&mut vm, hooks.on_update, &[Value::Float(0.1)], &mut host)
        .unwrap();
    assert!(!vm.is_awaiting_call());
    assert!(
        inst.resume_with_result(&mut vm, &mut host, spark::Resume::Continue, Ok(Value::Unit))
            .is_err()
    );
}
