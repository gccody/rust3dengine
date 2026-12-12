//! Diagnostics: "did you mean" suggestions and hints for common mistakes,
//! with exact line/column spans.

mod common;

use common::*;
use spark::{Diagnostic, Severity};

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
fn callback_functions_are_not_hook_typos() {
    let (mut reg, _) = registry();
    reg.callback_function("on_net_message").unwrap();
    assert!(
        reg.callback_function("on_net_message").is_err(),
        "declared twice"
    );
    assert!(
        reg.callback_function("on_update").is_err(),
        "a hook already"
    );
    let warnings = |src: &str| -> Vec<String> {
        let m = spark::compile(src, "test.spark", &reg).unwrap();
        m.warnings()
            .iter()
            .filter(|w| w.severity == Severity::Warning)
            .map(|w| w.message.clone())
            .collect()
    };
    assert!(warnings("fn on_net_message(from: int, msg: str) { }").is_empty());
    let typo = warnings("fn on_net_mesage(from: int, msg: str) { }");
    assert_eq!(typo.len(), 1, "{typo:?}");
    assert!(
        typo[0].contains("did you mean `on_net_message`?"),
        "{typo:?}"
    );
}

#[test]
fn locals_shadowing_script_variables_are_warned() {
    let src = "var dead: bool = false\nlet LIMIT: int = 3\n\
               fn on_hit() {\n    var dead = true\n    print(dead)\n}\n\
               fn on_update(dt: float) {\n    let LIMIT = 4\n    print(LIMIT)\n    dead = true\n}\n\
               fn set_dead(dead: bool) { print(dead) }\n\
               fn quiet() {\n    let _dead = 1\n    print(_dead)\n}\n";
    let m = compile_ok(src);
    let warnings: Vec<_> = m
        .warnings()
        .iter()
        .filter(|w| w.severity == Severity::Warning)
        .collect();
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert_eq!(
        warnings[0].message,
        "local variable `dead` shadows the script's `var dead` (line 1)"
    );
    assert_eq!((warnings[0].span.line, warnings[0].span.col), (4, 9));
    assert!(
        warnings[0].notes.iter().any(|n| n.contains("drop `var`")),
        "{:?}",
        warnings[0].notes
    );
    assert_eq!(
        warnings[1].message,
        "local variable `LIMIT` shadows the script's `let LIMIT` (line 2)"
    );
    // Parameters and `_` names are not warned; the plain assignment in
    // `on_update` changes the script variable and is fine.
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

/// Compiles a program made of `main.spk` and the given modules and returns
/// its rendered diagnostics (panics if it compiles).
fn render_program(src: &str, modules: &[(&str, &str)]) -> String {
    let (reg, _) = registry();
    let mut files = spark::SourceMap::new();
    for (path, text) in modules {
        files = files.with(*path, *text);
    }
    match spark::compile_with_imports(src, "scripts/main.spk", &reg, &mut files) {
        Ok(_) => panic!("expected an error:\n{src}"),
        Err(d) => spark::render_all(&d, src, "main.spk"),
    }
}

/// Asserts the complete rendered output, so that no follow-on error can
/// slip in unnoticed.
#[track_caller]
fn snapshot(src: &str, expected: &str) {
    let d = compile_errs(src);
    assert_eq!(spark::render_all(&d, src, "t.spk"), expected);
}

const UTIL: &str =
    "const MAX = 10\nstruct P { x: float }\nfn clamp01(v: float) -> float { return v }\n";

#[test]
fn imported_names_need_their_module_prefix() {
    for (src, line, col, name) in [
        (
            "fn f() -> float { return clamp01(1.0) }",
            2,
            26,
            "util.clamp01",
        ),
        ("fn f() { let p = P { x: 1.0 } }", 2, 18, "util.P"),
        ("fn f() -> int { return MAX }", 2, 24, "util.MAX"),
        ("var p: P", 2, 8, "util.P"),
    ] {
        let src = format!("import \"scripts/util.spk\"\n{src}");
        let out = render_program(&src, &[("scripts/util.spk", UTIL)]);
        assert!(out.contains(&format!("main.spk:{line}:{col}\n")), "{out}");
        assert!(
            out.contains(&format!(
                "= help: did you mean `{name}`? Imported names need their module prefix"
            )),
            "{out}"
        );
        assert_eq!(out.matches("error").count(), 1, "{out}");
    }
}

#[test]
fn missing_imports_are_named() {
    let modules = [
        ("lib/base.spk", "fn twice(n: int) -> int { return n * 2 }"),
        (
            "lib/a.spk",
            "import \"lib/base.spk\"\nfn a(n: int) -> int { return base.twice(n) }",
        ),
    ];
    let out = render_program(
        "import \"lib/a.spk\"\nfn f() -> int { return base.twice(1) }",
        &modules,
    );
    assert!(
        out.contains(
            "= help: module `base` is not imported by this script; add `import \"lib/base.spk\"`"
        ),
        "{out}"
    );
    assert!(!out.contains("did you mean"), "{out}");
    let out = render_program("fn f() -> int { return zork.twice(1) }", &[]);
    assert!(
        out.contains(
            "= help: if `zork` is a script, import it with its path in the project: `import \"scripts/zork.spk\"`"
        ),
        "{out}"
    );
}

#[test]
fn a_broken_module_is_listed_once() {
    let modules = [
        ("lib/broken.spk", "fn x( { }"),
        ("lib/b1.spk", "import \"lib/broken.spk\"\nfn b1() { }"),
        ("lib/b2.spk", "import \"lib/broken.spk\"\nfn b2() { }"),
    ];
    let out = render_program(
        "import \"lib/b1.spk\"\nimport \"lib/b2.spk\"\nfn f() { }",
        &modules,
    );
    assert_eq!(out.matches("expected parameter name").count(), 1, "{out}");
    assert!(
        out.contains("imported module `lib/b2.spk` has an error"),
        "{out}"
    );
    assert!(
        out.contains("= note: it imports `lib/broken.spk`, whose errors are listed above"),
        "{out}"
    );
}

#[test]
fn types_with_the_same_name_are_qualified() {
    let out = render_program(
        "import \"scripts/util.spk\"\nimport \"scripts/other.spk\"\nfn f() { var a: util.P = other.P { } }",
        &[
            ("scripts/util.spk", UTIL),
            ("scripts/other.spk", "struct P { y: int }"),
        ],
    );
    assert!(
        out.contains("mismatched types: expected `util.P`, found `other.P`"),
        "{out}"
    );
}

#[test]
fn variants_written_without_their_enum() {
    assert_help(
        "enum S { Idle, Chase }\nvar s = S.Idle\nfn f() { s = Chase }",
        "unknown variable `Chase`",
        3,
        14,
        "did you mean `S.Chase`?",
    );
}

#[test]
fn struct_literals_in_conditions_need_parentheses() {
    snapshot(
        "struct P { x: int }\nfn f() -> int {\n    let p = P { }\n    if p == P { x: 0 } { return 1 }\n    return 0\n}",
        "error: struct literals in a condition must be written in parentheses\n --> t.spk:4:15\n  |\n4 |     if p == P { x: 0 } { return 1 }\n  |               ^\n  = help: `{` after a name here starts the block; write `if (p == P { x: 0 }) { ... }`\n",
    );
    compile_ok(
        "struct P { x: int }\nfn f() -> int {\n    let p = P { }\n    if (p == P { x: 0 }) { return 1 }\n    while p.x > 0 { }\n    return 0\n}",
    );
}

#[test]
fn no_follow_on_errors() {
    // A bad pattern: no "must return a value on all paths".
    snapshot(
        "enum E { A, B }\nfn f(e: E) -> int { match e { A => return 1, Q => return 2 } }",
        "error: enum `E` has no variant `Q`\n --> t.spk:2:46\n  |\n2 | fn f(e: E) -> int { match e { A => return 1, Q => return 2 } }\n  |                                              ^\n  = help: did you mean `A`?\n",
    );
    // A constant used before its declaration: no wrong suggestion.
    snapshot(
        "const A = B + 1\nconst B = 2\nconst C = 3\nfn f() -> int { return A }",
        "error: constant `B` is used before its declaration\n --> t.spk:1:11\n  |\n1 | const A = B + 1\n  |           ^\n  = note: constants are evaluated in source order; move the declaration up\n",
    );
    for src in [
        // An invalid map key or element type: no "cannot infer the type
        // of an empty map".
        "struct P { x: int }\nfn f() { var m: {P: int} = {} }",
        "struct P { x: int }\nvar m: {P: int} = {}",
        "fn f() { var a: [Nope] = [] }",
        // A constant that failed: its uses are not reported again.
        "struct B { items: [int] }\nconst C = B { }\nfn f() { let a = C\n let b = C }",
        // A duplicate function still checks its body against its
        // signature.
        "fn g() -> int { return 1 }\nfn g() -> int { return 2 }",
    ] {
        let d = compile_errs(src);
        assert_eq!(d.len(), 1, "{}", spark::render_all(&d, src, "t.spk"));
    }
    // A method named like a field: no false "has no return type".
    snapshot(
        "struct C { len: int\n fn len() -> int { return 1 } }",
        "error: method `len` has the same name as a field of `C`\n --> t.spk:2:5\n  |\n2 |  fn len() -> int { return 1 } }\n  |     ^^^\n",
    );
}

#[test]
fn incomparable_structs_name_the_field() {
    assert_help(
        "struct Inner { tags: {str: int} }\nstruct Bag { n: int, inner: Inner }\nfn f() -> bool { return Bag { } == Bag { } }",
        "operator `==` cannot be applied to types `Bag` and `Bag`",
        3,
        25,
        "`Bag` cannot be compared because `inner.tags` has type `{str: int}`",
    );
}

#[test]
fn struct_types_have_no_constructors() {
    assert_help(
        "struct P { x: int }\nfn f() { let p = P.new(3) }",
        "`P` is a struct type; methods are called on values",
        2,
        18,
        "Spark has no constructors; create a value with a struct literal: `P { x: ... }`",
    );
    assert_help(
        "struct P { x: int\n fn get() -> int { return 1 } }\nfn f() { let p = P.get() }",
        "`P` is a struct type; methods are called on values",
        3,
        18,
        "`get` is a method: create a value with `P { x: ... }` and call `value.get(...)`",
    );
    assert_help(
        "struct P { x: int }\nfn f() { let p = P.zap() }",
        "`P` is a struct type; methods are called on values",
        2,
        18,
        "`P` has no method `zap`",
    );
}

#[test]
fn deeply_nested_format_strings_report_one_error() {
    let src = format!(
        "fn f() -> str {{ return {}1{} }}",
        "f\"{".repeat(9),
        "}\"".repeat(9)
    );
    let d = compile_errs(&src);
    assert_eq!(d.len(), 1, "{}", spark::render_all(&d, &src, "t.spk"));
    assert_eq!(
        d[0].message,
        "format strings are nested too deeply (the limit is 8 levels)"
    );
}

#[test]
fn unreachable_literal_patterns_are_shown_as_written() {
    let m = compile_ok(
        "fn f(n: int, s: str) {\n match n { 1 => { }, 1 => { }, _ => { } }\n match s { \"a\" => { }, \"a\" => { }, _ => { } }\n}",
    );
    let msgs: Vec<&str> = m.warnings().iter().map(|w| w.message.as_str()).collect();
    assert_eq!(
        msgs,
        [
            "unreachable pattern: `1` is already covered",
            "unreachable pattern: `\"a\"` is already covered"
        ]
    );
}

#[test]
fn method_suggestions_fit_the_element_type() {
    // `join` exists on `[str]` only.
    let d = assert_error(
        "fn f() {\n let xs = [1, 2]\n xs.jion(\",\")\n}",
        "unknown method `jion` on type `[int]`",
        3,
        5,
    );
    assert!(
        !d.notes.iter().any(|n| n.contains("`join`")),
        "{:?}",
        d.notes
    );
    assert_help(
        "fn f() {\n let xs = [\"a\"]\n let s = xs.jion(\",\")\n}",
        "unknown method `jion` on type `[str]`",
        3,
        13,
        "did you mean `join`?",
    );
}

/// Applies the first diagnostic's quick fix to `src`.
fn apply_fix(src: &str, d: &Diagnostic) -> String {
    let fix = d.suggestion.as_deref().expect("a quick fix");
    let (start, end) = (d.span.start as usize, d.span.end as usize);
    format!("{}{fix}{}", &src[..start], &src[end..])
}

#[test]
fn suggestions_replace_exactly_the_misspelt_name() {
    // Every kind of unknown name: the span covers the typo and the
    // replacement makes the program compile.
    for (src, typo, fix) in [
        ("var s: strng = \"a\"", "strng", "str"),
        ("var s: string = \"a\"", "string", "str"),
        (
            "fn f() { let a: Vector3 = vec3(0, 0, 0) }",
            "Vector3",
            "vec3",
        ),
        ("fn show(t: str) { }\nfn f() { shw(\"x\") }", "shw", "show"),
        (
            "fn f() { self.positon = vec3(0, 0, 0) }",
            "positon",
            "position",
        ),
        ("fn f() { let speed = 1.0\n print(sped) }", "sped", "speed"),
        ("fn f() { print(math.sqr(2.0)) }", "sqr", "sqrt"),
        (
            "fn f() { print(vec3(1, 2, 3).lenght()) }",
            "lenght",
            "length",
        ),
        ("fn f() { mth.sqrt(1.0) }", "mth", "math"),
        (
            "struct P { hp: int = 1 }\nfn f() { let p = P {}\n print(p.hpp) }",
            "hpp",
            "hp",
        ),
        (
            "struct P { hp: int = 1 }\nfn f() { let p = P { hpp: 2 } }",
            "hpp",
            "hp",
        ),
        (
            "enum C { Red, Green }\nfn f() { let c = C.Rd }",
            "Rd",
            "Red",
        ),
    ] {
        let errs = compile_errs(src);
        assert_eq!(errs.len(), 1, "{src}: {errs:?}");
        let d = &errs[0];
        assert_eq!(
            &src[d.span.start as usize..d.span.end as usize],
            typo,
            "{src}"
        );
        assert_eq!(d.suggestion.as_deref(), Some(fix), "{src}");
        let fixed = apply_fix(src, d);
        compile_ok(&fixed);
    }
}

#[test]
fn unrelated_names_offer_no_quick_fix() {
    let errs = compile_errs("fn f() { print(zzqqxx) }");
    assert_eq!(errs.len(), 1);
    assert_eq!(errs[0].suggestion, None);
    // Hints that are not a replacement (the `null` advice) offer none either.
    let errs = compile_errs("fn f() { let e = null }");
    assert!(errs.iter().all(|d| d.suggestion.is_none()), "{errs:?}");
}

#[test]
fn hook_typo_warnings_offer_the_hook_name() {
    let src = "fn on_udpate(dt: float) { }";
    let m = compile_ok(src);
    let w = &m.warnings()[0];
    assert_eq!(
        &src[w.span.start as usize..w.span.end as usize],
        "on_udpate"
    );
    assert_eq!(w.suggestion.as_deref(), Some("on_update"));
}

#[test]
fn imported_names_get_their_prefix_as_quick_fix() {
    let (reg, _) = registry();
    let src = "import \"scripts/util.spk\"\nfn f() -> float { return clamp01(1.0) }";
    let mut files = spark::SourceMap::new().with("scripts/util.spk", UTIL);
    let errs = match spark::compile_with_imports(src, "scripts/main.spk", &reg, &mut files) {
        Ok(_) => panic!("expected an error"),
        Err(d) => d,
    };
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(errs[0].suggestion.as_deref(), Some("util.clamp01"));
    let fixed = apply_fix(src, &errs[0]);
    let mut files = spark::SourceMap::new().with("scripts/util.spk", UTIL);
    assert!(spark::compile_with_imports(&fixed, "scripts/main.spk", &reg, &mut files).is_ok());
}

#[test]
fn format_strings_take_plain_quotes_inside_interpolations() {
    // Python 3.12 style: the quotes inside `{}` are the expression's own.
    assert_eq!(
        eval_str(r#"f"Sword: { {"sword": 3}["sword"] } / {"a" + "b"}""#),
        "Sword: 3 / ab"
    );
    // Escaped quotes there (a C#/JSON habit) are exactly one error that
    // says how to write it, at the backslash, with nothing cascading.
    let src = "var items: {str: int} = {}\nfn f() -> str {\n    return f\"Sword: {items[\\\"sword\\\"]}\"\n}\nfn g() -> int {\n    return 1\n}";
    let d = compile_errs(src);
    assert_eq!(d.len(), 1, "{d:?}");
    assert!(
        d[0].message.contains("need no backslash"),
        "{}",
        d[0].message
    );
    assert_eq!((d[0].span.line, d[0].span.col), (3, 28));
}
