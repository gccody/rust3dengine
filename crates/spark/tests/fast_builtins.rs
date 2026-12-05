//! Builtins with dedicated instructions: `arr.push(x)` as a statement
//! (`ArrayPush`) and one-argument builtins reading their argument in place
//! (`CallBuiltin1`, with inline fast paths for `len` and `math.sqrt`). They
//! must behave exactly like the generic `CallBuiltin` path: same results,
//! same copy semantics, same limits and errors.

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
