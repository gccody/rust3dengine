//! Conditions of `if`, `while` and `match`: fused compare-and-branch
//! instructions, `and`/`or`/`not` compiled to control flow, and the fallback
//! for functions too long for 16-bit jump targets. Every form must agree with
//! the value of the same comparison computed as a `bool`, NaN included.

mod common;

use common::*;
use spark::Value;

const OPS: [(&str, &str); 6] = [
    ("lt", "<"),
    ("le", "<="),
    ("gt", ">"),
    ("ge", ">="),
    ("eq", "=="),
    ("ne", "!="),
];

/// One function per (operator, form); `ty` is `int` or `float`, `k` a
/// literal of that type.
fn condition_forms(ty: &str, k: &str) -> String {
    let mut src = String::new();
    for (name, op) in OPS {
        src.push_str(&format!(
            "
fn val_{name}(a: {ty}, b: {ty}) -> bool {{ let c = a {op} b
 return c }}
fn if_{name}(a: {ty}, b: {ty}) -> bool {{ if a {op} b {{ return true }}
 return false }}
fn not_{name}(a: {ty}, b: {ty}) -> bool {{ if not (a {op} b) {{ return false }}
 return true }}
fn while_{name}(a: {ty}, b: {ty}) -> bool {{ var n = 0
 while a {op} b {{ n += 1
 break }}
 return n == 1 }}
fn kval_{name}(a: {ty}) -> bool {{ let c = a {op} {k}
 return c }}
fn kif_{name}(a: {ty}) -> bool {{ if a {op} {k} {{ return true }}
 return false }}
fn kwhile_{name}(a: {ty}) -> bool {{ var n = 0
 while a {op} {k} {{ n += 1
 break }}
 return n == 1 }}
fn kleft_{name}(a: {ty}) -> bool {{ if {k} {op} a {{ return true }}
 return false }}
fn kleftval_{name}(a: {ty}) -> bool {{ let c = {k} {op} a
 return c }}
"
        ));
    }
    src
}

fn check_forms(h: &mut Harness, values: &[Value], k: &str) {
    for (name, op) in OPS {
        for a in values {
            for b in values {
                let args = [a.clone(), b.clone()];
                let expected = h.call_ok(&format!("val_{name}"), &args);
                for form in ["if", "not", "while"] {
                    assert_eq!(
                        h.call_ok(&format!("{form}_{name}"), &args),
                        expected,
                        "{form}: {a:?} {op} {b:?}"
                    );
                }
            }
            let expected = h.call_ok(&format!("kval_{name}"), std::slice::from_ref(a));
            for form in ["kif", "kwhile"] {
                assert_eq!(
                    h.call_ok(&format!("{form}_{name}"), std::slice::from_ref(a)),
                    expected,
                    "{form}: {a:?} {op} {k}"
                );
            }
            assert_eq!(
                h.call_ok(&format!("kleft_{name}"), std::slice::from_ref(a)),
                h.call_ok(&format!("kleftval_{name}"), std::slice::from_ref(a)),
                "{k} {op} {a:?}"
            );
        }
    }
}

#[test]
fn float_conditions_agree_with_comparison_values_including_nan() {
    let values: Vec<Value> = [-1.0, 1.5, 2.0, f64::NAN, f64::INFINITY, -0.0, 0.0]
        .into_iter()
        .map(Value::Float)
        .collect();
    let mut h = Harness::new(&condition_forms("float", "1.5"));
    check_forms(&mut h, &values, "1.5");
    // NaN is unordered: none of `<`, `<=`, `>`, `>=`, `==` holds and `!=`
    // does, in every form.
    let nan = [Value::Float(f64::NAN), Value::Float(1.0)];
    for (name, _) in OPS {
        let want = Value::Bool(name == "ne");
        for form in ["if", "not", "while"] {
            assert_eq!(
                h.call_ok(&format!("{form}_{name}"), &nan),
                want,
                "{form}_{name}"
            );
        }
    }
}

#[test]
fn int_conditions_agree_with_comparison_values() {
    let values: Vec<Value> = [i64::MIN, -40000, -1, 0, 1, 2, 40000, i64::MAX]
        .into_iter()
        .map(Value::Int)
        .collect();
    // A small literal becomes an immediate operand; a large one does not.
    for k in ["1", "40000", "-32768"] {
        let mut h = Harness::new(&condition_forms("int", k));
        check_forms(&mut h, &values, k);
    }
}

#[test]
fn logical_conditions_short_circuit_in_order() {
    let src = "
var log = \"\"
fn t(s: str, v: bool) -> bool { log = log + s
 return v }
fn run(case: int) -> str {
    log = \"\"
    var taken = false
    match case {
        0 => { if t(\"a\", false) and t(\"b\", true) { taken = true } }
        1 => { if t(\"a\", true) and t(\"b\", false) { taken = true } }
        2 => { if t(\"a\", true) or t(\"b\", false) { taken = true } }
        3 => { if t(\"a\", false) or t(\"b\", true) { taken = true } }
        4 => { if not (t(\"a\", true) and t(\"b\", true)) { taken = true } }
        5 => { if not t(\"a\", false) or t(\"b\", true) { taken = true } }
        6 => { if (t(\"a\", false) or t(\"b\", true)) and (t(\"c\", true) or t(\"d\", true)) { taken = true } }
        7 => { if t(\"a\", true) and (t(\"b\", false) or not t(\"c\", false)) { taken = true } }
        8 => { if t(\"a\", false) { taken = false } else if t(\"b\", true) and t(\"c\", true) { taken = true } }
        9 => {
            var n = 0
            while n < 3 and t(\"w\", true) { n += 1 }
            taken = n == 3
        }
        10 => {
            var n = 0
            while not (n >= 2 or t(\"x\", false)) { n += 1 }
            taken = n == 2
        }
        _ => { }
    }
    if taken { return log + \"!\" }
    return log
}
";
    let mut h = Harness::new(src);
    let expected = [
        "a", "ab", "a!", "ab!", "ab", "a!", "abc!", "abc!", "abc!", "www!", "xx!",
    ];
    for (case, want) in expected.iter().enumerate() {
        let got = h.call_ok("run", &[Value::Int(case as i64)]);
        assert_eq!(got, Value::Str((*want).into()), "case {case}");
    }
}

#[test]
fn constant_conditions_and_empty_loops() {
    assert_eq!(
        run_body(
            "int",
            "var n = 0\nwhile true { n += 1\n if n == 5 { break } }\nreturn n"
        ),
        Value::Int(5)
    );
    assert_eq!(
        run_body("int", "var n = 0\nwhile false { n += 1 }\nreturn n"),
        Value::Int(0)
    );
    assert_eq!(
        run_body(
            "int",
            "if true and false { return 1 } else if false or true { return 2 }\nreturn 3"
        ),
        Value::Int(2)
    );
    // `continue` in a bottom-tested loop re-tests the condition.
    assert_eq!(
        run_body(
            "int",
            "var i = 0\nvar odd = 0\nwhile i < 10 { i += 1\n if i % 2 == 0 { continue }\n odd += 1 }\nreturn odd"
        ),
        Value::Int(5)
    );
}

#[test]
fn int_match_arms_select_the_right_arm() {
    let src = "
fn pick(x: int) -> int {
    match x {
        -32768 => return 1
        0 | 7 => return 2
        32767 => return 3
        40000 => return 4
        _ => return 5
    }
}
";
    let mut h = Harness::new(src);
    for (x, want) in [
        (-32768, 1),
        (0, 2),
        (7, 2),
        (32767, 3),
        (40000, 4),
        (8, 5),
        (i64::MIN, 5),
    ] {
        assert_eq!(h.call_ok("pick", &[Value::Int(x)]), Value::Int(want), "{x}");
    }
}

#[test]
fn functions_too_long_for_fused_jumps_still_branch_correctly() {
    // The `if` body alone is longer than a 16-bit jump target can span, so
    // the function is compiled without fused compare-and-branch.
    let body = "y += 1\n".repeat(70_000);
    let src = format!(
        "fn f(x: int) -> int {{
    var y = 0
    if x < 1 {{
{body}    }}
    var n = 0
    while n < 3 and x != 5 {{ n += 1 }}
    return y + n
}}"
    );
    let module = compile_ok(&src);
    assert!(module.instruction_count() > 70_000);
    assert!(!module.disassemble().contains("JumpUnless"));
    let mut h = Harness::new(&src);
    assert_eq!(h.call_ok("f", &[Value::Int(0)]), Value::Int(70_003));
    assert_eq!(h.call_ok("f", &[Value::Int(1)]), Value::Int(3));
    assert_eq!(h.call_ok("f", &[Value::Int(5)]), Value::Int(0));
}

#[test]
fn conditions_compile_to_fused_branches() {
    let m = compile_ok(
        "fn f(i: int, x: float, y: float) -> int {
    var n = 0
    if i < 3 { n += 1 }
    if x > 4.0 and not (x == y) { n += 2 }
    while y < x { n += 1
 break }
    return n
}",
    );
    let asm = m.disassemble();
    for op in [
        "JumpUnlessLtIntImm",
        "JumpUnlessGtFloatK",
        "JumpUnlessNeFloat",
        "JumpIfLtFloat",
    ] {
        assert!(asm.contains(op), "missing {op} in\n{asm}");
    }
    // Opcodes are listed after two spaces; `  LtIntImm` is not the tail of
    // `JumpUnlessLtIntImm`.
    for op in [
        "JumpIfFalse",
        "JumpIfTrue",
        "  LtIntImm",
        "  GtFloatK",
        "  EqFloat",
    ] {
        assert!(!asm.contains(op), "unexpected {op} in\n{asm}");
    }
}
