//! Format strings, `const`, `for ... step k` and two-variable `for` loops.

mod common;

use common::*;
use spark::Value;

#[test]
fn format_strings() {
    assert_eq!(
        eval_str("f\"hp {3} / {1.5} {true} {vec2(1, 2)} {\"s\"} {{braces}}\""),
        "hp 3 / 1.5 true vec2(1.0, 2.0) s {braces}"
    );
    assert_eq!(
        eval_str("f\"{3.14159:.2} {2:.1} {vec3(1, 0.5, 0.25):.1} {1.0:.0}\""),
        "3.14 2.0 vec3(1.0, 0.5, 0.2) 1"
    );
    let v = run_body(
        "str",
        "let name = \"bob\"\n let xs = [1, 2]\n return f\"{name.to_upper()}: {xs} {xs.len() * 10} {f\"<{name}>\"}\"",
    );
    assert_eq!(v, Value::str("BOB: [1, 2] 20 <bob>"));
    assert_eq!(eval_str("f\"\""), "");
    assert_eq!(eval_str("f\"plain\""), "plain");
}

#[test]
fn constant_format_strings_fold() {
    let m = compile_ok("const N = 3\nfn f() -> str { return f\"n={N} {N * 2:.1}\" }");
    let asm = m.disassemble();
    assert!(asm.contains("const 0: n=3 6.0"), "{asm}");
    assert!(!asm.contains("ConcatN"), "{asm}");
}

#[test]
fn format_string_errors() {
    assert_error(
        "fn g() { }\nfn f() {\n let s = f\"{g()}\"\n}",
        "cannot format a value of type `unit`",
        3,
        13,
    );
    assert_error(
        "fn f() {\n let s = f\"{\"a\":.2}\"\n}",
        "a precision can only be applied to numbers and vectors, not `str`",
        2,
        13,
    );
    assert_error(
        "fn f() {\n let s = f\"{nope}\"\n}",
        "unknown variable `nope`",
        2,
        13,
    );
}

#[test]
fn constants() {
    let src = "const W = 8\nconst H: float = 2\nconst NAME = \"grid\" + str(W)\nconst UP = vec3.up() * H\n\
               fn f() -> str { return f\"{W * W} {H} {NAME} {UP}\" }";
    let mut h = Harness::new(src);
    assert_eq!(
        h.call_ok("f", &[]),
        Value::str("64 2.0 grid8 vec3(0.0, 2.0, 0.0)")
    );
    // Constants have no global slot.
    assert!(h.inst.get_global("W").is_none());
}

#[test]
fn constant_errors() {
    assert_error(
        "var x = 1\nconst A = x",
        "`x` is a variable and cannot be used in a constant",
        2,
        11,
    );
    assert_error(
        "const A = math.random()",
        "`math.random` cannot be called in a constant",
        1,
        11,
    );
    assert_error("const A = self", "constants cannot use `self`", 1, 11);
    assert_error(
        "const A = 1\nfn f() { A = 2 }",
        "cannot assign to constant `A`",
        2,
        10,
    );
    assert_error("const A = 1\nconst A = 2", "duplicate constant `A`", 2, 7);
    assert_error(
        "const A = 1\nvar A = 2",
        "global variable `A` conflicts with a constant of the same name",
        2,
        5,
    );
    assert_error(
        "fn f() -> int { return 1 }\nconst A = f()",
        "`f` cannot be called in a constant",
        2,
        11,
    );
    assert_error(
        "const A: int = 1.5",
        "mismatched types: expected `int`, found `float`",
        1,
        16,
    );
}

#[test]
fn stepped_ranges() {
    let v = run_body(
        "str",
        "var s = \"\"\n for i in 0..10 step 3 { s += str(i) }\n s += \"|\"\n for i in 5..0 step -2 { s += str(i) }\n s += \"|\"\n\
         for i in 0..3 step 1 { s += str(i) }\n s += \"|\"\n for i in 3..3 step 1 { s += \"x\" }\n for i in 0..5 step -1 { s += \"y\" }\n\
         let k = 4\n for i in 0..9 step k { s += str(i) }\n return s",
    );
    assert_eq!(v, Value::str("0369|531|012|048"));
}

#[test]
fn stepped_range_edge_cases() {
    // Overflowing past the end of `int` ends the loop instead of wrapping.
    let v = run_body(
        "int",
        "var n = 0\n for i in 9223372036854775800..9223372036854775807 step 5 { n += 1 }\n return n",
    );
    assert_eq!(v, Value::Int(2));
    let e = run_err("int", "var z = 0\n for i in 0..3 step z { }\n return 0");
    assert_eq!(e.message, "the step of a `for` loop must not be zero");
    assert_error(
        "fn f() {\n for i in 0..3 step 0 { }\n}",
        "the step of a `for` loop must not be zero",
        2,
        21,
    );
    assert_error(
        "fn f() {\n for i in 0..3 step 1.5 { }\n}",
        "mismatched types: expected `int`, found `float`",
        2,
        21,
    );
}

#[test]
fn index_and_element_loops() {
    let v = run_body(
        "str",
        "let xs = [\"a\", \"b\", \"c\"]\n var s = \"\"\n for i, x in xs { s += f\"{i}{x} \" }\n return s",
    );
    assert_eq!(v, Value::str("0a 1b 2c "));
}

#[test]
fn step_is_still_a_valid_name() {
    let v = run_body(
        "int",
        "let step = 2\n var n = 0\n for i in 0..step { n += 1 }\n for i in 0..6 step step { n += 10 }\n return n",
    );
    assert_eq!(v, Value::Int(32));
}
