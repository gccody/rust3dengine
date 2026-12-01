//! Runtime faults and execution limits: stack depth, instruction budget,
//! traces, error rendering and VM reuse after errors.

mod common;

use common::*;
use spark::{Instance, TRACE_INNER_FRAMES, TRACE_OUTER_FRAMES, Value, Vm, VmConfig};

#[test]
fn deep_recursion_is_a_runtime_error_not_a_crash() {
    let src = "fn down(n: int) -> int {\n    return down(n + 1) + 1\n}\n";
    let mut h = Harness::new(src);
    let e = h.call("down", &[Value::Int(0)]).unwrap_err();
    assert_eq!(
        e.message,
        "stack overflow: maximum call depth of 1024 exceeded"
    );
    assert_eq!(e.line(), 2);
    // 1024 frames: the innermost and outermost are kept, one marker stands
    // for the rest.
    assert_eq!(e.trace.len(), TRACE_INNER_FRAMES + 1 + TRACE_OUTER_FRAMES);
    let marker = &e.trace[TRACE_INNER_FRAMES];
    assert!(marker.is_omission());
    let omitted = 1024 - TRACE_INNER_FRAMES - TRACE_OUTER_FRAMES;
    assert_eq!(marker.function, format!("... {omitted} frames omitted ..."));
    assert!(
        e.trace
            .iter()
            .filter(|f| !f.is_omission())
            .all(|f| f.function == "down" && f.line == 2)
    );
    let shown = e.render(src);
    assert_eq!(shown.lines().filter(|l| l.contains("at down")).count(), 32);
    assert!(shown.contains(&format!("    ... {omitted} frames omitted ...\n")));
}

#[test]
fn shallow_traces_are_complete() {
    // Exactly at the threshold nothing is omitted.
    let depth = TRACE_INNER_FRAMES + TRACE_OUTER_FRAMES + 1;
    let src = format!(
        "fn down(n: int) -> int {{\n    if n == {} {{ return 10 / (n - n) }}\n    return down(n + 1)\n}}\n",
        depth - 1
    );
    let mut h = Harness::new(&src);
    let e = h.call("down", &[Value::Int(0)]).unwrap_err();
    assert_eq!(e.trace.len(), depth);
    assert!(e.trace.iter().all(|f| !f.is_omission()));
}

#[test]
fn legitimately_deep_recursion_works_within_the_limit() {
    let src = "fn sum(n: int) -> int {\n    if n == 0 { return 0 }\n    return n + sum(n - 1)\n}\n";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("sum", &[Value::Int(1000)]), Value::Int(500_500));
    h.vm.config_mut().max_call_depth = 100_000;
    h.vm.config_mut().instruction_budget = None;
    assert_eq!(
        h.call_ok("sum", &[Value::Int(50_000)]),
        Value::Int(1_250_025_000)
    );
}

#[test]
fn infinite_loop_hits_the_instruction_budget() {
    let src = "fn spin() {\n    var i = 0\n    while true {\n        i += 1\n    }\n}\n";
    let mut h = Harness::new(src);
    let e = h.call("spin", &[]).unwrap_err();
    assert!(
        e.message
            .starts_with("instruction budget exceeded (10000000 instructions)"),
        "{}",
        e.message
    );
    assert!(e.line() >= 3 && e.line() <= 5);
    assert_eq!(h.vm.last_instruction_count(), 10_000_000);
    h.vm.config_mut().instruction_budget = Some(1000);
    let e = h.call("spin", &[]).unwrap_err();
    assert!(e.message.contains("(1000 instructions)"));
    assert_eq!(h.vm.last_instruction_count(), 1000);
}

#[test]
fn budget_applies_per_top_level_call() {
    let src = "fn work(n: int) -> int { var s = 0\n for i in 0..n { s += i }\n return s }";
    let mut h = Harness::new(src);
    h.vm.config_mut().instruction_budget = Some(5_000);
    for _ in 0..10 {
        assert_eq!(h.call_ok("work", &[Value::Int(1000)]), Value::Int(499_500));
    }
    assert!(h.vm.last_instruction_count() < 5_000);
    assert!(h.call("work", &[Value::Int(10_000)]).is_err());
    h.vm.config_mut().instruction_budget = None;
    assert_eq!(
        h.call_ok("work", &[Value::Int(100_000)]),
        Value::Int(4_999_950_000)
    );
}

#[test]
fn infinite_recursion_and_loops_inside_hooks_are_contained() {
    let src = "fn on_update(dt: float) {\n    while dt > 0.0 { }\n}\n";
    let mut h = Harness::new(src);
    h.vm.config_mut().instruction_budget = Some(10_000);
    let hooks = h.hooks;
    let e = h
        .inst
        .call_hook_id(
            &mut h.vm,
            hooks.on_update,
            &[Value::Float(1.0)],
            &mut h.world,
        )
        .unwrap_err();
    assert!(e.message.contains("instruction budget"));
}

#[test]
fn stack_traces_name_every_frame() {
    let src = "fn inner(x: int) -> int {\n    return 10 / x\n}\nfn middle(x: int) -> int {\n    return inner(x) + 1\n}\nfn outer() -> int {\n    return middle(0)\n}\n";
    let mut h = Harness::new(src);
    let e = h.call("outer", &[]).unwrap_err();
    assert_eq!(e.message, "integer division by zero");
    let frames: Vec<(&str, u32)> = e
        .trace
        .iter()
        .map(|f| (f.function.as_str(), f.line))
        .collect();
    assert_eq!(frames, vec![("inner", 2), ("middle", 5), ("outer", 8)]);
    assert_eq!(e.path, "test.spark");
    let text = e.to_string();
    assert!(
        text.starts_with("runtime error: integer division by zero at test.spark:2:12"),
        "{text}"
    );
    assert!(text.contains("at middle (test.spark:5:12)"), "{text}");
    let rendered = e.render(src);
    assert!(
        rendered.contains("2 |     return 10 / x\n  |            ^^^^^^"),
        "{rendered}"
    );
    assert!(
        rendered.contains("at outer (test.spark:8:12)"),
        "{rendered}"
    );
}

#[test]
fn vm_is_reusable_after_errors() {
    let src = "fn boom(a: [int]) -> int { return a[10] }\nfn ok(x: int) -> int { return x * 2 }";
    let mut h = Harness::new(src);
    for _ in 0..3 {
        assert!(h.call("boom", &[Value::array(vec![])]).is_err());
        assert_eq!(h.call_ok("ok", &[Value::Int(21)]), Value::Int(42));
    }
}

#[test]
fn string_growth_is_bounded() {
    let e = run_err(
        "int",
        "var s = \"0123456789abcdef\"\nwhile true { s = s + s }\nreturn 0",
    );
    assert!(e.message.starts_with("string too large"), "{}", e.message);
    assert_eq!(e.line(), 3);
}

#[test]
fn register_limit_is_enforced() {
    let src = "fn rec(n: int) -> int { return rec(n + 1) }";
    let module = compile_ok(src);
    let mut vm = Vm::with_config(VmConfig {
        instruction_budget: None,
        max_call_depth: 1_000_000,
        max_registers: 4096,
        ..VmConfig::default()
    });
    let mut world = World::new();
    let mut inst = Instance::new(module, SELF);
    let e = inst
        .call(&mut vm, "rec", &[Value::Int(0)], &mut world)
        .unwrap_err();
    assert_eq!(e.message, "stack overflow: register stack exhausted");
}

#[test]
fn host_argument_validation() {
    let src = "fn take(x: float, v: vec3) -> float { return x + v.x }";
    let mut h = Harness::new(src);
    // int widens to float at the boundary.
    assert_eq!(
        h.call_ok("take", &[Value::Int(2), Value::Vec3(glam::Vec3::ONE)]),
        Value::Float(3.0)
    );
    let e = h.call("take", &[Value::Float(1.0)]).unwrap_err();
    assert_eq!(e.message, "`take` expects 2 argument(s), but 1 were passed");
    assert_eq!(e.span, None);
    let e = h
        .call("take", &[Value::str("no"), Value::Vec3(glam::Vec3::ONE)])
        .unwrap_err();
    assert_eq!(
        e.message,
        "argument 1 of `take` must be `float`, but a `str` was passed"
    );
    let e = h.call("missing", &[]).unwrap_err();
    assert_eq!(e.message, "no function named `missing`");
    assert!(
        e.render("")
            .starts_with("runtime error: no function named `missing`")
    );
}

#[test]
fn heap_values_are_released_after_calls() {
    // The VM must not keep script-created arrays alive after a call returns.
    let src = "fn keep(a: [int]) -> int { let b = a\nlet c = [a, b]\nreturn c.len() }";
    let mut h = Harness::new(src);
    let arr = Value::array(vec![Value::Int(1)]);
    let Value::Array(rc) = &arr else {
        unreachable!()
    };
    assert_eq!(h.call_ok("keep", std::slice::from_ref(&arr)), Value::Int(2));
    assert_eq!(
        std::rc::Rc::strong_count(rc),
        1,
        "only `arr` itself may still own the array"
    );
    // Also after a runtime error.
    let src = "fn fail(a: [int]) -> int { let b = [a, a]\nreturn b[0][5] }";
    let mut h = Harness::new(src);
    assert!(h.call("fail", std::slice::from_ref(&arr)).is_err());
    assert_eq!(std::rc::Rc::strong_count(rc), 1);
}
