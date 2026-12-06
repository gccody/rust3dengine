//! Regression tests for resource-exhaustion and evaluation-order issues found
//! in review: quadratic lexing, unbounded formatting/output/allocation,
//! builtins that did O(n) work for one budget unit, per-initializer budgets,
//! unbounded diagnostics, and stale reads in component assignment.

mod common;

use common::*;
use glam::Vec3;
use spark::lexer::tokenize;
use spark::parser::parse;
use spark::{
    Instance, MAX_BUFFERED_OUTPUT, MAX_DIAGNOSTICS, MAX_SOURCE_LEN, Value, Vm, VmConfig, compile,
    render_all,
};
use std::time::{Duration, Instant};

fn vm_with(budget: Option<u64>, heap: Option<u64>) -> Vm {
    Vm::with_config(VmConfig {
        instruction_budget: budget,
        max_allocation_bytes: heap,
        ..VmConfig::default()
    })
}

fn call_with(
    vm: &mut Vm,
    src: &str,
    f: &str,
    args: &[Value],
) -> Result<Value, spark::RuntimeError> {
    let mut world = World::new();
    let mut inst = Instance::new(compile_ok(src), SELF);
    inst.init_globals(vm, &mut world)?;
    inst.call(vm, f, args, &mut world)
}

// 1. Lexer bracket matching is linear.
#[test]
fn unbalanced_brackets_lex_in_linear_time() {
    let n = 400_000;
    let inputs = [
        format!("{}{}", "(".repeat(n), "}".repeat(n)),
        format!("{{{}{}", "(".repeat(n), "}".repeat(n)),
        format!("{}{}", "[(".repeat(n / 2), "})".repeat(n / 2)),
    ];
    for src in &inputs {
        let start = Instant::now();
        let (tokens, _) = tokenize(src);
        assert!(tokens.len() > n);
        let (reg, _) = registry();
        assert!(compile(src, "b.spark", &reg).is_err());
        let elapsed = start.elapsed();
        assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
    }
}

// 2. Formatting is bounded and never builds oversized strings.
const BIG_ARRAY: &str = "
fn build() -> [str] {
    var s = \"x\"
    for i in 0..24 { s = s + s }
    var a: [str] = []
    for i in 0..200 { a.push(s) }
    return a
}
fn to_text() -> int { return str(build()).len() }
fn show() { print(build()) }
fn show_one() { let a = build()\n print(a[0], a[0]) }
";

#[test]
fn str_of_huge_array_is_an_error_not_an_abort() {
    let mut h = Harness::new(BIG_ARRAY);
    let e = h.call("to_text", &[]).unwrap_err();
    assert!(e.message.starts_with("string too large"), "{}", e.message);
    let e = h.call("show", &[]).unwrap_err();
    assert!(
        e.message.starts_with("print output too large"),
        "{}",
        e.message
    );
    let e = h.call("show_one", &[]).unwrap_err();
    assert!(
        e.message.starts_with("print output too large"),
        "{}",
        e.message
    );
    assert!(h.vm.take_output().is_empty());
}

#[test]
fn buffered_print_output_is_capped() {
    let src = "fn spam() {\n    var line = \"\"\n    for i in 0..1024 { line += \"y\" }\n    for i in 0..10000 { print(i, line) }\n}";
    let mut h = Harness::new(src);
    h.vm.config_mut().instruction_budget = None;
    h.call_ok("spam", &[]);
    let out = h.vm.take_output();
    let total: usize = out.iter().map(String::len).sum();
    assert!(total <= MAX_BUFFERED_OUTPUT + 200, "{total}");
    assert!(
        out[0].contains("earlier output line(s) were dropped"),
        "{}",
        out[0]
    );
    assert!(out.last().unwrap().starts_with("9999 "));
    assert!(h.vm.take_output().is_empty());
}

// 3. Total allocation per call is capped.
#[test]
fn total_allocation_per_call_is_capped() {
    let src = "
fn hog() -> int {
    var s = \"x\"
    for i in 0..20 { s = s + s }
    var keep: [str] = []
    for i in 0..1000 { keep.push(s.to_upper()) }
    return keep.len()
}
fn small(n: int) -> int {
    var a: [int] = []
    for i in 0..n { a.push(i) }
    return a.len()
}
fn concat(n: int) -> int {
    var s = \"\"
    for i in 0..n { s = s + \"ab\" }
    return s.len()
}
fn arrays(n: int) -> int {
    var c = 0
    for i in 0..n { let a = [i, i, i, i]\n c += a.len() }
    return c
}
";
    let mut vm = vm_with(None, Some(256 << 20));
    let e = call_with(&mut vm, src, "hog", &[]).unwrap_err();
    assert!(
        e.message.starts_with(
            "memory limit exceeded: a single call may allocate at most 268435456 bytes"
        ),
        "{}",
        e.message
    );
    let mut vm = vm_with(None, Some(1000));
    assert_eq!(
        call_with(&mut vm, src, "small", &[Value::Int(10)]),
        Ok(Value::Int(10))
    );
    // `[int]` elements are stored unboxed and charged at 8 bytes each.
    assert!(
        call_with(&mut vm, src, "small", &[Value::Int(200)])
            .unwrap_err()
            .message
            .contains("memory limit")
    );
    assert!(
        call_with(&mut vm, src, "concat", &[Value::Int(100)])
            .unwrap_err()
            .message
            .contains("memory limit")
    );
    assert!(
        call_with(&mut vm, src, "arrays", &[Value::Int(100)])
            .unwrap_err()
            .message
            .contains("memory limit")
    );
    // The budget is per top-level call: repeated small calls are fine.
    for _ in 0..50 {
        assert_eq!(
            call_with(&mut vm, src, "small", &[Value::Int(20)]),
            Ok(Value::Int(20))
        );
    }
    let mut vm = vm_with(None, None);
    assert_eq!(
        call_with(&mut vm, src, "small", &[Value::Int(1000)]),
        Ok(Value::Int(1000))
    );
}

// 4. Linear-time builtins are charged proportionally.
#[test]
fn linear_builtins_are_charged_to_the_instruction_budget() {
    let src = "
fn find(s: str) -> bool { return s.contains(\"zz\") }
fn starts(s: str) -> bool { return s.starts_with(\"x\") and s.ends_with(\"x\") }
fn count(s: str) -> int { return s.len() }
fn upper(s: str) -> int { return s.to_upper().len() }
fn same(s: str) -> bool { return s == s + \"\" }
fn eq(a: str, b: str) -> bool { return a == b or a != b }
fn parse(s: str) -> int { return int(s) }
fn front(a: [int]) { a.insert(0, 1)\n a.remove(0) }
fn has(a: [int]) -> bool { return a.contains(-1) }
fn wipe(a: [int]) { a.clear() }
";
    let big = Value::str(&"x".repeat(8 << 20));
    let digits = Value::str(&"1".repeat(1 << 20));
    let arr = || Value::array((0..1_000_000).map(Value::Int).collect());
    let cases: Vec<(&str, Value)> = vec![
        ("find", big.clone()),
        ("starts", big.clone()),
        ("count", big.clone()),
        ("upper", big.clone()),
        ("same", big.clone()),
        ("parse", digits),
        ("front", arr()),
        ("has", arr()),
        ("wipe", arr()),
    ];
    for (f, arg) in cases {
        let mut vm = vm_with(Some(5_000), None);
        let e = call_with(&mut vm, src, f, &[arg]).unwrap_err();
        assert!(
            e.message.starts_with("instruction budget exceeded"),
            "{f}: {}",
            e.message
        );
    }
    let other = Value::str(&"x".repeat(8 << 20));
    let mut vm = vm_with(Some(5_000), None);
    let e = call_with(&mut vm, src, "eq", &[big.clone(), other]).unwrap_err();
    assert!(
        e.message.starts_with("instruction budget exceeded"),
        "eq: {}",
        e.message
    );
    // Small inputs still run with the same budget.
    let mut vm = vm_with(Some(5_000), None);
    assert_eq!(
        call_with(&mut vm, src, "find", &[Value::str("azzb")]),
        Ok(Value::Bool(true))
    );
    assert_eq!(
        call_with(&mut vm, src, "count", &[Value::str("héllo")]),
        Ok(Value::Int(5))
    );
}

// 5. Global initializers share one budget.
#[test]
fn global_initializers_share_one_budget() {
    let src = "
fn spin(n: int) -> int { var s = 0\n for i in 0..n { s += i }\n return s }
var a = spin(400)
var b = spin(400)
var c = spin(400)
var d = spin(400)
";
    let module = compile_ok(src);
    let mut world = World::new();
    // Each initializer alone fits in the budget...
    let mut vm = vm_with(Some(2_000), None);
    let mut single = Instance::new(
        compile_ok(
            "fn spin(n: int) -> int { var s = 0\n for i in 0..n { s += i }\n return s }\nvar a = spin(400)",
        ),
        SELF,
    );
    single.init_globals(&mut vm, &mut world).unwrap();
    // ...but together they exceed it.
    let mut inst = Instance::new(module.clone(), SELF);
    let e = inst.init_globals(&mut vm, &mut world).unwrap_err();
    assert!(
        e.message
            .starts_with("instruction budget exceeded (2000 instructions)"),
        "{}",
        e.message
    );
    // Same for hot reload.
    let mut vm_big = vm_with(None, None);
    let mut base = Instance::new(compile_ok("var z = 1"), SELF);
    base.init_globals(&mut vm_big, &mut world).unwrap();
    let e = base.migrate(module, &mut vm, &mut world).unwrap_err();
    assert!(
        e.message.starts_with("instruction budget exceeded"),
        "{}",
        e.message
    );
}

// 6. Diagnostics and inputs are bounded.
#[test]
fn diagnostics_are_bounded_for_huge_malformed_input() {
    let junk = "@".repeat(1_000_000);
    let (_, diags) = tokenize(&junk);
    assert!(diags.len() <= MAX_DIAGNOSTICS + 1, "{}", diags.len());
    let (_, diags) = parse(&")\n".repeat(500_000));
    assert!(diags.len() <= MAX_DIAGNOSTICS + 2, "{}", diags.len());
    let check_errors: String = (0..20_000)
        .map(|i| format!("fn f{i}() {{ x{i} = 1 }}\n"))
        .collect();
    assert_eq!(compile_errs(&check_errors).len(), MAX_DIAGNOSTICS);

    // A single 5 MB line with many errors renders to a bounded size.
    let line = format!("fn f() {{ {} }}", "@ ".repeat(2_500_000));
    let diags = compile_errs(&line);
    assert_eq!(diags.len(), MAX_DIAGNOSTICS);
    let rendered = render_all(&diags, &line, "big.spark");
    assert!(
        rendered.len() < MAX_DIAGNOSTICS * 1024,
        "{}",
        rendered.len()
    );

    // Oversized sources are rejected up front with one diagnostic.
    let huge = " ".repeat(MAX_SOURCE_LEN + 1);
    let diags = compile_errs(&huge);
    assert_eq!(diags.len(), 1);
    assert!(diags[0].message.starts_with("source file is too large"));
}

// 13. Plain component assignment evaluates the value first.
#[test]
fn component_assignment_evaluates_the_value_before_reading_the_container() {
    let src = "
var v = vec3(1, 2, 3)
var arr = [vec3(1, 2, 3)]
fn reset_v() -> float { v = vec3(9, 9, 9)\n return 1.0 }
fn reset_arr() -> float { arr[0] = vec3(7, 7, 7)\n return 2.0 }
fn move_self() -> float { self.position = vec3(5, 5, 5)\n return 3.0 }
fn global_case() -> vec3 { v.x = reset_v()\n return v }
fn array_case() -> vec3 { arr[0].y = reset_arr()\n return arr[0] }
fn property_case() { self.position.x = move_self() }
fn compound_case() -> vec3 { v = vec3(1, 2, 3)\n v.x += reset_v()\n return v }
";
    let mut h = Harness::new(src);
    assert_eq!(
        h.call_ok("global_case", &[]),
        Value::Vec3(Vec3::new(1.0, 9.0, 9.0))
    );
    assert_eq!(
        h.call_ok("array_case", &[]),
        Value::Vec3(Vec3::new(7.0, 2.0, 7.0))
    );
    h.call_ok("property_case", &[]);
    assert_eq!(h.world.positions[&SELF], Vec3::new(3.0, 5.0, 5.0));
    // A compound assignment to a component evaluates a right-hand side with
    // side effects first too, so the reset of the other components
    // survives: 9 + 1 = 10.
    assert_eq!(
        h.call_ok("compound_case", &[]),
        Value::Vec3(Vec3::new(10.0, 9.0, 9.0))
    );
}

// Nits.
#[test]
fn returning_a_unit_call_from_a_unit_function_is_allowed() {
    let src = "var n = 0\nfn g() { n += 1 }\nfn h() { return g() }\nfn k() { if n > 100 { return g() }\n n += 10 }";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("h", &[]), Value::Unit);
    assert_eq!(h.global("n"), Value::Int(1));
    h.call_ok("k", &[]);
    assert_eq!(h.global("n"), Value::Int(11));
    // Returning a non-unit value from a unit function is still an error.
    assert_error(
        "fn g() -> int { return 1 }\nfn h() {\n    return g()\n}",
        "mismatched types: expected `unit`, found `int`",
        3,
        12,
    );
}

#[test]
fn host_arguments_are_checked_deeply() {
    let mut h =
        Harness::new("fn sum(a: [int]) -> int { var s = 0\n for x in a { s += x }\n return s }");
    let bad = Value::array(vec![Value::Int(1), Value::str("two")]);
    let e = h.call("sum", &[bad]).unwrap_err();
    assert_eq!(
        e.message,
        "argument 1 of `sum` must be `[int]`, but a `array` was passed"
    );
    let good = Value::array(vec![Value::Int(1), Value::Int(2)]);
    assert_eq!(h.call_ok("sum", &[good]), Value::Int(3));
}
