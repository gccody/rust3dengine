//! VM semantics: every operator, type, builtin and control-flow construct.

mod common;

use common::*;
use glam::{Quat, Vec2, Vec3};
use spark::Value;
use std::f64::consts::PI;

// ---------------------------------------------------------------------------
// Integers
// ---------------------------------------------------------------------------

#[test]
fn int_arithmetic() {
    assert_eq!(eval_int("1 + 2 * 3"), 7);
    assert_eq!(eval_int("(1 + 2) * 3"), 9);
    assert_eq!(eval_int("10 - 4 - 3"), 3);
    assert_eq!(eval_int("7 / 2"), 3);
    assert_eq!(eval_int("-7 / 2"), -3);
    assert_eq!(eval_int("7 % 3"), 1);
    assert_eq!(eval_int("-7 % 3"), -1);
    assert_eq!(eval_int("2 * -3"), -6);
    assert_eq!(eval_int("1 - -1"), 2);
    assert_eq!(eval_int("0x10 + 0b11 + 1_000"), 1019);
}

#[test]
fn bitwise_operators() {
    assert_eq!(eval_int("12 & 10"), 8);
    assert_eq!(eval_int("12 | 3"), 15);
    assert_eq!(eval_int("12 ^ 10"), 6);
    assert_eq!(eval_int("1 << 62"), 1 << 62);
    assert_eq!(eval_int("1 << 63"), i64::MIN);
    assert_eq!(eval_int("-16 >> 2"), -4);
    assert_eq!(eval_int("-1 & 255"), 255);
    // Precedence as in Rust: shifts > & > ^ > | > comparisons, and
    // arithmetic binds tighter than all of them.
    // 1 | (6 ^ (3 & (5 << 1))) == 5; left to right it would be 8.
    assert_eq!(eval_int("1 | 6 ^ 3 & 5 << 1"), 5);
    assert_eq!(eval_int("1 << 2 + 1"), 8);
    assert!(eval_bool("6 & 4 == 4"));
    assert!(eval_bool("not (5 & 2 != 0) and 5 | 2 == 7"));
    // Not constant-folded: the same results at run time.
    assert_eq!(
        run_body(
            "int",
            "var flags = 0\nlet a = 3\nflags |= 1 << a\nflags |= 1\nflags &= 15\nflags ^= 2\nflags <<= 2\nflags >>= 1\nreturn flags"
        ),
        Value::Int(((((1 << 3) | 1) & 15) ^ 2) << 2 >> 1)
    );
    // Shift counts outside 0..=63 are runtime errors, never folded away.
    for body in [
        "let n = 64\nreturn 1 << n",
        "let n = -1\nreturn 1 >> n",
        "return 1 << 64",
    ] {
        let e = run_err("int", body);
        assert!(
            e.message.contains("shift count") && e.message.contains("out of range"),
            "{body}: {}",
            e.message
        );
    }
    // Only `int`s; booleans get a hint towards `and`/`or`.
    let d = assert_error(
        "fn f() -> bool { return true & false }",
        "operator `&` cannot be applied to types `bool` and `bool`",
        1,
        25,
    );
    assert!(d.notes.iter().any(|n| n.contains("use `and` for booleans")));
    let d = assert_error(
        "fn f() -> float { return 1.5 | 2.0 }",
        "operator `|` cannot be applied to types `float` and `float`",
        1,
        26,
    );
    assert!(d.notes.iter().any(|n| n.contains("`int`s only")));
    // `|` still separates match alternatives.
    assert_eq!(
        run_body(
            "int",
            "var r = 0\nmatch 2 | 1 {\n 1 | 3 => r = 1\n _ => r = 2\n}\nreturn r"
        ),
        Value::Int(1)
    );
}

#[test]
fn int_overflow_wraps() {
    assert_eq!(eval_int("9223372036854775807 + 1"), i64::MIN);
    assert_eq!(eval_int("-9223372036854775808"), i64::MIN);
    assert_eq!(eval_int("-9223372036854775808 - 1"), i64::MAX);
    assert_eq!(eval_int("-9223372036854775808 / -1"), i64::MIN);
    assert_eq!(eval_int("-9223372036854775808 % -1"), 0);
    assert_eq!(
        run_body("int", "var x = 9223372036854775807\nx *= 2\nreturn x"),
        Value::Int(-2)
    );
    assert_eq!(
        run_body("int", "let m = -9223372036854775808\nreturn -m"),
        Value::Int(i64::MIN)
    );
}

#[test]
fn int_division_by_zero_is_a_runtime_error() {
    let e = run_err("int", "let z = 0\nreturn 10 / z");
    assert_eq!(e.message, "integer division by zero");
    assert_eq!((e.line(), e.col()), (3, 8));
    let e = run_err("int", "let z = 0\nreturn 10 % z");
    assert_eq!(e.message, "integer remainder by zero");
    let e = run_err("int", "var x = 5\nx /= 0\nreturn x");
    assert_eq!(e.message, "integer division by zero");
    assert_eq!(e.line(), 3);
}

// ---------------------------------------------------------------------------
// Floats and widening
// ---------------------------------------------------------------------------

#[test]
fn float_arithmetic_and_widening() {
    approx(eval_float("1.5 + 2.25"), 3.75);
    approx(eval_float("7 / 2.0"), 3.5);
    approx(eval_float("1 + 2.5"), 3.5);
    approx(eval_float("2.5 * 2"), 5.0);
    approx(eval_float("5.5 % 2.0"), 1.5);
    approx(eval_float("-(1.5)"), -1.5);
    approx(eval_float(".5 + 1."), 1.5);
    approx(eval_float("1e3 + 2.5e-1"), 1000.25);
    // Int expression widened only after integer division.
    approx(eval_float("7 / 2"), 3.0);
    approx(
        run_body("float", "let i = 3\nreturn i * 0.5")
            .as_float()
            .unwrap(),
        1.5,
    );
    approx(
        run_body("float", "let x: float = 4\nreturn x")
            .as_float()
            .unwrap(),
        4.0,
    );
    approx(
        run_body("float", "var x = 1.0\nx += 2\nreturn x")
            .as_float()
            .unwrap(),
        3.0,
    );
}

#[test]
fn float_division_by_zero_follows_ieee() {
    assert_eq!(eval_float("1.0 / 0.0"), f64::INFINITY);
    assert_eq!(eval_float("-1.0 / 0.0"), f64::NEG_INFINITY);
    assert!(eval_float("0.0 / 0.0").is_nan());
    assert!(!eval_bool("0.0 / 0.0 == 0.0 / 0.0"));
    assert!(eval_bool("0.0 / 0.0 != 0.0 / 0.0"));
}

#[test]
fn comparisons() {
    assert!(eval_bool("1 < 2"));
    assert!(!eval_bool("2 < 2"));
    assert!(eval_bool("2 <= 2"));
    assert!(eval_bool("3 > 2"));
    assert!(eval_bool("3 >= 3"));
    assert!(!eval_bool("1 >= 3"));
    assert!(eval_bool("1 == 1"));
    assert!(eval_bool("1 != 2"));
    assert!(eval_bool("1.5 < 2"));
    assert!(eval_bool("2 > 1.5"));
    assert!(eval_bool("1 == 1.0"));
    assert!(eval_bool("2.0 >= 2"));
    assert!(eval_bool("-0.0 == 0.0"));
    assert!(eval_bool("true == true"));
    assert!(eval_bool("true != false"));
    assert!(eval_bool("\"abc\" == \"abc\""));
    assert!(eval_bool("\"abc\" != \"abd\""));
    assert!(eval_bool("vec3(1, 2, 3) == vec3(1, 2, 3)"));
    assert!(eval_bool("vec2(1, 2) != vec2(2, 1)"));
    assert!(eval_bool("quat.identity() == quat(0, 0, 0, 1)"));
    assert!(eval_bool("self == self"));
}

#[test]
fn logic_and_short_circuit() {
    assert!(eval_bool("true and true"));
    assert!(!eval_bool("true and false"));
    assert!(eval_bool("false or true"));
    assert!(!eval_bool("false or false"));
    assert!(eval_bool("not false"));
    assert!(eval_bool("not 1 == 2"));
    assert!(eval_bool("true or false and false"));
    let src = "
var calls = 0
fn touch() -> bool {
    calls += 1
    return true
}
fn test_and() -> bool { return false and touch() }
fn test_or() -> bool { return true or touch() }
fn test_both() -> bool { return touch() and touch() }
";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("test_and", &[]), Value::Bool(false));
    assert_eq!(h.call_ok("test_or", &[]), Value::Bool(true));
    assert_eq!(h.global("calls"), Value::Int(0));
    assert_eq!(h.call_ok("test_both", &[]), Value::Bool(true));
    assert_eq!(h.global("calls"), Value::Int(2));
}

#[test]
fn logic_result_assigned_to_operand_variable() {
    // `x = y and x` must read the old `x`, not the partially computed one.
    let v = run_body("bool", "var x = true\nlet y = true\nx = y and x\nreturn x");
    assert_eq!(v, Value::Bool(true));
    let v = run_body(
        "bool",
        "var x = false\nlet y = false\nx = y or not x\nreturn x",
    );
    assert_eq!(v, Value::Bool(true));
}

// ---------------------------------------------------------------------------
// Strings
// ---------------------------------------------------------------------------

#[test]
fn strings() {
    assert_eq!(eval_str("\"foo\" + \"bar\""), "foobar");
    assert_eq!(eval_int("\"héllo\".len()"), 5);
    assert!(eval_bool("\"spark lang\".contains(\"k l\")"));
    assert!(eval_bool("\"spark\".starts_with(\"sp\")"));
    assert!(eval_bool("\"spark\".ends_with(\"rk\")"));
    assert!(!eval_bool("\"spark\".ends_with(\"x\")"));
    assert_eq!(eval_str("\"MiXed\".to_upper()"), "MIXED");
    assert_eq!(eval_str("\"MiXed\".to_lower()"), "mixed");
    assert_eq!(eval_str("\"tab\\tq\\\"\""), "tab\tq\"");
    assert_eq!(
        run_body(
            "str",
            "var s = \"\"\nfor i in 0..3 { s += str(i) }\nreturn s"
        ),
        Value::str("012")
    );
}

#[test]
fn string_search_slicing_and_splitting() {
    // Indices count characters, not bytes.
    assert_eq!(eval_int("\"héllo wörld\".find(\"wö\")"), 6);
    assert_eq!(eval_int("\"abc\".find(\"\")"), 0);
    assert_eq!(eval_int("\"abc\".find(\"x\")"), -1);
    assert_eq!(eval_str("\"héllo\".substring(1, 4)"), "éll");
    assert_eq!(eval_str("\"abc\".substring(3, 3)"), "");
    assert_eq!(eval_str("\"a-b-c\".replace(\"-\", \"+=\")"), "a+=b+=c");
    assert_eq!(eval_str("\"aaa\".replace(\"aa\", \"b\")"), "ba");
    assert_eq!(
        eval("[str]", "\"a,,b\".split(\",\")"),
        Value::array(vec![Value::str("a"), Value::str(""), Value::str("b")])
    );
    assert_eq!(
        eval("[str]", "\"\".split(\",\")"),
        Value::array(vec![Value::str("")])
    );
    assert_eq!(eval_str("[\"x\", \"y\", \"z\"].join(\", \")"), "x, y, z");
    assert_eq!(
        run_body("str", "let empty: [str] = []\nreturn empty.join(\",\")"),
        Value::str("")
    );
    assert_eq!(eval_str("\"a b c\".split(\" \").join(\"\")"), "abc");
    for (body, msg) in [
        (
            "return \"abc\".substring(2, 1)",
            "substring range 2..1 out of bounds for a string of 3 characters",
        ),
        (
            "return \"abc\".substring(-1, 2)",
            "substring range -1..2 out of bounds",
        ),
        (
            "return \"abc\".substring(0, 4)",
            "substring range 0..4 out of bounds",
        ),
        (
            "return \"abc\".replace(\"\", \"x\")",
            "replace: the text to replace must not be empty",
        ),
        (
            "return str(\"abc\".split(\"\"))",
            "split: the separator must not be empty",
        ),
    ] {
        let e = run_err("str", body);
        assert!(e.message.contains(msg), "{body}: {}", e.message);
    }
    // `join` is only defined on `[str]`.
    assert_error(
        "fn f() -> str { return [1, 2].join(\",\") }",
        "unknown method `join` on type `[int]`",
        1,
        31,
    );
}

#[test]
fn string_builders_respect_the_allocation_budget() {
    let src = "fn grow() -> int {\n var s = \"ab\"\n for i in 0..40 { s = s.replace(\"a\", \"aa\") }\n return s.len()\n}\n\
               fn many() -> int { return \"x,\".replace(\"x\", \"\").split(\",\").len() }";
    let mut h = Harness::new(src);
    h.vm.config_mut().max_allocation_bytes = Some(1 << 20);
    let e = h.call("grow", &[]).unwrap_err();
    assert!(
        e.message.contains("memory limit exceeded") || e.message.contains("string too large"),
        "{}",
        e.message
    );
    assert_eq!(h.call_ok("many", &[]), Value::Int(2));
}

#[test]
fn copy_is_deep_for_arrays_and_maps() {
    let src = "struct Bag { items: [int] }\n\
        fn f() -> str {\n\
         var a = [[1], [2]]\n let b = a.copy()\n a[0].push(9)\n a.push([3])\n\
         var m: {str: Bag} = {\"k\": Bag { items: [1] }}\n let n = m.copy()\n m[\"k\"].items.push(5)\n\
         var shared = a\n shared.push([4])\n\
         return f\"{b} {n[\"k\"].items} {a.len()}\"\n}\n\
        fn budget() -> int {\n var big: [int] = []\n for i in 0..2000 { big.push(i) }\n var copies: [[int]] = []\n for i in 0..100 { copies.push(big.copy()) }\n return copies.len()\n}";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("f", &[]), Value::str("[[1], [2]] [1] 4"));
    h.vm.config_mut().max_allocation_bytes = Some(1 << 20);
    let e = h.call("budget", &[]).unwrap_err();
    assert!(e.message.contains("memory limit exceeded"), "{}", e.message);
}

#[test]
fn conversions() {
    assert_eq!(eval_int("int(3.9)"), 3);
    assert_eq!(eval_int("int(-3.9)"), -3);
    assert_eq!(eval_int("int(true)"), 1);
    assert_eq!(eval_int("int(\" 42 \")"), 42);
    assert_eq!(eval_int("int(7)"), 7);
    assert_eq!(eval_int("int(1e300)"), i64::MAX);
    assert_eq!(eval_int("int(0.0 / 0.0)"), 0);
    approx(eval_float("float(3)"), 3.0);
    approx(eval_float("float(false)"), 0.0);
    approx(eval_float("float(\"2.5\")"), 2.5);
    approx(eval_float("float(1.25)"), 1.25);
    assert_eq!(eval_str("str(42)"), "42");
    assert_eq!(eval_str("str(1.0)"), "1.0");
    assert_eq!(eval_str("str(0.1)"), "0.1");
    assert_eq!(eval_str("str(true)"), "true");
    assert_eq!(eval_str("str(vec2(1, 2))"), "vec2(1.0, 2.0)");
    assert_eq!(eval_str("str(vec3(1, 2, 3))"), "vec3(1.0, 2.0, 3.0)");
    assert_eq!(eval_str("str(quat.identity())"), "quat(0.0, 0.0, 0.0, 1.0)");
    assert_eq!(eval_str("str(self)"), "entity(1)");
    assert_eq!(eval_str("str([1, 2])"), "[1, 2]");
    assert_eq!(eval_str("str([\"a\"])"), "[\"a\"]");
    assert_eq!(eval_str("str(\"x\")"), "x");
    let e = run_err("int", "return int(\"nope\")");
    assert_eq!(e.message, "cannot convert \"nope\" to int");
    let e = run_err("float", "return float(\"1.2.3\")");
    assert_eq!(e.message, "cannot convert \"1.2.3\" to float");
}

// ---------------------------------------------------------------------------
// Vectors and quaternions
// ---------------------------------------------------------------------------

#[test]
fn vec3_arithmetic() {
    approx_v3(
        eval_vec3("vec3(1, 2, 3) + vec3(1, 1, 1)"),
        Vec3::new(2.0, 3.0, 4.0),
    );
    approx_v3(
        eval_vec3("vec3(1, 2, 3) - vec3(1, 1, 1)"),
        Vec3::new(0.0, 1.0, 2.0),
    );
    approx_v3(
        eval_vec3("vec3(1, 2, 3) * vec3(2, 2, 2)"),
        Vec3::new(2.0, 4.0, 6.0),
    );
    approx_v3(
        eval_vec3("vec3(2, 4, 6) / vec3(2, 2, 2)"),
        Vec3::new(1.0, 2.0, 3.0),
    );
    approx_v3(eval_vec3("vec3(1, 2, 3) * 2"), Vec3::new(2.0, 4.0, 6.0));
    approx_v3(eval_vec3("2.0 * vec3(1, 2, 3)"), Vec3::new(2.0, 4.0, 6.0));
    approx_v3(eval_vec3("vec3(2, 4, 6) / 2"), Vec3::new(1.0, 2.0, 3.0));
    approx_v3(eval_vec3("-vec3(1, -2, 3)"), Vec3::new(-1.0, 2.0, -3.0));
    approx_v3(
        eval_vec3("vec3.up() + vec3.right() + vec3.forward()"),
        Vec3::new(1.0, 1.0, -1.0),
    );
    approx_v3(
        eval_vec3("vec3.zero() + vec3.one() + vec3.down() + vec3.left() + vec3.back()"),
        Vec3::new(0.0, 0.0, 2.0),
    );
}

#[test]
fn vec2_arithmetic_and_methods() {
    let v = eval("vec2", "vec2(1, 2) + vec2(3, 4) * 2 - vec2.one() / 2")
        .as_vec2()
        .unwrap();
    assert!(v.abs_diff_eq(Vec2::new(6.5, 9.5), 1e-6));
    let v = eval("vec2", "2 * -vec2(1, 2) * vec2(2, 1) + vec2.zero()")
        .as_vec2()
        .unwrap();
    assert!(v.abs_diff_eq(Vec2::new(-4.0, -4.0), 1e-6));
    approx(eval_float("vec2(3, 4).length()"), 5.0);
    approx(eval_float("vec2(3, 4).length_squared()"), 25.0);
    approx(eval_float("vec2(3, 4).normalized().x"), 0.6);
    approx(eval_float("vec2(1, 2).dot(vec2(3, 4))"), 11.0);
    approx(eval_float("vec2(0, 0).distance(vec2(3, 4))"), 5.0);
    approx(eval_float("vec2(0, 0).lerp(vec2(10, 20), 0.5).y"), 10.0);
    approx(eval_float("vec2(0, 0).normalized().x"), 0.0);
    let v = eval("vec2", "vec2(4, 6) / vec2(2, 3)").as_vec2().unwrap();
    assert_eq!(v, Vec2::new(2.0, 2.0));
}

#[test]
fn vec3_methods() {
    approx(eval_float("vec3(2, 3, 6).length()"), 7.0);
    approx(eval_float("vec3(2, 3, 6).length_squared()"), 49.0);
    approx_v3(eval_vec3("vec3(0, 0, 5).normalized()"), Vec3::Z);
    approx_v3(eval_vec3("vec3(0, 0, 0).normalized()"), Vec3::ZERO);
    approx(eval_float("vec3(1, 2, 3).dot(vec3(4, 5, 6))"), 32.0);
    approx_v3(eval_vec3("vec3(1, 0, 0).cross(vec3(0, 1, 0))"), Vec3::Z);
    approx(eval_float("vec3(1, 1, 1).distance(vec3(1, 4, 5))"), 5.0);
    approx_v3(
        eval_vec3("vec3(0, 0, 0).lerp(vec3(2, 4, 6), 0.25)"),
        Vec3::new(0.5, 1.0, 1.5),
    );
}

#[test]
fn vector_components_read_and_write() {
    approx(eval_float("vec3(1, 2, 3).y"), 2.0);
    approx(eval_float("vec2(1, 2).x + vec3(1, 2, 3).z"), 4.0);
    approx(eval_float("quat(0.1, 0.2, 0.3, 0.9).w"), 0.9);
    let v = run_body(
        "vec3",
        "var v = vec3(1, 2, 3)\nv.x = 10\nv.y += 1\nv.z *= 2\nv.x -= 0.5\nreturn v",
    );
    approx_v3(v.as_vec3().unwrap(), Vec3::new(9.5, 3.0, 6.0));
    let v = run_body("vec2", "var v = vec2.zero()\nv.y = 7\nv.x /= 2\nreturn v");
    assert_eq!(v.as_vec2().unwrap(), Vec2::new(0.0, 7.0));
    let q = run_body(
        "quat",
        "var q = quat.identity()\nq.w = 0.5\nq.x = 0.5\nreturn q",
    );
    assert_eq!(q.as_quat().unwrap(), Quat::from_xyzw(0.5, 0.0, 0.0, 0.5));
    // Vectors are value types: copies are independent.
    let v = run_body("vec3", "var a = vec3.zero()\nvar b = a\nb.x = 5\nreturn a");
    assert_eq!(v.as_vec3().unwrap(), Vec3::ZERO);
}

#[test]
fn quaternions() {
    // 90 degrees about Y rotates +X to -Z.
    approx_v3(
        eval_vec3("quat.from_axis_angle(vec3.up(), math.pi() / 2) * vec3(1, 0, 0)"),
        Vec3::NEG_Z,
    );
    approx_v3(
        eval_vec3("quat.from_euler(0, math.pi() / 2, 0).rotate(vec3(1, 0, 0))"),
        Vec3::NEG_Z,
    );
    approx_v3(
        eval_vec3("quat.from_euler(0.3, -0.5, 0.2).to_euler()"),
        Vec3::new(0.3, -0.5, 0.2),
    );
    // Composition: two 45 degree turns equal one 90 degree turn.
    approx_v3(
        eval_vec3(
            "(quat.from_euler(0, math.pi() / 4, 0) * quat.from_euler(0, math.pi() / 4, 0)) * vec3(1, 0, 0)",
        ),
        Vec3::NEG_Z,
    );
    let q = eval(
        "quat",
        "quat.from_euler(0.4, 1.0, -0.3) * quat.from_euler(0.4, 1.0, -0.3).inverse()",
    )
    .as_quat()
    .unwrap();
    assert!(q.abs_diff_eq(Quat::IDENTITY, 1e-5));
    let q = eval("quat", "quat(0, 0, 0, 2).normalized()")
        .as_quat()
        .unwrap();
    assert_eq!(q, Quat::IDENTITY);
    let q = eval("quat", "quat(0, 0, 0, 0).normalized()")
        .as_quat()
        .unwrap();
    assert_eq!(q, Quat::IDENTITY);
    let q = eval("quat", "quat(0, 0, 0, 2).inverse()")
        .as_quat()
        .unwrap();
    assert!(q.abs_diff_eq(Quat::from_xyzw(0.0, 0.0, 0.0, 0.5), 1e-6));
    let q = eval(
        "quat",
        "quat.identity().slerp(quat.from_axis_angle(vec3.up(), math.pi() / 2), 0.5)",
    )
    .as_quat()
    .unwrap();
    assert!(q.abs_diff_eq(Quat::from_rotation_y(std::f32::consts::FRAC_PI_4), 1e-5));
    approx_v3(
        eval_vec3("quat.look_rotation(vec3(1, 0, 0), vec3.up()) * vec3.forward()"),
        Vec3::X,
    );
    approx_v3(
        eval_vec3("quat.from_axis_angle(vec3.zero(), 1.0) * vec3(1, 2, 3)"),
        Vec3::new(1.0, 2.0, 3.0),
    );
}

// ---------------------------------------------------------------------------
// math module
// ---------------------------------------------------------------------------

#[test]
fn math_functions() {
    approx(eval_float("math.sin(math.pi() / 2)"), 1.0);
    approx(eval_float("math.cos(0)"), 1.0);
    approx(eval_float("math.tan(math.pi() / 4)"), 1.0);
    approx(eval_float("math.asin(1)"), PI / 2.0);
    approx(eval_float("math.acos(1)"), 0.0);
    approx(eval_float("math.atan(1)"), PI / 4.0);
    approx(eval_float("math.atan2(1, 1)"), PI / 4.0);
    approx(eval_float("math.sqrt(16)"), 4.0);
    approx(eval_float("math.abs(-2.5)"), 2.5);
    approx(eval_float("math.floor(-1.5)"), -2.0);
    approx(eval_float("math.ceil(1.2)"), 2.0);
    approx(eval_float("math.round(2.5)"), 3.0);
    approx(eval_float("math.min(1.5, 2)"), 1.5);
    approx(eval_float("math.max(1.5, 2)"), 2.0);
    approx(eval_float("math.clamp(5.5, 0, 1)"), 1.0);
    approx(eval_float("math.clamp(-5.5, 0, 1)"), 0.0);
    approx(eval_float("math.clamp(0.5, 0, 1)"), 0.5);
    approx(eval_float("math.lerp(10, 20, 0.25)"), 12.5);
    approx(eval_float("math.pow(2, 10)"), 1024.0);
    approx(eval_float("math.exp(0)"), 1.0);
    approx(eval_float("math.ln(math.e())"), 1.0);
    approx(eval_float("math.log10(1000)"), 3.0);
    approx(eval_float("math.sign(-3.5)"), -1.0);
    approx(eval_float("math.sign(0.0)"), 0.0);
    approx(eval_float("math.radians(180)"), PI);
    approx(eval_float("math.degrees(math.pi())"), 180.0);
    approx(eval_float("math.tau()"), 2.0 * PI);
    assert_eq!(eval_float("math.infinity()"), f64::INFINITY);
    assert!(eval_float("math.sqrt(-1)").is_nan());
}

#[test]
fn math_int_overloads_keep_int_type() {
    assert_eq!(eval_int("math.abs(-7)"), 7);
    assert_eq!(eval_int("math.min(3, -2)"), -2);
    assert_eq!(eval_int("math.max(3, -2)"), 3);
    assert_eq!(eval_int("math.clamp(15, 0, 10)"), 10);
    assert_eq!(eval_int("math.clamp(-15, 0, 10)"), 0);
    assert_eq!(eval_int("math.sign(-9)"), -1);
    assert_eq!(eval_int("math.abs(-9223372036854775808)"), i64::MIN);
}

#[test]
fn random_is_deterministic_and_in_range() {
    let src = "
fn sample() -> float {
    math.seed(1234)
    var total = 0.0
    for i in 0..100 {
        let r = math.random()
        assert(r >= 0.0 and r < 1.0, \"random out of range\")
        let k = math.random_range(-3, 4)
        assert(k >= -3 and k < 4, \"int range\")
        let f = math.random_range(2.0, 3.0)
        assert(f >= 2.0 and f < 3.0, \"float range\")
        total += r + float(k) + f
    }
    return total
}
";
    let mut a = Harness::new(src);
    let mut b = Harness::new(src);
    let x = a.call_ok("sample", &[]);
    assert_eq!(x, a.call_ok("sample", &[]));
    assert_eq!(x, b.call_ok("sample", &[]));
    // The VM seed also controls the sequence.
    let src = "fn r() -> float { return math.random() }";
    let mut h1 = Harness::new(src);
    let mut h2 = Harness::new(src);
    h1.vm.seed(9);
    h2.vm.seed(9);
    assert_eq!(h1.call_ok("r", &[]), h2.call_ok("r", &[]));
    h2.vm.seed(10);
    assert_ne!(h1.call_ok("r", &[]), h2.call_ok("r", &[]));
    let e = run_err("int", "return math.random_range(5, 5)");
    assert!(e.message.contains("empty range"), "{}", e.message);
}

// ---------------------------------------------------------------------------
// Control flow
// ---------------------------------------------------------------------------

#[test]
fn if_else_chains() {
    let src = "
fn classify(n: int) -> str {
    if n < 0 {
        return \"negative\"
    } else if n == 0 {
        return \"zero\"
    }
    else if n < 10 { return \"small\" }
    else {
        return \"large\"
    }
}
fn no_else(n: int) -> int {
    var r = 0
    if n > 5 { r = 1 }
    return r
}
";
    let mut h = Harness::new(src);
    for (n, expected) in [(-5, "negative"), (0, "zero"), (3, "small"), (99, "large")] {
        assert_eq!(
            h.call_ok("classify", &[Value::Int(n)]),
            Value::str(expected)
        );
    }
    assert_eq!(h.call_ok("no_else", &[Value::Int(9)]), Value::Int(1));
    assert_eq!(h.call_ok("no_else", &[Value::Int(1)]), Value::Int(0));
}

#[test]
fn while_with_break_and_continue() {
    let v = run_body(
        "int",
        "var i = 0\nvar sum = 0\nwhile true {\n i += 1\n if i % 2 == 0 { continue }\n if i > 9 { break }\n sum += i\n}\nreturn sum",
    );
    assert_eq!(v, Value::Int(1 + 3 + 5 + 7 + 9));
    let v = run_body(
        "float",
        "var timer = 3.5\nvar n = 0.0\nwhile timer > 1.0 { timer -= 1.0; n += 1 }\nreturn n + timer",
    );
    approx(v.as_float().unwrap(), 3.5);
}

#[test]
fn for_range_loops() {
    assert_eq!(
        run_body("int", "var s = 0\nfor i in 0..10 { s += i }\nreturn s"),
        Value::Int(45)
    );
    assert_eq!(
        run_body("int", "var s = 0\nfor i in 5..2 { s += 1 }\nreturn s"),
        Value::Int(0)
    );
    assert_eq!(
        run_body("int", "var s = 0\nfor i in -3..0 { s += i }\nreturn s"),
        Value::Int(-6)
    );
    assert_eq!(
        run_body(
            "int",
            "var s = 0\nfor i in 0..10 {\n if i == 3 { continue }\n if i == 6 { break }\n s += i\n}\nreturn s"
        ),
        Value::Int(1 + 2 + 4 + 5)
    );
    // The end bound is evaluated once.
    assert_eq!(
        run_body(
            "int",
            "var n = 3\nvar c = 0\nfor i in 0..n { n += 1; c += 1 }\nreturn c"
        ),
        Value::Int(3)
    );
    // Nested loops: break only leaves the inner loop.
    assert_eq!(
        run_body(
            "int",
            "var c = 0\nfor i in 0..4 {\n for j in 0..100 {\n if j == 2 { break }\n c += 1\n }\n}\nreturn c"
        ),
        Value::Int(8)
    );
    // The loop variable shadows an outer variable without clobbering it.
    assert_eq!(
        run_body(
            "int",
            "let i = 100\nvar s = 0\nfor i in 0..3 { s += i }\nreturn s + i"
        ),
        Value::Int(103)
    );
}

#[test]
fn for_each_loops() {
    assert_eq!(
        run_body(
            "int",
            "var s = 0\nfor x in [1, 2, 3, 4] { s += x }\nreturn s"
        ),
        Value::Int(10)
    );
    assert_eq!(
        run_body(
            "str",
            "var s = \"\"\nfor w in [\"a\", \"b\"] { s += w }\nreturn s"
        ),
        Value::str("ab")
    );
    // Elements removed during iteration are not visited.
    assert_eq!(
        run_body(
            "int",
            "var a = [1, 2, 3, 4, 5]\nvar n = 0\nfor x in a {\n n += 1\n a.pop()\n}\nreturn n"
        ),
        Value::Int(3)
    );
    let v = run_body(
        "float",
        "var total = 0.0\nfor v in [vec3(1, 0, 0), vec3(0, 2, 0)] { total += v.length() }\nreturn total",
    );
    approx(v.as_float().unwrap(), 3.0);
    assert_eq!(
        run_body(
            "int",
            "let e: [int] = []\nvar n = 0\nfor x in e { n += 1 }\nreturn n"
        ),
        Value::Int(0)
    );
}

#[test]
fn blocks_and_shadowing() {
    assert_eq!(
        run_body(
            "int",
            "let x = 1\nvar y = 0\n{\n let x = 2\n y = x\n}\nreturn x * 10 + y"
        ),
        Value::Int(12)
    );
    assert_eq!(
        run_body(
            "int",
            "var x = 1\n{\n x += 1\n {\n x *= 10\n }\n}\nreturn x"
        ),
        Value::Int(20)
    );
}

// ---------------------------------------------------------------------------
// Arrays
// ---------------------------------------------------------------------------

#[test]
fn array_basics() {
    assert_eq!(
        run_body("int", "let a = [10, 20, 30]\nreturn a[1]"),
        Value::Int(20)
    );
    assert_eq!(
        run_body("int", "var a = [1, 2, 3]\na[0] = 9\nreturn a[0] + a.len()"),
        Value::Int(12)
    );
    assert_eq!(
        run_body(
            "int",
            "let a = [1, 2]\na.push(3)\na.push(4)\nreturn a.len()"
        ),
        Value::Int(4)
    );
    assert_eq!(
        run_body("int", "let a = [1, 2, 3]\nreturn a.pop() * 10 + a.len()"),
        Value::Int(32)
    );
    assert_eq!(
        run_body(
            "str",
            "let a = [1, 3]\na.insert(1, 2)\na.insert(3, 4)\na.insert(0, 0)\nreturn str(a)"
        ),
        Value::str("[0, 1, 2, 3, 4]")
    );
    assert_eq!(
        run_body(
            "str",
            "let a = [1, 2, 3]\nlet r = a.remove(0)\nreturn str(r) + str(a)"
        ),
        Value::str("1[2, 3]")
    );
    assert!(eval_bool("[1, 2, 3].contains(2)"));
    assert!(!eval_bool("[\"a\"].contains(\"b\")"));
    assert_eq!(
        run_body("int", "let a = [1, 2]\na.clear()\nreturn a.len()"),
        Value::Int(0)
    );
    assert_eq!(eval_str("str([1, 2.5])"), "[1.0, 2.5]");
    assert_eq!(
        run_body("int", "var a = [5]\na[0] += 2\na[0] *= 3\nreturn a[0]"),
        Value::Int(21)
    );
}

#[test]
fn arrays_sort_and_reverse() {
    assert_eq!(
        run_body("str", "let a = [3, -1, 2, -1]\na.sort()\nreturn str(a)"),
        Value::str("[-1, -1, 2, 3]")
    );
    assert_eq!(
        run_body(
            "str",
            "var a: [float] = [2.5, -0.0, 1, 0.0]\na.sort()\na.reverse()\nreturn str(a)"
        ),
        Value::str("[2.5, 1.0, 0.0, -0.0]")
    );
    assert_eq!(
        run_body(
            "str",
            "var w = [\"pear\", \"Fig\", \"apple\"]\nlet b = w\nw.sort()\nreturn b.join(\",\")"
        ),
        Value::str("Fig,apple,pear"),
        "sort works in place on the shared array"
    );
    // Ordering other elements by a key array.
    let src = "
struct Racer { name: str, time: float }
fn main() -> str {
    let racers = [Racer { name: \"a\", time: 3.5 }, Racer { name: \"b\", time: 1.25 }, Racer { name: \"c\", time: 3.5 }]
    var times: [float] = []
    for r in racers { times.push(r.time) }
    var out = \"\"
    for i in times.sorted_indices() { out += racers[i].name }
    return out
}
";
    assert_eq!(Harness::new(src).call_ok("main", &[]), Value::str("bac"));
    let e = run_err("int", "let a = [1.0, math.sqrt(-1.0)]\na.sort()\nreturn 0");
    assert!(
        e.message.contains("sort: element 1 is NaN"),
        "{}",
        e.message
    );
    let d = assert_error(
        "fn f() { [true].sort() }",
        "unknown method `sort` on type `[bool]`",
        1,
        17,
    );
    assert!(
        d.notes.iter().any(|n| n.contains("sorted_indices")),
        "{:?}",
        d.notes
    );
    assert_error(
        "fn f() -> [int] { return [vec2(0, 0)].sorted_indices() }",
        "unknown method `sorted_indices` on type `[vec2]`",
        1,
        39,
    );
}

#[test]
fn arrays_have_reference_semantics() {
    assert_eq!(
        run_body(
            "int",
            "let a = [1]\nlet b = a\nb.push(2)\nb[0] = 7\nreturn a[0] * 10 + a.len()"
        ),
        Value::Int(72)
    );
    let src = "
fn fill(a: [int], n: int) { for i in 0..n { a.push(i) } }
fn main() -> int {
    let a: [int] = []
    fill(a, 4)
    return a.len()
}
";
    assert_eq!(Harness::new(src).call_ok("main", &[]), Value::Int(4));
}

#[test]
fn nested_arrays_and_arrays_of_vectors() {
    assert_eq!(
        run_body(
            "int",
            "let grid = [[1, 2], [3, 4]]\ngrid[1][0] = 9\nreturn grid[1][0] + grid[0][1]"
        ),
        Value::Int(11)
    );
    let v = run_body(
        "vec3",
        "var pts = [vec3.zero(), vec3.one()]\npts[0].x = 5\npts[1].y += 1\nreturn pts[0] + pts[1]",
    );
    approx_v3(v.as_vec3().unwrap(), Vec3::new(6.0, 2.0, 1.0));
    let v = run_body(
        "int",
        "var grid: [[int]] = []\ngrid.push([])\ngrid[0].push(3)\nreturn grid[0][0]",
    );
    assert_eq!(v, Value::Int(3));
}

#[test]
fn array_errors_have_locations() {
    let e = run_err("int", "let a = [1, 2, 3]\nreturn a[3]");
    assert_eq!(e.message, "index 3 out of bounds for array of length 3");
    assert_eq!((e.line(), e.col()), (3, 8));
    let e = run_err("int", "let a = [1]\nreturn a[-1]");
    assert_eq!(e.message, "index -1 out of bounds for array of length 1");
    let e = run_err("int", "let a = [1]\na[5] = 2\nreturn 0");
    assert_eq!(e.message, "index 5 out of bounds for array of length 1");
    assert_eq!(e.line(), 3);
    let e = run_err("int", "let a: [int] = []\nreturn a.pop()");
    assert_eq!(e.message, "pop from an empty array");
    let e = run_err("int", "let a = [1]\nreturn a.remove(1)");
    assert!(e.message.contains("out of bounds"));
    let e = run_err("int", "let a = [1]\na.insert(3, 1)\nreturn 0");
    assert!(e.message.contains("out of bounds"));
}

// ---------------------------------------------------------------------------
// Functions, globals, defaults
// ---------------------------------------------------------------------------

#[test]
fn recursion_and_mutual_recursion() {
    let src = "
fn fib(n: int) -> int {
    if n < 2 { return n }
    return fib(n - 1) + fib(n - 2)
}
fn is_even(n: int) -> bool { if n == 0 { return true } return is_odd(n - 1) }
fn is_odd(n: int) -> bool { if n == 0 { return false } return is_even(n - 1) }
";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("fib", &[Value::Int(20)]), Value::Int(6765));
    assert_eq!(h.call_ok("is_even", &[Value::Int(100)]), Value::Bool(true));
    assert_eq!(h.call_ok("is_odd", &[Value::Int(7)]), Value::Bool(true));
}

#[test]
fn functions_take_and_return_every_type() {
    let src = "
fn id_v(v: vec3) -> vec3 { return v * 2 }
fn id_s(s: str) -> str { return s + \"!\" }
fn id_q(q: quat) -> quat { return q }
fn id_a(a: [float]) -> [float] { a.push(1.5); return a }
fn id_e(e: entity) -> entity { return e }
fn half(x: float) -> float { return x / 2 }
fn lit() -> float { return 3 }
fn nested() -> float { return half(half(8)) + half(lit()) }
fn noop() { }
fn early(x: int) { if x > 0 { return } }
";
    let mut h = Harness::new(src);
    assert_eq!(
        h.call_ok("id_v", &[Value::Vec3(Vec3::ONE)]),
        Value::Vec3(Vec3::splat(2.0))
    );
    assert_eq!(h.call_ok("id_s", &[Value::str("hi")]), Value::str("hi!"));
    assert_eq!(
        h.call_ok("id_q", &[Value::from(Quat::IDENTITY)]),
        Value::from(Quat::IDENTITY)
    );
    assert_eq!(h.call_ok("id_e", &[Value::Entity(77)]), Value::Entity(77));
    assert_eq!(
        h.call_ok("id_a", &[Value::array(vec![])]).to_string(),
        "[1.5]"
    );
    assert_eq!(h.call_ok("half", &[Value::Int(3)]), Value::Float(1.5));
    assert_eq!(h.call_ok("nested", &[]), Value::Float(3.5));
    assert_eq!(h.call_ok("noop", &[]), Value::Unit);
    assert_eq!(h.call_ok("early", &[Value::Int(1)]), Value::Unit);
}

#[test]
fn locals_default_values() {
    let src = "
fn defaults() -> str {
    var i: int
    var f: float
    var b: bool
    var s: str
    var v2: vec2
    var v3: vec3
    var q: quat
    var e: entity
    var a: [int]
    return str(i) + \" \" + str(f) + \" \" + str(b) + \" [\" + s + \"] \" + str(v2) + \" \" + str(v3) + \" \" + str(q) + \" \" + str(e.valid()) + \" \" + str(a.len())
}
fn fresh_array() -> int {
    var a: [int]
    a.push(1)
    return a.len()
}
";
    let mut h = Harness::new(src);
    assert_eq!(
        h.call_ok("defaults", &[]),
        Value::str(
            "0 0.0 false [] vec2(0.0, 0.0) vec3(0.0, 0.0, 0.0) quat(0.0, 0.0, 0.0, 1.0) false 0"
        )
    );
    // Each evaluation of a default array creates a new array.
    assert_eq!(h.call_ok("fresh_array", &[]), Value::Int(1));
    assert_eq!(h.call_ok("fresh_array", &[]), Value::Int(1));
}

#[test]
fn globals_persist_between_calls() {
    let src = "
var counter = 0
let STEP = 5
var history: [int] = []
fn tick() -> int {
    counter += STEP
    history.push(counter)
    return counter
}
";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("tick", &[]), Value::Int(5));
    assert_eq!(h.call_ok("tick", &[]), Value::Int(10));
    assert_eq!(h.global("history").to_string(), "[5, 10]");
    assert_eq!(h.global("STEP"), Value::Int(5));
}

#[test]
fn global_initializers_run_in_order_and_can_call_functions() {
    let src = "
var a = 2
var b = a * 10
var c = double(b) + 1
let NAME = \"n\" + str(c)
var spawned = world.spawn(\"child\")
var here = self.position
fn double(x: int) -> int { return x * 2 }
";
    let h = Harness::new(src);
    assert_eq!(h.global("b"), Value::Int(20));
    assert_eq!(h.global("c"), Value::Int(41));
    assert_eq!(h.global("NAME"), Value::str("n41"));
    assert_eq!(h.global("spawned"), Value::Entity(100));
    assert_eq!(h.global("here"), Value::Vec3(Vec3::ZERO));
    assert_eq!(h.world.names.get(&100).map(String::as_str), Some("child"));
}

#[test]
fn self_and_entities() {
    assert_eq!(eval("entity", "self"), Value::Entity(SELF));
    assert!(eval_bool("self.valid()"));
    assert!(
        !run_body("bool", "var e: entity\nreturn e.valid()")
            .as_bool()
            .unwrap()
    );
    assert!(eval_bool("self != world.spawn(\"x\")"));
}

#[test]
fn print_and_assert() {
    let src = "
fn talk() {
    print(\"hello\", 1, 2.5, true, vec2(1, 2), [1], self)
    print()
    print(\"bye\")
}
fn check(x: int) {
    assert(x > 0)
    assert(x < 10, \"x too big\")
}
";
    let mut h = Harness::new(src);
    h.call_ok("talk", &[]);
    assert_eq!(
        h.vm.take_output(),
        vec![
            "hello 1 2.5 true vec2(1.0, 2.0) [1] entity(1)".to_string(),
            String::new(),
            "bye".to_string()
        ]
    );
    assert!(h.vm.take_output().is_empty());
    let lines = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let sink = lines.clone();
    h.vm.set_print_handler(move |s| sink.borrow_mut().push(s.to_string()));
    h.call_ok("talk", &[]);
    assert_eq!(lines.borrow().len(), 3);
    assert!(h.vm.take_output().is_empty());
    h.vm.clear_print_handler();
    h.call_ok("talk", &[]);
    assert_eq!(h.vm.take_output().len(), 3);

    h.call_ok("check", &[Value::Int(5)]);
    let e = h.call("check", &[Value::Int(0)]).unwrap_err();
    assert_eq!(e.message, "assertion failed");
    assert_eq!(e.line(), 8);
    let e = h.call("check", &[Value::Int(50)]).unwrap_err();
    assert_eq!(e.message, "assertion failed: x too big");
    assert_eq!(e.line(), 9);
}

#[test]
fn compiler_emits_type_specialized_instructions() {
    let src = "
fn f(a: float, b: float, i: int, v: vec3, q: quat) -> vec3 {
    let x = a + b
    let c = i < 3
    let w = v * x
    let r = q * w
    return r
}
";
    let m = compile_ok(src);
    let asm = m.disassemble();
    for op in ["AddFloat", "LtInt", "MulVec3Float", "MulQuatVec3"] {
        assert!(asm.contains(op), "missing {op} in\n{asm}");
    }
    assert!(m.instruction_count() > 0);
    // A float loop compiles to the fused integer for-loop instructions.
    let m = compile_ok("fn g() -> float { var s = 0.0\n for i in 0..10 { s += 1.5 }\n return s }");
    let asm = m.disassemble();
    assert!(asm.contains("ForPrep") && asm.contains("ForLoop"), "{asm}");
}

#[test]
fn deep_but_legal_nesting_runs() {
    let expr = format!("{}1{}", "(".repeat(100), ")".repeat(100));
    assert_eq!(eval_int(&expr), 1);
    let chain = format!("0{}", " + 1".repeat(120));
    assert_eq!(eval_int(&chain), 120);
    let mut body = String::new();
    for _ in 0..60 {
        body.push_str("if true {\n");
    }
    body.push_str("return 7\n");
    for _ in 0..60 {
        body.push_str("}\n");
    }
    body.push_str("return 0");
    assert_eq!(run_body("int", &body), Value::Int(7));
}

#[test]
fn immediate_operand_forms_match_register_forms() {
    // Each function computes the same operation once with a literal operand
    // (compiled to an immediate/constant instruction) and once with the value
    // in a variable (compiled to the general instruction).
    let src = "
fn ints(x: int) -> str {
    let k1 = 32767
    let k2 = -32768
    let k3 = 7
    let lit = [x + 32767, x - -32768, x - 32767, x + -32768, x - 7, 7 + x]
    let reg = [x + k1, x - k2, x - k1, x + k2, x - k3, k3 + x]
    let lc = [x < 7, x <= 7, x > 7, x >= 7, x == 7, x != 7, 7 < x, 7 >= x]
    let rc = [x < k3, x <= k3, x > k3, x >= k3, x == k3, x != k3, k3 < x, k3 >= x]
    return str(str(lit) == str(reg)) + str(str(lc) == str(rc))
}
fn floats(x: float) -> str {
    let a = 0.5
    let z = 0.0
    let lit = [x + 0.5, x - 0.5, x * 0.5, x / 0.5, 0.5 * x, 0.5 + x, x / 0.0]
    let reg = [x + a, x - a, x * a, x / a, a * x, a + x, x / z]
    let lc = [x < 0.5, x <= 0.5, x > 0.5, x >= 0.5, 0.5 < x, 0.5 >= x]
    let rc = [x < a, x <= a, x > a, x >= a, a < x, a >= x]
    return str(lit) + \"|\" + str(reg) + \"|\" + str(str(lc) == str(rc)) + str(lc)
}
";
    let mut h = Harness::new(src);
    for x in [0, 7, -7, 1, i64::MAX, i64::MIN, 32767, -32768, 40000] {
        assert_eq!(
            h.call_ok("ints", &[Value::Int(x)]),
            Value::str("truetrue"),
            "x = {x}"
        );
    }
    for x in [
        0.0,
        0.5,
        -0.5,
        1e300,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
    ] {
        let out = h.call_ok("floats", &[Value::Float(x)]).to_string();
        let parts: Vec<&str> = out.split('|').collect();
        assert_eq!(parts[0], parts[1], "x = {x}");
        if x.is_nan() {
            assert!(
                parts[2].ends_with("[false, false, false, false, false, false]"),
                "{out}"
            );
        } else {
            assert!(parts[2].starts_with("true"), "x = {x}: {out}");
        }
    }
}
