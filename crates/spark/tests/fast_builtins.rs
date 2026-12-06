//! Builtins with dedicated instructions: `arr.push(x)` as a statement
//! (`ArrayPush`), one-argument builtins reading their argument in place
//! (`CallBuiltin1`), two-argument math and vector builtins reading both in
//! place (`CallBuiltin2`), and the plain-data builtins the interpreter
//! evaluates inline. They must behave exactly like the generic
//! `CallBuiltin` path: same results, same copy semantics, same limits and
//! errors.

mod common;

use common::*;
use spark::Value;

#[test]
fn push_statements_use_the_dedicated_instruction() {
    let asm = compile_ok(
        "fn f(n: int) -> int {
    var a: [int] = []
    for i in 0..n { a.push(i * 2) }
    return a.len()
}",
    )
    .disassemble();
    assert!(asm.contains("ArrayPush"), "{asm}");
    assert!(asm.contains("CallBuiltin1"), "{asm}");
    assert!(!asm.contains("CallBuiltin {"), "{asm}");
    assert_eq!(
        run_body(
            "int",
            "var a: [int] = []\nfor i in 0..5 { a.push(i * 2) }\nreturn a[4] * 100 + a.len()"
        ),
        Value::Int(805)
    );
}

#[test]
fn pushed_values_are_copies() {
    // A struct pushed from a local is copied: later changes to the local
    // (or to the element) do not show through the other one. A temporary
    // is moved in.
    let src = "struct P { x: float }
fn f() -> str {
    var p = P { x: 1.0 }
    var a: [P] = []
    a.push(p)
    p.x = 5.0
    a.push(P { x: float(a.len()) })
    a[0].x += 0.5
    var s = \"hi\"
    var names: [str] = []
    names.push(s)
    s = s + \"!\"
    return str(p.x) + \" \" + str(a[0].x) + \" \" + str(a[1].x) + \" \" + names[0] + \" \" + s
}";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("f", &[]), Value::str("5.0 1.5 1.0 hi hi!"));
}

#[test]
fn push_reads_the_array_before_an_item_with_effects() {
    // The receiver is evaluated before the argument (spec §7.1). Here the
    // argument calls a function that replaces the global array, so the item
    // goes into the array the receiver named, not the new one.
    let src = "var g: [int] = [1]
var old: [int] = []
fn swap() -> int { old = g
 g = [100]
 return 7 }
fn f() -> str {
    var a = [10]
    a.push(a.len())
    g.push(swap())
    return str(a) + \" \" + str(g) + \" \" + str(old)
}";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("f", &[]), Value::str("[10, 1] [100] [1, 7]"));
}

#[test]
fn push_is_charged_against_the_allocation_budget() {
    let src = "fn f() -> int { var a: [int] = []
 for i in 0..100000 { a.push(i) }
 return a.len() }";
    let mut h = Harness::new(src);
    h.vm.config_mut().max_allocation_bytes = Some(4096);
    let e = h.call("f", &[]).unwrap_err();
    assert!(e.message.contains("memory limit exceeded"), "{}", e.message);
}

#[test]
fn one_argument_builtins_match_their_definitions() {
    approx(eval_float("math.sqrt(16.0)"), 4.0);
    assert!(eval_float("math.sqrt(-1.0)").is_nan());
    assert_eq!(eval_int("[1, 2, 3].len()"), 3);
    assert_eq!(eval_int("\"héllo\".len()"), 5);
    approx(eval_float("math.abs(-2.5)"), 2.5);
    assert_eq!(
        run_body(
            "float",
            "var x = 9.0\nx = math.sqrt(x)\nlet a = [x, x]\nreturn x + float(a.len())"
        ),
        Value::Float(5.0)
    );
    // An argument that is not a plain local is evaluated into a temporary.
    assert_eq!(
        run_body(
            "int",
            "let a = [[1, 2], [3]]\nreturn a[0].len() * 10 + a[1].len()"
        ),
        Value::Int(21)
    );
}

#[test]
fn two_argument_math_builtins_read_their_arguments_in_place() {
    let asm = compile_ok(
        "fn f(a: float, b: float, v: vec3) -> float {
    return math.min(a, b) + math.max(a, 2.0) + v.dot(vec3(1.0, 0.0, 0.0)) + math.atan2(a, b)
}",
    )
    .disassemble();
    assert_eq!(asm.matches("CallBuiltin2").count(), 4, "{asm}");
    approx(eval_float("math.min(2.5, -1.0) + math.max(2.5, -1.0)"), 1.5);
    assert_eq!(eval_int("math.min(3, -7) * 10 + math.max(3, -7)"), -67);
    approx(
        eval_float("math.pow(2.0, 10.0) + math.atan2(0.0, 1.0)"),
        1024.0,
    );
    approx(
        eval_float("vec3(1.0, 2.0, 3.0).dot(vec3(4.0, 5.0, 6.0))"),
        32.0,
    );
    approx(eval_float("vec2(3.0, 4.0).distance(vec2(0.0, 0.0))"), 5.0);
    approx_v3(
        eval_vec3("vec3(1.0, 0.0, 0.0).cross(vec3(0.0, 1.0, 0.0))"),
        glam::Vec3::Z,
    );
    // NaN propagation follows f64::min/max: the other operand wins.
    approx(eval_float("math.min(0.0 / 0.0, 1.0)"), 1.0);
    // The first argument is read before a second one that runs code.
    let src = "var g = 1.0
fn bump() -> float { g = 10.0
 return 5.0 }
fn f() -> float { return math.max(g, bump()) * 100.0 + g }";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("f", &[]), Value::Float(510.0));
    let src = "fn bump(a: [float]) -> float { a[0] = 10.0
 return 5.0 }
fn f() -> float { var x = [1.0]
 var y = x[0]
 return math.max(y, bump(x)) }";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("f", &[]), Value::Float(5.0));
}

#[test]
fn constant_operands_of_products_and_quotients_are_pooled() {
    let asm = compile_ok(
        "fn f(i: int, v: vec3, w: vec2) -> vec3 {
    let a = i * 7919 % 1000003 + i / -3 + 3 * i
    return v * 0.5 + v / 4.0 + 2.0 * v + vec3(float(a), 0.0, 0.0) + vec3((w * 3.0 / 2.0).x, 0.0, 0.0)
}",
    )
    .disassemble();
    for op in [
        "MulIntK",
        "RemIntK",
        "DivIntK",
        "MulVec3FloatK",
        "DivVec3FloatK",
        "MulVec2FloatK",
        "DivVec2FloatK",
    ] {
        assert!(asm.contains(op), "missing {op} in\n{asm}");
    }
    assert!(!asm.contains("LoadInt"), "{asm}");
    assert_eq!(
        eval_int("17 * 7919 % 1000003 + 17 / -3 + 3 * 17 + -17 % 5 + -17 / 4"),
        134_623 - 5 + 51 - 2 - 4
    );
    approx_v3(
        eval_vec3("vec3(1.0, 2.0, 4.0) * 0.5 + 2.0 * vec3(1.0, 0.0, 0.0) / 4.0"),
        glam::Vec3::new(1.0, 1.0, 2.0),
    );
    // Division by a constant zero is still an error.
    let e = run_err("int", "let n = 5\nreturn n / 0");
    assert!(e.message.contains("division by zero"), "{}", e.message);
    let e = run_err("int", "let n = 5\nreturn n % 0");
    assert!(e.message.contains("remainder by zero"), "{}", e.message);
}

#[test]
fn plain_builtins_are_evaluated_inline() {
    approx(
        eval_float("math.sin(0.5) * math.sin(0.5) + math.cos(0.5) * math.cos(0.5)"),
        1.0,
    );
    assert_eq!(
        eval_int("int(-2.7) * 100 + int(true) * 10 + int(2.9)"),
        -188
    );
    assert!(eval_bool("int(1.0e300) == 9223372036854775807"));
    approx(
        eval_float("math.floor(-1.5) + math.ceil(-1.5) + math.round(2.5)"),
        0.0,
    );
    approx(
        eval_float("math.sign(-3.0) + math.sign(0.0) + float(math.sign(-4))"),
        -2.0,
    );
    approx(
        eval_float("math.clamp(5.0, 0.0, 1.0) + math.lerp(0.0, 10.0, 0.25)"),
        3.5,
    );
    assert_eq!(eval_int("math.clamp(-5, 0, 3) + math.abs(-4)"), 4);
    approx(
        eval_float("vec3(3.0, 0.0, 4.0).length() + vec2(3.0, 4.0).length_squared()"),
        30.0,
    );
    approx_v3(
        eval_vec3("vec3(0.0, 0.0, 0.0).normalized()"),
        glam::Vec3::ZERO,
    );
    approx(eval_float("math.degrees(math.radians(90.0))"), 90.0);
    approx(eval_float("quat(0.0, 0.0, 0.0, 2.0).normalized().w"), 1.0);
    approx(eval_float("quat(0.0, 0.0, 0.0, 2.0).inverse().w"), 0.5);
}
