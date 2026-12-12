//! Type checker: every error kind, asserting message and line/column.

mod common;

use common::*;
use spark::Severity;

#[test]
fn unknown_variable() {
    assert_error("fn f() {\n    let a = b\n}", "unknown variable `b`", 2, 13);
    assert_error("fn f() {\n    b = 1\n}", "unknown variable `b`", 2, 5);
}

#[test]
fn unknown_function() {
    assert_error("fn f() {\n    foo(1)\n}", "unknown function `foo`", 2, 5);
    assert_error(
        "fn f() {\n    math.nope(1.0)\n}",
        "unknown function `nope` in module `math`",
        2,
        10,
    );
    assert_error(
        "fn f() {\n    input.nope()\n}",
        "unknown function `nope` in module `input`",
        2,
        11,
    );
    assert_error(
        "fn f() {\n    foo.bar()\n}",
        "unknown variable or module `foo`",
        2,
        5,
    );
}

#[test]
fn unknown_property_and_method() {
    assert_error(
        "fn f() {\n    let p = self.bogus\n}",
        "unknown property `bogus` on type `entity`",
        2,
        18,
    );
    assert_error(
        "fn f() {\n    let v = vec3(1, 2, 3)\n    v.bogus()\n}",
        "unknown method `bogus` on type `vec3`",
        3,
        7,
    );
    assert_error(
        "fn f() {\n    self.bogus = 1\n}",
        "unknown property `bogus` on type `entity`",
        2,
        10,
    );
    assert_error(
        "fn f() {\n    let n = vec2(1, 2).z\n}",
        "unknown property `z` on type `vec2`",
        2,
        24,
    );
    assert_error(
        "fn f() {\n    let n = 5.len()\n}",
        "unknown method `len` on type `int`",
        2,
        15,
    );
    assert_error(
        "fn f() -> float {\n    return vec3.one().length\n}",
        "`length` is a method of `vec3`; call it with `length()`",
        2,
        23,
    );
    assert_error(
        "fn f() {\n    let p = self.position()\n}",
        "`position` is a property of `entity`, not a method",
        2,
        18,
    );
}

#[test]
fn wrong_arity() {
    assert_error(
        "fn g(a: int) -> int { return a }\nfn f() {\n    g(1, 2)\n}",
        "function `g` expects 1 argument, found 2",
        3,
        5,
    );
    assert_error(
        "fn f() {\n    let v = vec3(1, 2)\n}",
        "function `vec3` expects 3 arguments, found 2",
        2,
        13,
    );
    assert_error(
        "fn f() {\n    let d = vec3.one().dot()\n}",
        "method `dot` expects 1 argument, found 0",
        2,
        13,
    );
    assert_error(
        "fn f() {\n    let k = input.key_down()\n}",
        "function `input.key_down` expects 1 argument, found 0",
        2,
        13,
    );
    assert_error(
        "fn f() {\n    self.apply_force()\n}",
        "method `apply_force` expects 1 argument, found 0",
        2,
        5,
    );
    assert_error(
        "fn f() {\n    let p = math.pi(1)\n}",
        "function `math.pi` expects 0 arguments, found 1",
        2,
        13,
    );
    assert_error(
        "fn f() {\n    let i = int(1, 2)\n}",
        "function `int` expects 1 argument, found 2",
        2,
        13,
    );
}

#[test]
fn mismatched_argument_types() {
    assert_error(
        "fn g(a: int) -> int { return a }\nfn f() {\n    g(\"x\")\n}",
        "mismatched types: expected `int`, found `str`",
        3,
        7,
    );
    assert_error(
        "fn f() {\n    let k = input.key_down(5)\n}",
        "mismatched types: expected `str`, found `int`",
        2,
        28,
    );
    assert_error(
        "fn f() {\n    let v = vec3(1, \"2\", 3)\n}",
        "mismatched types: expected `float`, found `str`",
        2,
        21,
    );
    assert_error(
        "fn f() {\n    let a = [1]\n    a.push(1.5)\n}",
        "mismatched types: expected `int`, found `float`",
        3,
        12,
    );
}

#[test]
fn mismatched_assignment_types() {
    assert_error(
        "fn f() {\n    let a: int = 1.5\n}",
        "mismatched types: expected `int`, found `float`",
        2,
        18,
    );
    assert_error(
        "fn f() {\n    var i = 0\n    i = 2.5\n}",
        "mismatched types: expected `int`, found `float`",
        3,
        9,
    );
    assert_error(
        "fn f() {\n    var i = 1\n    i += 1.5\n}",
        "mismatched types: expected `int`, found `float`",
        3,
        5,
    );
    assert_error(
        "fn f() {\n    var x = 1.0\n    x *= vec3.one()\n}",
        "mismatched types: expected `float`, found `vec3`",
        3,
        5,
    );
    assert_error(
        "fn f() {\n    self.position = 1.0\n}",
        "mismatched types: expected `vec3`, found `float`",
        2,
        21,
    );
    assert_error(
        "var g: str = 1\n",
        "mismatched types: expected `str`, found `int`",
        1,
        14,
    );
    assert_error(
        "fn f() {\n    var s = \"a\"\n    s -= \"b\"\n}",
        "operator `-=` cannot be applied to types `str` and `str`",
        3,
        5,
    );
}

#[test]
fn assignment_to_immutable_places() {
    let d = assert_error(
        "fn f() {\n    let a = 1\n    a = 2\n}",
        "cannot assign to immutable variable `a`",
        3,
        5,
    );
    assert!(d.notes[0].contains("`var`"));
    assert_error(
        "fn f(p: int) {\n    p = 2\n}",
        "cannot assign to parameter `p`",
        2,
        5,
    );
    assert_error(
        "fn f() {\n    for i in 0..3 { i += 1 }\n}",
        "cannot assign to loop variable `i`",
        2,
        21,
    );
    assert_error(
        "fn f() {\n    self = self\n}",
        "cannot assign to `self`",
        2,
        5,
    );
    assert_error(
        "let G = 1\nfn f() {\n    G = 2\n}",
        "cannot assign to immutable variable `G`",
        3,
        5,
    );
    assert_error(
        "fn f() {\n    self.name = \"x\"\n}",
        "property `name` of `entity` is read-only",
        2,
        10,
    );
    assert_error(
        "fn f() {\n    let v = vec3.zero()\n    v.x = 1.0\n}",
        "cannot assign to immutable variable `v`",
        3,
        5,
    );
    assert_error(
        "fn f() {\n    f() = 1\n}",
        "invalid assignment target",
        2,
        5,
    );
    assert_error("fn f() {\n    1 = 2\n}", "invalid assignment target", 2, 5);
}

#[test]
fn return_type_errors() {
    let d = assert_error(
        "fn f() -> int {\n    return 1.5\n}",
        "mismatched types: expected `int`, found `float`",
        2,
        12,
    );
    assert_eq!(
        d.notes,
        vec!["help: convert with `int(x)` (truncates toward zero)".to_string()]
    );
    let d = assert_error(
        "fn f() {\n    return 1\n}",
        "mismatched types: expected `unit`, found `int`",
        2,
        12,
    );
    assert!(d.notes[0].contains("-> int"));
    assert_error(
        "fn f() -> int {\n    return\n}",
        "missing return value: function `f` returns `int`",
        2,
        5,
    );
}

#[test]
fn missing_return_on_some_path() {
    assert_error(
        "fn f(x: bool) -> int {\n    if x { return 1 }\n}",
        "function `f` must return a value of type `int` on all paths",
        1,
        4,
    );
    assert_error(
        "fn f() -> int {\n    while true { break }\n}",
        "function `f` must return a value of type `int` on all paths",
        1,
        4,
    );
    assert_error(
        "fn f() -> int {\n    for i in 0..3 { return i }\n}",
        "must return a value",
        1,
        4,
    );
    // These are all fine.
    compile_ok("fn f(x: bool) -> int {\n    if x { return 1 } else { return 2 }\n}");
    compile_ok(
        "fn f(x: int) -> int {\n    if x > 0 { return 1 } else if x < 0 { return -1 } else { return 0 }\n}",
    );
    compile_ok("fn f() -> int {\n    while true { }\n}");
    compile_ok("fn f() -> int {\n    { return 1 }\n}");
    compile_ok("fn f() -> int {\n    while true { if false { continue }\n return 3 }\n}");
}

#[test]
fn invalid_hook_signatures() {
    assert_error(
        "fn on_update() {\n}",
        "invalid signature for hook `on_update`: expected `fn on_update(float)`, found `fn on_update()`",
        1,
        4,
    );
    assert_error(
        "fn on_collision(other: int) {\n}",
        "expected `fn on_collision(entity)`, found `fn on_collision(int)`",
        1,
        4,
    );
    assert_error(
        "fn on_start() -> int {\n    return 1\n}",
        "found `fn on_start() -> int`",
        1,
        4,
    );
    compile_ok(
        "fn on_update(dt: float) { }\nfn on_collision(other: entity) { }\nfn on_start() { }",
    );
}

#[test]
fn break_and_continue_outside_loop() {
    assert_error("fn f() {\n    break\n}", "`break` outside of a loop", 2, 5);
    assert_error(
        "fn f() {\n    continue\n}",
        "`continue` outside of a loop",
        2,
        5,
    );
}

#[test]
fn non_bool_conditions() {
    let d = assert_error(
        "fn f() {\n    if 1 { }\n}",
        "mismatched types: expected `bool`, found `int`",
        2,
        8,
    );
    assert_eq!(
        d.notes,
        vec![
            "conditions must have type `bool`".to_string(),
            "help: compare explicitly, e.g. `x != 0`".to_string()
        ]
    );
    assert_error(
        "fn f() {\n    while \"x\" { }\n}",
        "mismatched types: expected `bool`, found `str`",
        2,
        11,
    );
    assert_error(
        "fn f() {\n    let b = 1 and true\n}",
        "operator `and` cannot be applied to types `int` and `bool`",
        2,
        13,
    );
}

#[test]
fn operator_type_errors() {
    assert_error(
        "fn f() {\n    let s = \"a\" + 1\n}",
        "operator `+` cannot be applied to types `str` and `int`",
        2,
        13,
    );
    assert_error(
        "fn f() {\n    let s = -true\n}",
        "operator `-` cannot be applied to type `bool`",
        2,
        13,
    );
    assert_error(
        "fn f() {\n    let s = not 1\n}",
        "operator `not` cannot be applied to type `int`",
        2,
        13,
    );
    assert_error(
        "fn f() {\n    let s = [1] == [1]\n}",
        "operator `==` cannot be applied to types `[int]` and `[int]`",
        2,
        13,
    );
    assert_error(
        "fn f() {\n    let s = self == 1\n}",
        "operator `==` cannot be applied to types `entity` and `int`",
        2,
        13,
    );
    assert_error(
        "fn f() {\n    let s = vec3.one() < vec3.one()\n}",
        "operator `<` cannot be applied",
        2,
        13,
    );
    assert_error(
        "fn f() {\n    let q = vec3.one() * quat.identity()\n}",
        "operator `*` cannot be applied to types `vec3` and `quat`",
        2,
        13,
    );
    assert_error(
        "fn f() {\n    let q = 2.0 / vec3.one()\n}",
        "operator `/` cannot be applied to types `float` and `vec3`",
        2,
        13,
    );
}

#[test]
fn indexing_errors() {
    assert_error(
        "fn f() {\n    let a = 1\n    let b = a[0]\n}",
        "cannot index into a value of type `int`",
        3,
        13,
    );
    assert_error(
        "fn f() {\n    let a = [1]\n    let b = a[1.5]\n}",
        "mismatched types: expected `int`, found `float`",
        3,
        15,
    );
}

#[test]
fn array_literal_errors() {
    assert_error(
        "fn f() {\n    let a = []\n}",
        "cannot infer the type of an empty array",
        2,
        13,
    );
    assert_error(
        "fn f() {\n    let a = [1, \"x\"]\n}",
        "mismatched types: expected `int`, found `str`",
        2,
        17,
    );
    compile_ok("fn f() {\n    let a: [str] = []\n    var b: [[int]] = [[], [1]]\n}");
}

#[test]
fn for_loop_errors() {
    let d = assert_error(
        "fn f() {\n    for x in 5 { }\n}",
        "cannot iterate over a value of type `int`",
        2,
        14,
    );
    assert!(d.notes[0].contains("0..n"));
    assert_error(
        "fn f() {\n    for x in 0..2.5 { }\n}",
        "mismatched types: expected `int`, found `float`",
        2,
        17,
    );
}

#[test]
fn duplicate_definitions() {
    assert_error("fn a() { }\nfn a() { }", "duplicate function `a`", 2, 4);
    let d = assert_error(
        "var x = 1\nvar x = 2",
        "duplicate global variable `x`",
        2,
        5,
    );
    assert_eq!(d.notes, vec!["first declared on line 1".to_string()]);
    assert_error(
        "fn f() {\n    let a = 1\n    let a = 2\n}",
        "`a` is already declared in this scope",
        3,
        9,
    );
    assert_error("fn f(a: int, a: int) { }", "duplicate parameter `a`", 1, 14);
    assert_error(
        "var x = 1\nfn x() { }",
        "function `x` conflicts with a global variable",
        2,
        4,
    );
    // Shadowing in a nested scope is allowed.
    compile_ok("fn f() {\n    let a = 1\n    { let a = 2.0 }\n}");
}

#[test]
fn reserved_names() {
    assert_error(
        "fn print() { }",
        "`print` is a builtin function and cannot be redefined",
        1,
        4,
    );
    assert_error(
        "fn host_add() { }",
        "function `host_add` conflicts with a host function",
        1,
        4,
    );
    assert_error(
        "fn f() {\n    let math = 1\n}",
        "`math` is a module name and cannot be used as a variable name",
        2,
        9,
    );
    assert_error(
        "var input = 1",
        "`input` is a module name and cannot be used as a variable name",
        1,
        5,
    );
    assert_error("fn f(world: int) { }", "`world` is a module name", 1, 6);
    assert_error(
        "fn f() {\n    let m = math\n}",
        "`math` is a module, not a value",
        2,
        13,
    );
    // A function named without a call is a function value (§5.10);
    // using it as a number says what it is.
    assert_error(
        "fn g() { }\nfn f() {\n    let m = g + 1\n}",
        "fn()",
        3,
        13,
    );
    assert_error(
        "fn f() {\n    let p = math.pi\n}",
        "`math` is a module; module members must be called, e.g. `math.pi()`",
        2,
        13,
    );
}

#[test]
fn global_errors() {
    let d = assert_error(
        "var a = b\nvar b = 1",
        "global variable `b` is used before its declaration",
        1,
        9,
    );
    assert_eq!(d.notes, vec!["`b` is declared on line 2".to_string()]);
    assert_error(
        "export var r = math.random()",
        "the initializer of exported variable `r` must be a constant expression",
        1,
        16,
    );
    assert_error(
        "export var list: [int] = []",
        "values of type `[int]` cannot be exported",
        1,
        12,
    );
    assert_error("let X: int", "`let` binding `X` must be initialized", 1, 5);
    assert_error(
        "var y",
        "cannot infer the type of `y`; add a type annotation or an initializer",
        1,
        5,
    );
    assert_error(
        "fn f() { }\nvar u = f()",
        "cannot initialize `u` with a value of type `unit`",
        2,
        9,
    );
    // Constant expressions are fine for exports.
    compile_ok(
        "export var a = -2 * 3 + 1\nexport var v = vec3(1, 2, 3) * 2\nexport var q = quat.identity()\nexport var p = math.pi() / 2",
    );
}

#[test]
fn type_annotation_errors() {
    assert_error(
        "fn f() {\n    let a: foo = 1\n}",
        "unknown type `foo`",
        2,
        12,
    );
    assert_error("fn f(a: [unit]) { }", "arrays cannot contain `unit`", 1, 10);
    assert_error(
        "fn f(a: unit) { }",
        "variables and parameters cannot have type `unit`",
        1,
        9,
    );
    assert_error("fn f() -> nope { }", "unknown type `nope`", 1, 11);
}

#[test]
fn local_binding_errors() {
    assert_error(
        "fn f() {\n    let a\n}",
        "`let` binding `a` must be initialized",
        2,
        9,
    );
    assert_error(
        "fn f() {\n    var a\n}",
        "cannot infer the type of `a`",
        2,
        9,
    );
    assert_error(
        "fn f() {\n    let x = print(\"a\")\n}",
        "cannot initialize `x` with a value of type `unit`",
        2,
        13,
    );
    assert_error(
        "fn g() { }\nfn f() {\n    print(g())\n}",
        "cannot print a value of type `unit`",
        3,
        11,
    );
}

#[test]
fn conversion_errors() {
    assert_error(
        "fn f() {\n    let i = int(vec3.one())\n}",
        "cannot convert a value of type `vec3` to `int`",
        2,
        17,
    );
    assert_error(
        "fn f() {\n    let i = float(self)\n}",
        "cannot convert a value of type `entity` to `float`",
        2,
        19,
    );
}

#[test]
fn reports_many_errors_in_one_pass_sorted_by_position() {
    let src = "fn f() {\n    let a = nope1\n    let b: int = \"s\"\n    undefined_fn()\n}\nfn g() -> int {\n}\nfn on_update() { }\n";
    let diags = compile_errs(src);
    let errors: Vec<_> = diags.iter().filter(|d| d.is_error()).collect();
    assert_eq!(errors.len(), 5, "{diags:#?}");
    let lines: Vec<u32> = errors.iter().map(|d| d.span.line).collect();
    assert_eq!(lines, vec![2, 3, 4, 6, 8]);
}

#[test]
fn errors_do_not_cascade_from_poisoned_values() {
    // `a` has an unknown type; its uses must not produce follow-up errors.
    let diags = compile_errs(
        "fn f() {\n    let a = nope\n    let b = a + 1\n    a.foo()\n    let c = a.x\n}",
    );
    assert_eq!(
        diags.iter().filter(|d| d.is_error()).count(),
        1,
        "{diags:#?}"
    );
}

#[test]
fn warnings_do_not_fail_compilation() {
    let m = compile_ok("fn f() -> int {\n    return 1\n    let _x = 2\n}\nfn g() {\n    1 + 2\n}");
    let w = m.warnings();
    assert_eq!(w.len(), 2, "{w:#?}");
    assert!(w.iter().all(|d| d.severity == Severity::Warning));
    assert_eq!(w[0].message, "unreachable code");
    assert_eq!((w[0].span.line, w[0].span.col), (3, 5));
    assert_eq!(w[1].message, "unused expression result");
    let m = compile_ok("fn g(a: int) {\n    a == 1\n}");
    assert!(m.warnings()[0].notes[0].contains("did you mean"));
}

/// Calls whose result is optional to use (a coroutine handle, `wait`, a
/// popped element, a script function's result) are valid statements, as
/// in C# and GDScript; only value-only expressions are flagged.
#[test]
fn calls_used_as_statements_are_not_unused_results() {
    let src = "fn die_slowly() {\n    wait(0.05)\n    wait_frames(1)\n    wait_until(true)\n}\nfn score() -> int {\n    return 1\n}\nfn f() {\n    start(die_slowly)\n    let c = start(die_slowly)\n    c.stop()\n    c.running()\n    score()\n    var a = [1, 2]\n    a.pop()\n    let m: {str: int} = {}\n    m.remove(\"x\")\n    a.len() > 0 and m.remove(\"y\")\n}";
    let m = compile_ok(src);
    assert!(m.warnings().is_empty(), "{:#?}", m.warnings());
    // Value-only expressions are still mistakes.
    let m = compile_ok("fn f(a: int) {\n    a + 1\n    a > 0 and a < 3\n}");
    let w = m.warnings();
    assert_eq!(w.len(), 2, "{w:#?}");
    assert!(w.iter().all(|d| d.message == "unused expression result"));
}

#[test]
fn unused_variables_are_warned_with_a_quick_fix() {
    let src = "fn f(unused_param: int) {\n    let a = 1\n    var b = 2\n    b += 1\n    let _c = 3\n    for i in 0..3 {\n        print(a)\n    }\n}";
    let m = compile_ok(src);
    let w = m.warnings();
    let names: Vec<&str> = w.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(names, ["unused variable `i`"], "{w:#?}");
    assert_eq!(w[0].suggestion.as_deref(), Some("_i"));
    assert_eq!((w[0].span.line, w[0].span.col), (6, 9));
    // Pattern bindings too; not while the file has errors.
    let m = compile_ok(
        "enum E { A(int) }\nfn f(e: E) {\n    match e {\n        A(n) => print(1),\n    }\n}",
    );
    assert_eq!(m.warnings()[0].message, "unused variable `n`");
    let d = compile_errs("fn f() {\n    let a = 1\n    nope()\n}");
    assert!(d.iter().all(|d| !d.message.starts_with("unused")), "{d:#?}");
}

#[test]
fn unused_variables_are_faded_and_removable_when_that_changes_nothing() {
    let src = "fn g() -> int {\n    return 1\n}\nfn f(xs: [int]) {\n    let a = xs[0] * 2 + xs.len()\n    let b = g()\n    var c: int\n    for i in 0..3 {\n    }\n}";
    let m = compile_ok(src);
    let w = m.warnings();
    let names: Vec<&str> = w.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(
        names,
        [
            "unused variable `a`",
            "unused variable `b`",
            "unused variable `c`",
            "unused variable `i`"
        ],
        "{w:#?}"
    );
    assert!(w.iter().all(|d| d.unnecessary));
    let removal = |n: &str| {
        w.iter()
            .find(|d| d.message.contains(&format!("`{n}`")))
            .unwrap()
            .removal
            .map(|s| &src[s.start as usize..s.end as usize])
    };
    assert_eq!(removal("a"), Some("let a = xs[0] * 2 + xs.len()"));
    assert_eq!(removal("b"), None, "calling `g` could matter");
    assert_eq!(removal("c"), Some("var c: int"));
    assert_eq!(removal("i"), None, "a loop variable is not a statement");
}

#[test]
fn dropped_results_of_pure_calls_are_warned() {
    let m = compile_ok(
        "fn f(v: vec3, s: str) {\n    v.normalized()\n    s.to_upper()\n    let a = [1]\n    a.push(2)\n}",
    );
    let w: Vec<&str> = m.warnings().iter().map(|d| d.message.as_str()).collect();
    assert_eq!(
        w,
        [
            "unused result of `normalized()`: the call changes nothing",
            "unused result of `to_upper()`: the call changes nothing"
        ]
    );
}

#[test]
fn warnings_are_included_with_errors() {
    let diags = compile_errs("fn f() {\n    return\n    let x = nope\n}");
    assert!(diags.iter().any(|d| d.severity == Severity::Warning));
    assert!(diags.iter().any(|d| d.is_error()));
}
