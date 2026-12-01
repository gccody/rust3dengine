//! Enums and `match`: construction, payloads, bindings, exhaustiveness,
//! unreachable patterns, matches on values, methods and printing.

mod common;

use common::*;
use spark::Value;

const STATE: &str = "enum State {\n    Idle\n    Chase(entity)\n    Attack(entity, float)\n}\n";

fn with_state(body: &str) -> String {
    format!("{STATE}{body}")
}

#[test]
fn construction_printing_and_equality() {
    let mut h = Harness::new(&with_state(
        "fn f() -> str {\n let a = State.Idle\n let b = State.Attack(self, 2)\n return str(a) + \" \" + str(b) + \" \" + str(a == State.Idle) + \" \" + str(b == State.Attack(self, 2.0)) + \" \" + str(b != State.Chase(self))\n}",
    ));
    assert_eq!(
        h.call_ok("f", &[]),
        Value::str("State.Idle State.Attack(entity(1), 2.0) true true true")
    );
}

#[test]
fn or_patterns_bind_values_from_each_alternative() {
    // `x` is the first payload of `A` but the second of `B`: each tag
    // loads its own field.
    let src = "enum E {\n A(int)\n B(str, int)\n C(int, int)\n D\n}\n\
        fn pick(e: E) -> int {\n match e {\n  A(x) | B(_, x) => return x\n  C(x, y) | C(y, x) => return x * 10 + y\n  D => return -1\n }\n}\n\
        fn f() -> str { return f\"{pick(E.A(4))} {pick(E.B(\"q\", 7))} {pick(E.C(1, 2))} {pick(E.D)}\" }";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("f", &[]), Value::str("4 7 12 -1"));
    // Without a return in every arm the bindings stay usable after `|`.
    let src = "enum E { A(float), B(float), C }\n\
        fn g(e: E) -> float {\n var r = 0.0\n match e {\n  A(v) | B(v) => r = v * 2.0\n  C => { }\n }\n return r\n}\n\
        fn f() -> float { return g(E.A(1.5)) + g(E.B(2.0)) + g(E.C) }";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("f", &[]), Value::Float(7.0));
}

#[test]
fn match_with_bindings_and_or_patterns() {
    let src = with_state(
        "fn describe(s: State) -> str {\n match s {\n  State.Idle => { return \"idle\" }\n  Chase(t) => return \"chase \" + str(t)\n  State.Attack(_, dmg) => { return \"attack \" + str(dmg) }\n }\n}\n\
         fn code(s: State) -> int {\n var c = 0\n match s {\n  Idle | Chase => c = 1,\n  _ => c = 2,\n }\n return c\n}\n\
         fn f() -> str { return describe(State.Idle) + \"|\" + describe(State.Chase(self)) + \"|\" + describe(State.Attack(self, 1.5)) + \"|\" + str(code(State.Chase(self))) + str(code(State.Attack(self, 0.0))) }",
    );
    let mut h = Harness::new(&src);
    assert_eq!(
        h.call_ok("f", &[]),
        Value::str("idle|chase entity(1)|attack 1.5|12")
    );
}

#[test]
fn match_on_values() {
    let src = "fn grade(n: int) -> str {\n match n {\n  0 => return \"zero\"\n  1 | 2 | 3 => return \"few\"\n  -1 => return \"minus\"\n  100000 => return \"big\"\n  _ => return \"many\"\n }\n}\n\
               fn word(s: str) -> int {\n match s {\n  \"a\" => return 1\n  \"b\" | \"c\" => return 2\n  _ => return 0\n }\n}\n\
               fn flag(b: bool) -> int {\n match b {\n  true => return 1\n  false => return 0\n }\n}\n\
               fn f() -> str { return grade(0) + grade(2) + grade(-1) + grade(100000) + grade(7) + str(word(\"c\")) + str(word(\"z\")) + str(flag(true)) }";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("f", &[]), Value::str("zerofewminusbigmany201"));
}

#[test]
fn enum_methods_and_globals() {
    let src = "enum Dir { N, E, S, W\n fn turn() -> Dir { match this { N => return Dir.E\n E => return Dir.S\n S => return Dir.W\n W => return Dir.N } }\n fn name() -> str { return str(this) } }\n\
               var d = Dir.N\nvar history: [Dir]\n\
               fn step() { history.push(d)\n d = d.turn() }\nfn f() -> str { return d.name() + \" \" + str(history) }";
    let mut h = Harness::new(src);
    for _ in 0..5 {
        h.call_ok("step", &[]);
    }
    assert_eq!(
        h.call_ok("f", &[]),
        Value::str("Dir.E [Dir.N, Dir.E, Dir.S, Dir.W, Dir.N]")
    );
}

#[test]
fn default_value_is_the_first_variant() {
    let src = "enum Hit { Miss, Damage(int, [str]) }\nfn f() -> str {\n var a: Hit\n var b = Hit.Damage(3, [\"x\"])\n return str(a) + \" \" + str(b)\n}";
    let mut h = Harness::new(src);
    assert_eq!(
        h.call_ok("f", &[]),
        Value::str("Hit.Miss Hit.Damage(3, [\"x\"])")
    );
}

#[test]
fn match_that_returns_on_every_arm_diverges() {
    // No "must return a value on all paths" error: the match is exhaustive
    // and every arm returns.
    compile_ok(&with_state(
        "fn f(s: State) -> int {\n match s {\n  Idle => return 0\n  Chase(_) => return 1\n  Attack(_, _) => return 2\n }\n}",
    ));
}

#[test]
fn non_exhaustive_matches_are_errors() {
    let d = assert_error(
        &with_state("fn f(s: State) {\n match s {\n  Idle => { }\n }\n}"),
        "non-exhaustive match on `State`: variants `Chase`, `Attack` not covered",
        7,
        2,
    );
    assert!(
        d.notes.iter().any(|n| n.contains("State.Chase(_) => { }")),
        "{d:?}"
    );
    assert_error(
        "fn f(n: int) {\n match n {\n  1 => { }\n }\n}",
        "non-exhaustive match: a `int` can have any value",
        2,
        2,
    );
    assert_error(
        "fn f(b: bool) {\n match b {\n  true => { }\n }\n}",
        "non-exhaustive match: `false` not covered",
        2,
        2,
    );
}

#[test]
fn unreachable_patterns_are_warned() {
    let m = compile_ok(&with_state(
        "fn f(s: State) {\n match s {\n  Idle => { }\n  _ => { }\n  Chase(_) => { }\n }\n match 3 {\n  1 => { }\n  1 => { }\n  _ => { }\n }\n match s {\n  Idle | Idle => { }\n  _ => { }\n }\n}",
    ));
    let msgs: Vec<&str> = m.warnings().iter().map(|w| w.message.as_str()).collect();
    assert!(
        msgs.iter()
            .any(|m| m.contains("`_` above already matches everything")),
        "{msgs:?}"
    );
    assert!(
        msgs.contains(&"unreachable pattern: `1` is already covered"),
        "{msgs:?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("variant `Idle` is already covered")),
        "{msgs:?}"
    );
}

#[test]
fn pattern_errors() {
    let d = assert_error(
        &with_state("fn f(s: State) {\n match s {\n  Idel => { }\n  _ => { }\n }\n}"),
        "enum `State` has no variant `Idel`",
        8,
        3,
    );
    assert!(d.notes.iter().any(|n| n.contains("did you mean `Idle`?")));
    assert_error(
        &with_state("fn f(s: State) {\n match s {\n  Chase(a, b) => { }\n  _ => { }\n }\n}"),
        "variant `Chase` holds 1 value, but the pattern has 2",
        8,
        3,
    );
    for arm in [
        "Chase(a) | Idle",
        "Chase(a) | Attack(_, a)",
        "Chase(a) | Attack(b, _)",
        "Attack(a, b) | Chase(a)",
    ] {
        let d = assert_error(
            &with_state(&format!(
                "fn f(s: State) {{\n match s {{\n  {arm} => {{ let x = a }}\n  _ => {{ }}\n }}\n}}"
            )),
            "all alternatives of a `|` pattern must bind the same names with the same types",
            8,
            3,
        );
        assert!(d.notes.iter().any(|n| n.contains("separate arms")));
        // The binding is declared anyway: no "unknown variable" follow-on.
        let all = compile_errs(&with_state(&format!(
            "fn f(s: State) -> int {{\n match s {{\n  {arm} => {{ let x = a }}\n  _ => {{ }}\n }}\n}}"
        )));
        assert_eq!(all.len(), 1, "{all:?}");
    }
    assert_error(
        &with_state("fn f(s: State) {\n match s {\n  Attack(a, a) => { }\n  _ => { }\n }\n}"),
        "`a` is bound twice in this pattern",
        8,
        13,
    );
    assert_error(
        &with_state("fn f(s: State) {\n match s {\n  _ | Chase(a) => { }\n }\n}"),
        "all alternatives of a `|` pattern must bind the same names",
        8,
        3,
    );
    assert_error(
        &with_state("fn f(s: State) {\n match s {\n  3 => { }\n  _ => { }\n }\n}"),
        "expected a variant of `State` in this pattern, found integer `3`",
        8,
        3,
    );
    assert_error(
        &with_state(
            "enum Other { Idle }\nfn f(s: State) {\n match s {\n  Other.Idle => { }\n  _ => { }\n }\n}",
        ),
        "pattern type `Other` does not match the matched value of type `State`",
        9,
        3,
    );
    assert_error(
        "fn f(v: vec3) {\n match v {\n  _ => { }\n }\n}",
        "cannot match on a value of type `vec3`",
        2,
        8,
    );
    assert_error(
        "fn f(n: int) {\n match n {\n  \"a\" => { }\n  _ => { }\n }\n}",
        "expected a `int` literal or `_` in this pattern, found string \"a\"",
        3,
        3,
    );
}

#[test]
fn variant_construction_errors() {
    assert_error(
        &with_state("fn f() {\n let s = State.Chase\n}"),
        "variant `State.Chase` holds 1 value and must be constructed with `State.Chase(...)`",
        7,
        10,
    );
    assert_error(
        &with_state("fn f() {\n let s = State.Idle()\n}"),
        "variant `State.Idle` holds no values",
        7,
        10,
    );
    assert_error(
        &with_state("fn f() {\n let s = State.Attack(self)\n}"),
        "variant `State.Attack` expects 2 arguments, found 1",
        7,
        10,
    );
    let d = assert_error(
        &with_state("fn f() {\n let s = State.Chaze(self)\n}"),
        "enum `State` has no variant `Chaze`",
        7,
        16,
    );
    assert!(d.notes.iter().any(|n| n.contains("did you mean `Chase`?")));
    assert_error(
        "enum E { }",
        "enum `E` must have at least one variant",
        1,
        6,
    );
    assert_error("enum E { A, A }", "duplicate variant `A`", 1, 13);
    assert_error("enum T { Leaf, Node([T]) }", "recursive type `T`", 1, 22);
}

#[test]
fn match_jump_table_bytecode() {
    let m = compile_ok(&with_state(
        "fn f(s: State) -> int {\n match s {\n  Idle => return 0\n  _ => return 1\n }\n}",
    ));
    let asm = m.disassemble();
    assert!(asm.contains("GetTag") && asm.contains("Switch"), "{asm}");
}
