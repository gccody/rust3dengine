//! Function values: function types, lambdas with captures, named
//! functions as values, calls through values, and `start` with lambdas
//! (see "Function values" in `docs/spark/spec.md`).

mod common;

use common::*;
use spark::Value;

#[test]
fn lambdas_capture_by_value_and_are_called() {
    let v = run_body(
        "int",
        "var base = 10
         let add = fn(x: int) -> int { return x + base }
         base = 1000
         let twice = fn(x: int) => x * 2
         return add(1) + twice(5)",
    );
    assert_eq!(v, Value::Int(21));
}

const PROGRAM: &str = r#"
struct Button {
    label: str
    on_click: fn(int) -> str
}

var log: [str] = []
var handler: fn(str)

fn shout(s: str) -> str { return s + "!" }
fn by_len(a: str, b: str) -> bool { return a.len() < b.len() }

fn make_adder(n: int) -> fn(int) -> int {
    return fn(x) => x + n
}

fn compose(f: fn(int) -> int, g: fn(int) -> int) -> fn(int) -> int {
    return fn(x: int) => g(f(x))
}

fn apply_all(fs: [fn(int) -> int], x: int) -> int {
    var acc = x
    for f in fs { acc = f(acc) }
    return acc
}

fn pick(a: [str], less: fn(str, str) -> bool) -> str {
    var best = a[0]
    for s in a { if less(s, best) { best = s } }
    return best
}

fn record(s: str) { log.push(s) }

fn main() -> str {
    let add2 = make_adder(2)
    let times3 = fn(x: int) -> int { return x * 3 }
    let both = compose(add2, times3)
    let fs: [fn(int) -> int] = [add2, times3, both]
    let total = apply_all(fs, 1)
    let b = Button { label: "ok", on_click: fn(n) => f"clicked {n}" }
    handler = record
    handler("a")
    let up: fn(str) -> str = shout
    record(up("b"))
    record(str(make_adder(10)(5)))
    let words = ["ccc", "a", "bb"]
    let shortest = pick(words, by_len)
    let longest = pick(words, fn(a, b) => a.len() > b.len())
    return f"{add2(1)} {times3(2)} {both(1)} {total} {b.on_click(3)} {shortest} {longest} {log}"
}
"#;

#[test]
fn function_values_flow_through_variables_fields_arrays_and_returns() {
    let mut h = Harness::new(PROGRAM);
    let v = h.call_ok("main", &[]);
    // add2(1)=3, times3(2)=6, both(1)=(1+2)*3=9,
    // apply_all: 1 -> 3 -> 9 -> (9+2)*3=33
    assert_eq!(
        v.as_str().unwrap(),
        r#"3 6 9 33 clicked 3 a ccc ["a", "b!", "15"]"#
    );
}

#[track_caller]
fn has_error(src: &str, needle: &str) {
    let diags = compile_errs(src);
    assert!(
        diags
            .iter()
            .any(|d| d.is_error() && d.message.contains(needle)),
        "no error containing {needle:?}; got:\n{}",
        spark::render_all(&diags, src, "test.spark")
    );
}

#[test]
fn misuse_of_function_values_is_a_compile_error() {
    has_error(
        "fn f() { var n = 1\n let g = fn() { n = 2 }\n g() }",
        "cannot assign to captured variable `n`",
    );
    has_error(
        "fn f() { let g = fn(x) => x }",
        "the type of parameter `x` is not known here",
    );
    has_error(
        "fn f() -> bool { let a = fn() {}\n let b = a\n return a == b }",
        "operator `==` cannot be applied",
    );
    has_error("fn f() { let a = fn() {}\n print(a) }", "cannot print");
    has_error(
        "fn f() { let fs: [fn()] = []\n let g = fn() { print(fs.len()) }\n fs.push(g) }",
        "a lambda cannot capture `fs`",
    );
    has_error(
        "fn f() { let x = 1\n x(2) }",
        "a value of type `int` cannot be called",
    );
    has_error(
        "fn f() -> int { let g = fn(x: int) -> int { if x > 0 { return 1 } }\n return g(1) }",
        "the lambda must return a value of type `int` on all paths",
    );
    has_error(
        "fn f() { let g: fn(int) = fn(x: str) {} }",
        "parameter `x` has type `str`, but a `fn(int)` is expected here",
    );
    has_error("const F = fn() {}", "constants cannot hold functions");
    has_error(
        "fn f() { let g = fn(a: int) => a\n g(1, 2) }",
        "expects 1 argument, found 2",
    );
}

#[test]
fn function_values_stay_inside_their_script() {
    has_error(
        "pub fn hook(cb: fn()) {}",
        "function values cannot be used in the parameters of a `pub fn`",
    );
    has_error(
        "pub var cb: fn() = fn() {}",
        "function values cannot be used in `pub` variables",
    );
    has_error(
        "signal done(cb: fn())",
        "function values cannot be used in signal parameters",
    );
}

#[test]
fn calling_an_unassigned_function_value_is_a_runtime_error() {
    let e = run_err("int", "var f: fn(int) -> int\n return f(1)");
    assert!(
        e.message
            .contains("called a function value that holds no function"),
        "{}",
        e.message
    );
}

#[test]
fn chains_of_lambdas_capturing_lambdas_are_bounded() {
    let e = run_err(
        "int",
        "var f = fn(x: int) => x
         for i in 0..100 {
             let g = f
             f = fn(x: int) => g(x) + 1
         }
         return f(0)",
    );
    assert!(
        e.message.contains("function values nest too deeply"),
        "{}",
        e.message
    );
    // Within the limit, chains work.
    let v = run_body(
        "int",
        "var f = fn(x: int) => x
         for i in 0..20 {
             let g = f
             f = fn(x: int) => g(x) + 1
         }
         return f(0)",
    );
    assert_eq!(v, Value::Int(20));
}

#[test]
fn lambdas_read_and_write_script_variables_directly() {
    let mut h = Harness::new(
        "var hits = 0
         fn main() -> int {
             let hit = fn(n: int) { hits += n }
             hit(2)
             hit(3)
             return hits
         }",
    );
    assert_eq!(h.call_ok("main", &[]), Value::Int(5));
}

#[test]
fn nested_lambdas_capture_through_each_level() {
    let v = run_body(
        "int",
        "let a = 1
         let outer = fn(b: int) -> fn(int) -> int {
             return fn(c: int) => a + b + c
         }
         return outer(10)(100)",
    );
    assert_eq!(v, Value::Int(111));
}

#[test]
fn signals_connect_function_values_but_cannot_disconnect_them() {
    let (reg, _) = registry();
    let ok = "signal hit(n: int)\nvar total = 0\nfn on_start() { let k = 2\n hit.connect(fn(n) { total += n * k }) }";
    if let Err(d) = spark::compile(ok, "test.spark", &reg) {
        panic!("{}", spark::render_all(&d, ok, "test.spark"));
    }
    has_error(
        "signal hit(n: int)\nfn on_start() { hit.disconnect(fn(n: int) {}) }",
        "a function value cannot be disconnected",
    );
    has_error(
        "signal hit(n: int)\nfn on_start() { let f = fn(s: str) {}\n hit.connect(f) }",
        "a connected function value must be a `fn(int)`",
    );
}
