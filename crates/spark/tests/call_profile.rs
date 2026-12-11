//! Per-function call timing ("deep profiling"): every Spark function call
//! is recorded with its depth, imported functions keep their file, faults
//! and breakpoints do not corrupt the records, and results are identical
//! with timing on and off.

use spark::{
    CallOutcome, Debugger, HostRegistry, Instance, Module, SourceMap, Type, Value, Vm, compile,
    compile_with_imports, render_all,
};
use std::rc::Rc;

#[derive(Default)]
struct Ctx {
    log: Vec<String>,
}

fn registry() -> (HostRegistry<Ctx>, spark::HookId) {
    let mut r: HostRegistry<Ctx> = HostRegistry::new();
    r.function("game", "log", &[Type::Str], Type::Unit, |c: &mut Ctx, a| {
        c.log.push(a[0].as_str().unwrap_or_default().to_string());
        Ok(Value::Unit)
    })
    .unwrap();
    let hooks = r.register_standard_hooks().unwrap();
    (r, hooks.on_update)
}

fn build(src: &str) -> (Rc<Module<Ctx>>, spark::HookId) {
    let (reg, update) = registry();
    match compile(src, "main.spk", &reg) {
        Ok(m) => (Rc::new(m), update),
        Err(d) => panic!("{}", render_all(&d, src, "main.spk")),
    }
}

const SCRIPT: &str = "\
var total = 0
fn leaf(a: int) -> int {
    return a * 2
}
fn middle(n: int) -> int {
    var s = 0
    for i in 0..n {
        s += leaf(i)
    }
    return s
}
fn on_update(dt: float) {
    total += middle(3)
    total += leaf(1)
    game.log(str(total))
}
";

/// (function, depth) of each record, in finishing order.
fn shape(records: &[spark::CallRecord]) -> Vec<(String, u16)> {
    records
        .iter()
        .map(|r| (r.function.to_string(), r.depth))
        .collect()
}

#[test]
fn nested_calls_are_recorded_with_depth_and_results_do_not_change() {
    let (module, update) = build(SCRIPT);
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    let mut inst = Instance::new(Rc::clone(&module), 1);
    inst.init_globals(&mut vm, &mut ctx).unwrap();
    let args = [Value::Float(0.1)];

    // Off: nothing is recorded.
    inst.call_hook_id(&mut vm, update, &args, &mut ctx).unwrap();
    assert!(vm.take_call_records().is_empty());

    vm.set_call_profiling(true);
    assert!(vm.is_call_profiling());
    inst.call_hook_id(&mut vm, update, &args, &mut ctx).unwrap();
    let records = vm.take_call_records();
    let leaf = ("leaf".to_string(), 2);
    assert_eq!(
        shape(&records),
        [
            leaf.clone(),
            leaf.clone(),
            leaf,
            ("middle".into(), 1),
            ("leaf".into(), 1),
            ("on_update".into(), 0),
        ]
    );
    let outer = records.last().unwrap();
    assert_eq!(&*outer.path, "main.spk");
    for r in &records {
        assert!(r.start >= outer.start);
        assert!(r.start + r.duration <= outer.start + outer.duration);
    }
    // Taken once.
    assert!(vm.take_call_records().is_empty());

    vm.set_call_profiling(false);
    inst.call_hook_id(&mut vm, update, &args, &mut ctx).unwrap();
    assert!(vm.take_call_records().is_empty());
    // 6 + 2 per call, identical with and without timing.
    assert_eq!(ctx.log, ["8", "16", "24"]);
}

#[test]
fn imported_functions_keep_their_file() {
    let (reg, update) = registry();
    let lib = "fn twice(x: int) -> int {\n    return x * 2\n}\n";
    let main = "import \"scripts/lib.spk\" as lib\nvar n = 0\nfn on_update(dt: float) {\n    n = lib.twice(n + 1)\n}\n";
    let mut sources = SourceMap::new().with("scripts/lib.spk", lib);
    let module = match compile_with_imports(main, "scripts/main.spk", &reg, &mut sources) {
        Ok(m) => Rc::new(m),
        Err(d) => panic!("{}", render_all(&d, main, "main.spk")),
    };
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    vm.set_call_profiling(true);
    let mut inst = Instance::new(module, 1);
    inst.init_globals(&mut vm, &mut ctx).unwrap();
    vm.take_call_records();
    inst.call_hook_id(&mut vm, update, &[Value::Float(0.1)], &mut ctx)
        .unwrap();
    let records = vm.take_call_records();
    let inner = &records[0];
    assert_eq!(&*inner.path, "scripts/lib.spk", "{records:?}");
    assert_eq!(inner.depth, 1);
    assert!(inner.function.contains("twice"), "{records:?}");
}

#[test]
fn faults_and_breakpoints_leave_consistent_records() {
    let src = "\
fn boom(a: int) -> int {
    return 10 / a
}
fn on_update(dt: float) {
    let x = boom(0)
    game.log(str(x))
}
";
    let (module, update) = build(src);
    let mut ctx = Ctx::default();
    let mut vm = Vm::new();
    vm.set_call_profiling(true);
    let mut inst = Instance::new(module, 1);
    inst.init_globals(&mut vm, &mut ctx).unwrap();
    vm.take_call_records();
    assert!(
        inst.call_hook_id(&mut vm, update, &[Value::Float(0.1)], &mut ctx)
            .is_err()
    );
    // The calls the fault unwound are closed when taken.
    assert_eq!(
        shape(&vm.take_call_records()),
        [("boom".into(), 1), ("on_update".into(), 0)]
    );

    // A breakpoint in a profiled debuggable call still pauses, and the
    // call finishes normally afterwards.
    let (module, update) = build(SCRIPT);
    let mut inst = Instance::new(module, 2);
    inst.init_globals(&mut vm, &mut ctx).unwrap();
    let mut d = Debugger::new();
    d.set_breakpoints("main.spk", [3]).unwrap();
    vm.set_debugger(Some(d));
    vm.take_call_records();
    let out = inst
        .call_hook_debuggable(&mut vm, update, &[Value::Float(0.1)], &mut ctx)
        .unwrap();
    assert_eq!(out, CallOutcome::Paused);
    vm.set_debugger(None);
    let out = inst
        .resume(&mut vm, &mut ctx, spark::Resume::Continue)
        .unwrap();
    assert_eq!(out, CallOutcome::Done(Value::Unit));
    let records = vm.take_call_records();
    assert_eq!(records.last().map(|r| &*r.function), Some("on_update"));
    assert_eq!(ctx.log.last().map(String::as_str), Some("8"));
}

/// A call-heavy hook: 200 calls of a small function per call.
const HEAVY: &str = "\
var total = 0
fn leaf(a: int) -> int {
    return a * 2 + 1
}
fn on_update(dt: float) {
    var s = 0
    for i in 0..200 {
        s += leaf(i)
    }
    total += s
}
";

/// Average time of one hook call of `HEAVY` over `n` calls.
fn time_calls(vm: &mut Vm, n: u32) -> std::time::Duration {
    let (module, update) = build(HEAVY);
    let mut ctx = Ctx::default();
    let mut inst = Instance::new(module, 1);
    inst.init_globals(vm, &mut ctx).unwrap();
    let args = [Value::Float(0.1)];
    for _ in 0..n / 10 {
        inst.call_hook_id(vm, update, &args, &mut ctx).unwrap();
        vm.take_call_records();
    }
    let start = std::time::Instant::now();
    for _ in 0..n {
        inst.call_hook_id(vm, update, &args, &mut ctx).unwrap();
        vm.take_call_records();
    }
    start.elapsed() / n
}

/// The cost of call timing, for docs/profiling.md:
/// `cargo test --release -p spark-lang --test call_profile -- --ignored --nocapture`.
#[test]
#[ignore = "timing measurement; run in release"]
fn measure_call_profiling_overhead() {
    let mut vm = Vm::new();
    let off = time_calls(&mut vm, 20_000);
    vm.set_call_profiling(true);
    let deep = time_calls(&mut vm, 20_000);
    vm.set_call_profiling(false);
    let off_again = time_calls(&mut vm, 20_000);
    // The interpreter alone (no native code), for comparison.
    let mut interp = Vm::new();
    interp.config_mut().jit = spark::JitMode::Off;
    let interpreted = time_calls(&mut interp, 20_000);
    #[allow(clippy::print_stdout)]
    {
        println!(
            "hook with 200 calls: off {off:?}, interpreter only {interpreted:?}, deep {deep:?} ({:.1}x off, {:.1}x interpreter), off again {off_again:?}",
            deep.as_secs_f64() / off.as_secs_f64(),
            deep.as_secs_f64() / interpreted.as_secs_f64()
        );
    }
}
