//! Diagnostics: "did you mean" suggestions and hints for common mistakes,
//! with exact line/column spans.

mod common;

use common::*;
use spark::Severity;

/// Asserts an error at `line:col` whose notes contain `help`.
#[track_caller]
fn assert_help(src: &str, needle: &str, line: u32, col: u32, help: &str) {
    let d = assert_error(src, needle, line, col);
    assert!(
        d.notes.iter().any(|n| n.contains(help)),
        "no note containing {help:?} in {:?}",
        d.notes
    );
}

#[test]
fn suggests_variables_functions_and_modules() {
    assert_help(
        "fn f() {\n    let speed = 1.0\n    let x = sped * 2.0\n}",
        "unknown variable `sped`",
        3,
        13,
        "did you mean `speed`?",
    );
    assert_help(
        "var health = 3\nfn f() {\n    healht = 2\n}",
        "unknown variable `healht`",
        3,
        5,
        "did you mean `health`?",
    );
    assert_help(
        "fn jump() { }\nfn f() {\n    jmup()\n}",
        "unknown function `jmup`",
        3,
        5,
        "did you mean `jump`?",
    );
    assert_help(
        "fn f() {\n    prnt(1)\n}",
        "unknown function `prnt`",
        2,
        5,
        "did you mean `print`?",
    );
    assert_help(
        "fn f() -> float {\n    return math.sqr(2.0)\n}",
        "unknown function `sqr` in module `math`",
        2,
        17,
        "did you mean `sqrt`?",
    );
    assert_help(
        "fn f() -> bool {\n    return input.key_dwn(\"W\")\n}",
        "unknown function `key_dwn` in module `input`",
        2,
        18,
        "did you mean `key_down`?",
    );
    assert_help(
        "fn f() -> float {\n    return mth.sqrt(2.0)\n}",
        "unknown variable or module `mth`",
        2,
        12,
        "did you mean `math`?",
    );
}

#[test]
fn suggests_properties_and_methods() {
    assert_help(
        "fn f() {\n    self.positon.y = 1.0\n}",
        "unknown property `positon` on type `entity`",
        2,
        10,
        "did you mean `position`?",
    );
    assert_help(
        "fn f() -> vec3 {\n    return self.rotaton * vec3.up()\n}",
        "unknown property `rotaton` on type `entity`",
        2,
        17,
        "did you mean `rotation`?",
    );
    assert_help(
        "fn f() {\n    self.aply_force(vec3.up())\n}",
        "unknown method `aply_force` on type `entity`",
        2,
        10,
        "did you mean `apply_force`?",
    );
    assert_help(
        "fn f() -> float {\n    return vec3.one().lenght()\n}",
        "unknown method `lenght` on type `vec3`",
        2,
        23,
        "did you mean `length`?",
    );
    assert_help(
        "fn f() -> float {\n    let v = vec2(1, 2)\n    return v.z\n}",
        "unknown property `z` on type `vec2`",
        3,
        14,
        "did you mean `x`?",
    );
}

#[test]
fn suggests_types() {
    assert_help(
        "var s: string",
        "unknown type `string`",
        1,
        8,
        "did you mean `str`?",
    );
    assert_help(
        "fn f(v: Vector3) { }",
        "unknown type `Vector3`",
        1,
        9,
        "did you mean `vec3`?",
    );
    assert_help(
        "struct Enemy { hp: int }\nvar e: Enmy",
        "unknown type `Enmy`",
        2,
        8,
        "did you mean `Enemy`?",
    );
    assert_help(
        "struct Enemy { hp: int }\nfn f() { let e = Enmy { hp: 1 } }",
        "unknown struct `Enmy`",
        2,
        18,
        "did you mean `Enemy`?",
    );
}

#[test]
fn hints_for_common_mistakes() {
    assert_help(
        "fn f() -> str {\n    let score = 3\n    return \"score: \" + score\n}",
        "operator `+` cannot be applied to types `str` and `int`",
        3,
        12,
        "str(...)",
    );
    assert_help(
        "fn f() -> int {\n    return 2.5\n}",
        "mismatched types: expected `int`, found `float`",
        2,
        12,
        "int(x)",
    );
    assert_help(
        "fn f() {\n    let s: str = 3\n}",
        "mismatched types: expected `str`, found `int`",
        2,
        18,
        "str(x)",
    );
    assert_help(
        "fn f() {\n    if self { }\n}",
        "mismatched types: expected `bool`, found `entity`",
        2,
        8,
        "e.valid()",
    );
    assert_help(
        "fn f() {\n    let a = 1\n    if a = 2 { }\n}",
        "expected `{`, found `=`",
        3,
        10,
        "use `==` to compare",
    );
    assert_help(
        "fn f() {\n    let e = null\n}",
        "unknown variable `null`",
        2,
        13,
        "no null value",
    );
    assert_help(
        "fn f() {\n    let e = this\n}",
        "unknown variable `this`",
        2,
        13,
        "did you mean `self`?",
    );
    assert_help(
        "fn f() -> int {\n    let xs = [1]\n    return len(xs)\n}",
        "unknown function `len`",
        3,
        12,
        "x.len()",
    );
}

#[test]
fn hook_typos_are_warned() {
    let m = compile_ok("fn on_udpate(dt: float) { }\nfn on_custom() { }");
    let warnings: Vec<_> = m
        .warnings()
        .iter()
        .filter(|w| w.severity == Severity::Warning)
        .collect();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0]
            .message
            .contains("`on_udpate` is not a lifecycle hook, so the engine never calls it; did you mean `on_update`?")
    );
    assert_eq!((warnings[0].span.line, warnings[0].span.col), (1, 4));
}

#[test]
fn help_notes_render_as_help() {
    let src = "fn f() {\n    let speed = 1.0\n    let x = sped\n}";
    let d = compile_errs(src);
    let text = spark::render_all(&d, src, "t.spk");
    assert!(text.contains("= help: did you mean `speed`?"), "{text}");
}

#[test]
fn no_suggestion_for_unrelated_names() {
    let d = assert_error(
        "fn f() {\n    let speed = 1.0\n    let x = zebra\n}",
        "unknown variable `zebra`",
        3,
        13,
    );
    assert!(d.notes.is_empty(), "{:?}", d.notes);
}
