//! Generic functions and structs written in Spark (`fn max_of<T>`,
//! `struct Stack<T>`): parsing (`Stack<int>` versus comparisons),
//! inference of type arguments, instantiation per type, methods of
//! generic structs, imports, error messages and their locations, and the
//! symbols editors use. (`tests/generics.rs` covers generic *host*
//! functions.)

mod common;

use common::*;
use spark::{SourceMap, Value, compile_with_imports, render_all};

const PROGRAM: &str = r##"
struct Pair<A, B> {
    first: A
    second: B
    fn swap() -> Pair<B, A> { return Pair<B, A> { first: this.second, second: this.first } }
}

struct Stack<T> {
    items: [T]
    mut fn push(v: T) { this.items.push(v) }
    mut fn pop() -> T { return this.items.pop() }
    fn peek() -> T { return this.items[this.items.len() - 1] }
    fn size() -> int { return this.items.len() }
}

struct Score { name: str, points: int }

fn max_of<T>(items: [T]) -> T {
    var best = items[0]
    for x in items { if x > best { best = x } }
    return best
}

fn first_where<T>(items: [T], keep: fn(T) -> bool, fallback: T) -> T {
    for x in items { if keep(x) { return x } }
    return fallback
}

fn map<T, U>(items: [T], f: fn(T) -> U) -> [U] {
    var out: [U] = []
    for x in items { out.push(f(x)) }
    return out
}

fn count<T>(items: [T]) -> int { return items.len() }

fn larger<T>(a: T, b: T) -> T {
    if a > b { return a }
    return b
}

fn depth<T>(n: int, x: T) -> int {
    if n == 0 { return 0 }
    return 1 + depth(n - 1, x)
}

fn ints() -> int { return max_of([3, 9, 2]) }
fn strs() -> str { return first_where(["fig", "pear", "apple"], fn(s) => s.len() > 3, "none") }
fn floats() -> float { return larger(2, 3.5) }
fn explicit() -> float { return max_of<float>([1, 2]) }
fn lambdas() -> str {
    let names = map([1, 2, 3], fn(x) => f"#{x}")
    let lens = map(names, fn(s) => s.len() * 10)
    let big = first_where(lens, fn(n) => n > 15, -1)
    return f"{names} {lens} {big}"
}
fn stack() -> str {
    var s = Stack<int> { items: [] }
    s.push(4)
    s.push(7)
    var t: Stack<str> = Stack { items: ["a"] }
    t.push("b")
    let top = s.pop()
    return f"{top} {s.peek()} {s.size()} {t.peek()} {t.size()}"
}
fn pairs() -> str {
    let p = Pair<int, str> { first: 1, second: "one" }
    let q = p.swap()
    let scores = [Score { name: "a", points: 3 }, Score { name: "b", points: 8 }]
    let best = first_where(scores, fn(s) => s.points > 5, Score { name: "none", points: 0 })
    return f"{q.first} {q.second} {best.name} {count(scores)}"
}
fn nested() -> int {
    var outer = Stack<Stack<int>> { items: [] }
    outer.push(Stack<int> { items: [1, 2] })
    outer.push(Stack<int> { items: [3, 4, 5] })
    return outer.peek().size() * 10 + depth(5, "x")
}
fn compare(a: int, b: int) -> bool {
    // Comparisons still parse as comparisons.
    let c = 2
    return a < b and b > c
}
fn empty() -> int { return max_of<int>([]) }
"##;

#[test]
fn generic_functions_infer_and_instantiate() {
    let mut h = Harness::new(PROGRAM);
    assert_eq!(h.call_ok("ints", &[]), Value::Int(9));
    assert_eq!(h.call_ok("strs", &[]), Value::Str("pear".into()));
    assert_eq!(h.call_ok("floats", &[]), Value::Float(3.5));
    assert_eq!(h.call_ok("explicit", &[]), Value::Float(2.0));
    assert_eq!(
        h.call_ok("lambdas", &[]),
        Value::Str(r##"["#1", "#2", "#3"] [20, 20, 20] 20"##.into())
    );
    assert_eq!(
        h.call_ok("compare", &[Value::Int(1), Value::Int(3)]),
        Value::Bool(true)
    );
}

#[test]
fn generic_structs_and_their_methods() {
    let mut h = Harness::new(PROGRAM);
    assert_eq!(h.call_ok("stack", &[]), Value::Str("7 4 1 b 2".into()));
    assert_eq!(h.call_ok("pairs", &[]), Value::Str("one 1 b 2".into()));
    assert_eq!(h.call_ok("nested", &[]), Value::Int(35));
}

#[test]
fn each_instantiation_is_its_own_function() {
    // Runtime errors name the instantiation, like any function.
    let mut h = Harness::new(PROGRAM);
    let e = h.call("empty", &[]).unwrap_err();
    let names: Vec<&str> = e.trace.iter().map(|f| f.function.as_str()).collect();
    assert_eq!(names.first(), Some(&"max_of<int>"), "{e:?}");
    assert_eq!(e.trace[0].line, 19, "{e:?}");
}

#[test]
fn instantiation_errors_point_into_the_generic_and_name_the_use() {
    let src = "struct P { x: int }\n\
               fn biggest<T>(a: T, b: T) -> T {\n    if a > b { return a }\n    return b\n}\n\
               fn f() -> P { return biggest(P { x: 1 }, P { x: 2 }) }";
    let d = assert_error(src, "", 3, 8);
    assert!(
        d.notes
            .iter()
            .any(|n| n.contains("in `biggest<P>`, required at line 6")),
        "{d:?}"
    );
    // Errors that do not depend on the type parameters are reported even
    // when the generic is never used; those that do are not.
    let src = "fn unused<T>(a: T) -> T {\n    let n = missing + 1\n    return a * 2\n}";
    let d = compile_errs(src);
    assert_eq!(d.len(), 1, "{}", render_all(&d, src, "t.spk"));
    assert!(d[0].message.contains("unknown variable `missing`"));
}

#[test]
fn inference_failures_explain_what_to_write() {
    assert_error(
        "fn make<T>() -> [T] { return [] }\nfn f() { let x = make() }",
        "cannot infer `T` for this call of `make`",
        2,
        18,
    );
    let d = assert_error(
        "fn same<T>(a: T, b: T) -> T { return a }\nfn f() { let x = same(1, \"s\") }",
        "`T` cannot be both `int` and `str`",
        2,
        26,
    );
    assert!(
        d.notes.iter().any(|n| n.contains("same<int>(...)")),
        "{d:?}"
    );
    assert_error(
        "fn one<T>(a: T) -> T { return a }\nfn f() { let x = one<int, str>(1) }",
        "`one` takes 1 type argument, found 2",
        2,
        22,
    );
    assert_error(
        "struct S<T> { v: T }\nvar s: S",
        "`S` is generic: write its type arguments",
        2,
        8,
    );
    assert_error(
        "struct S<T> { v: T }\nfn f() { let s = S { v: 1 } }",
        "the type arguments of `S` are not known here",
        2,
        18,
    );
    assert_error(
        "fn one<T>(a: T) -> T { return a }\nfn f() { let g = one }",
        "the generic function `one` cannot be used as a value",
        2,
        18,
    );
    assert_error(
        "struct P { x: int }\nvar p: P<int>",
        "`P` is not a generic type",
        2,
        8,
    );
    assert_error(
        "fn g(a: int) -> int { return a }\nfn f() -> int { return g<int>(1) }",
        "`g` is not a generic function",
        2,
        26,
    );
}

#[test]
fn declarations_are_checked() {
    assert_error("fn f<int>(a: int) { }", "`int` is a built-in type", 1, 6);
    assert_error("fn f<T, T>(a: T) { }", "duplicate type parameter `T`", 1, 9);
    assert_error(
        "struct S { x: int\n fn m<T>(a: T) { } }",
        "methods cannot have type parameters of their own",
        2,
        7,
    );
    assert_error(
        "pub fn f<T>(a: T) { }",
        "a `pub fn` cannot be generic",
        1,
        8,
    );
    assert_error(
        "fn on_update<T>(dt: float) { }",
        "the engine hook `on_update` cannot be generic",
        1,
        4,
    );
    assert_error(
        "fn grow<T>(n: int, x: T) -> int {\n    if n == 0 { return 0 }\n    return grow(n - 1, [x])\n}\nfn f() -> int { return grow(3, 1) }",
        "too many instantiations of `grow`",
        3,
        12,
    );
    assert_error(
        "struct Node<T> { value: T, next: [Node<T>] }\nvar n: Node<int>",
        "recursive type `Node<int>`",
        2,
        8,
    );
}

#[test]
fn generics_come_from_imported_modules() {
    let util = "struct Box<T> { value: T\n fn get() -> T { return this.value } }\n\
                fn wrap<T>(v: T) -> Box<T> { return Box<T> { value: v } }\n\
                fn twice<T>(v: T) -> [T] { return [v, v] }";
    let mut files = SourceMap::new().with("lib/util.spk", util);
    let src = "import \"lib/util.spk\"\n\
               fn f() -> str {\n    let b = util.wrap(\"x\")\n    let c = util.Box<int> { value: 4 }\n    let d: util.Box<float> = util.wrap<float>(2)\n    return f\"{b.get()} {c.get()} {d.value} {util.twice(1)}\"\n}";
    let (reg, _) = registry();
    let m = match compile_with_imports(src, "scripts/main.spk", &reg, &mut files) {
        Ok(m) => std::rc::Rc::new(m),
        Err(d) => panic!("{}", render_all(&d, src, "main.spk")),
    };
    let mut vm = spark::Vm::new();
    let mut world = World::new();
    let mut inst = spark::Instance::new(m, SELF);
    inst.init_globals(&mut vm, &mut world).unwrap();
    assert_eq!(
        inst.call(&mut vm, "f", &[], &mut world).unwrap(),
        Value::Str("x 4 2.0 [1, 1]".into())
    );
}

#[test]
fn parser_tells_type_arguments_from_comparisons() {
    // `a < b` followed by something that cannot close type arguments
    // stays a comparison, in conditions too.
    let src = "fn f(a: int, b: int, c: int) -> bool {\n    if a < b { return a > c }\n    while a < b and c > a { return true }\n    let x = a < b\n    return x or (b > c)\n}";
    let mut h = Harness::new(src);
    assert_eq!(
        h.call_ok("f", &[Value::Int(1), Value::Int(2), Value::Int(0)]),
        Value::Bool(true)
    );
}
