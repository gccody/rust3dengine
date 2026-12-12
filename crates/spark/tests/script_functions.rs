//! Functions written in Spark that scripts call like builtins: the array
//! methods taking a function (`items.map(f)`, `items.sort_by(less)`) and a
//! host's module functions registered with
//! `HostRegistry::script_functions` (`world.twice(3, f)` in the test
//! registry). Results, inference of lambda types, overloads, errors and
//! registration errors. (`tests/jit.rs` runs them in every tier,
//! `tests/debugger.rs` steps through them.)

mod common;

use common::*;
use spark::{HostRegistry, RegistryError, Type, Value, compile};

fn call(src: &str, func: &str) -> Value {
    let module = compile_ok(src);
    let mut vm = spark::Vm::new();
    let mut world = World::default();
    let mut inst = spark::Instance::new(module, SELF);
    inst.init_globals(&mut vm, &mut world).unwrap();
    inst.call(&mut vm, func, &[], &mut world).unwrap()
}

#[test]
fn array_methods_take_lambdas_and_function_names() {
    let src = r#"
struct Enemy { name: str, hp: int }
fn weak(e: Enemy) -> bool { return e.hp < 5 }
fn run() -> str {
    var es = [Enemy { name: "a", hp: 9 }, Enemy { name: "b", hp: 2 }, Enemy { name: "c", hp: 9 }, Enemy { name: "d", hp: 1 }]
    let weak_names = es.filter(weak).map(fn(e) => e.name)
    es.sort_by(fn(a, b) => a.hp > b.hp)
    let order = es.map(fn(e) => e.name)
    let labels = [1, 5].map(fn(x) {
        if x > 2 { return "big" }
        return "small"
    })
    let typed = [1, 2].map<int, float>(fn(x) => x)
    let none = es.find(fn(e) => e.hp > 100)
    return f"{weak_names} {order} {labels} {typed} {none} {es.count(weak)}"
}
"#;
    assert_eq!(
        call(src, "run"),
        Value::str(r#"["b", "d"] ["a", "c", "b", "d"] ["small", "big"] [1.0, 2.0] -1 2"#)
    );
}

#[test]
fn empty_arrays_and_reduce_to_other_types() {
    let src = r#"
fn run() -> str {
    let none: [int] = []
    none.sort_by(fn(a, b) => a < b)
    let words = ["ab", "cde", "f"]
    let total = words.reduce(0, fn(n, w) => n + w.len())
    let joined = words.reduce("", fn(acc, w) => acc + w)
    return f"{none.map(fn(x) => x * 2)} {none.any(fn(x) => true)} {none.all(fn(x) => false)} {total} {joined}"
}
"#;
    assert_eq!(call(src, "run"), Value::str("[] false true 6 abcdef"));
}

#[test]
fn module_script_functions_overload_on_their_parameter_count() {
    let src = r#"
fn run() -> int { return world.twice(1, fn(x) => x + 1) * 100 + world.twice(1, fn(x) => x + 1, fn(x) => x * 3) }
"#;
    assert_eq!(call(src, "run"), Value::Int(3 * 100 + 9));
}

#[test]
fn mistakes_in_calls_are_reported_at_the_call() {
    assert_error(
        "fn f() { let xs = [1]\n let ys = xs.mapp(fn(x) => x) }",
        "unknown method `mapp` on type `[int]`",
        2,
        14,
    );
    let d = assert_error(
        "fn f() { let xs = [1]\n let ys = xs.filter(fn(x) => x + 1) }",
        "mismatched types",
        2,
        30,
    );
    assert!(d.message.contains("bool"), "{}", d.message);
    assert_error(
        "fn f() { let xs = [1]\n let ys = xs.map() }",
        "method `array.map` expects 1 argument, found 0",
        2,
        11,
    );
    assert_error(
        "fn f() { let n = world.twice(1) }",
        "function `world.twice` expects 2 arguments, found 1",
        1,
        18,
    );
    let d = assert_error(
        "struct P { x: int }\nfn f() { var ps = [P { x: 1 }]\n ps.sort() }",
        "unknown method `sort`",
        3,
        5,
    );
    assert!(
        d.notes.iter().any(|n| n.contains("sort_by")),
        "{:?}",
        d.notes
    );
    assert_error(
        "fn f() { let s = [1].len<int>() }",
        "`len` is not a generic function",
        1,
        26,
    );
}

#[test]
fn errors_inside_script_functions_are_internal_errors_at_the_call() {
    let mut r: HostRegistry<()> = HostRegistry::new();
    r.script_functions("kit", "fn bad(x: int) -> int { return x + \"a\" }")
        .unwrap();
    let src = "fn f() -> int {\n    return kit.bad(1)\n}\n";
    let diags = compile(src, "main.spk", &r).unwrap_err();
    let d = diags
        .iter()
        .find(|d| d.message.contains("internal error in `kit.bad`"))
        .unwrap_or_else(|| panic!("{diags:?}"));
    assert_eq!((d.span.line, d.span.col), (2, 16));
    // Not called: not checked.
    assert!(compile("fn f() { }", "main.spk", &r).is_ok());
}

#[test]
fn registration_checks_the_source_and_the_names() {
    let mut r: HostRegistry<()> = HostRegistry::new();
    r.function("kit", "host", &[], Type::Int, |_, _| Ok(Value::Int(1)))
        .unwrap();
    let invalid = |r: &mut HostRegistry<()>, src: &str| {
        matches!(
            r.script_functions("kit", src),
            Err(RegistryError::InvalidSource(_))
        )
    };
    assert!(invalid(&mut r, "fn broken( {"));
    assert!(invalid(&mut r, "var x = 1"));
    assert!(invalid(&mut r, "struct S { x: int }"));
    assert!(invalid(&mut r, "pub fn f() { }"));
    assert!(matches!(
        r.script_functions("kit", "fn host() { }"),
        Err(RegistryError::Duplicate(n)) if n == "kit.host"
    ));
    assert!(matches!(
        r.script_functions("math", "fn f() { }"),
        Err(RegistryError::Reserved(_))
    ));
    r.script_functions("kit", "fn one(a: int) { }\nfn one(a: int, b: int) { }")
        .unwrap();
    assert!(matches!(
        r.script_functions("kit", "fn one(z: str) { }"),
        Err(RegistryError::Duplicate(_))
    ));
    // A host function cannot take a script function's name either.
    assert!(matches!(
        r.function("kit", "one", &[], Type::Unit, |_, _| Ok(Value::Unit)),
        Err(RegistryError::Duplicate(_))
    ));
    // A module of script functions only is a module.
    r.script_functions("only", "fn seven() -> int { return 7 }")
        .unwrap();
    assert!(compile("fn f() -> int { return only.seven() }", "main.spk", &r).is_ok());
}
