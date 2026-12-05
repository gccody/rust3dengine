//! Structs: construction, defaults, value semantics, in-place updates,
//! methods, equality, printing, exports, constants and their errors.

mod common;

use common::*;
use spark::{Severity, Value};

const POINT: &str = "struct P {\n    x: float\n    y: float = 2.0\n    fn sum() -> float { return this.x + this.y }\n    mut fn shift(d: float) { this.x += d\n this.y += d }\n}\n";

fn with_point(body: &str) -> String {
    format!("{POINT}{body}")
}

#[test]
fn construction_defaults_and_field_access() {
    let mut h = Harness::new(&with_point(
        "fn f() -> float {\n let a = P { x: 1.0 }\n let b = P { y: 5.0, x: 3 }\n return a.x + a.y * 10.0 + b.x * 100.0 + b.y * 1000.0\n}",
    ));
    assert_eq!(
        h.call_ok("f", &[]),
        Value::Float(1.0 + 20.0 + 300.0 + 5000.0)
    );
}

#[test]
fn shorthand_fields_and_default_values() {
    let mut h = Harness::new(&with_point(
        "fn f() -> str {\n let x = 4.0\n let p = P { x }\n var d: P\n return str(p) + \" \" + str(d)\n}",
    ));
    assert_eq!(
        h.call_ok("f", &[]),
        Value::str("P { x: 4.0, y: 2.0 } P { x: 0.0, y: 2.0 }")
    );
}

#[test]
fn structs_are_values() {
    let mut h = Harness::new(&with_point(
        "fn f() -> float {\n var a = P { x: 1.0 }\n var b = a\n b.x = 10.0\n let arr = [a]\n a.x = 100.0\n return b.x + arr[0].x + a.x\n}",
    ));
    // b and arr[0] are copies: changing a afterwards affects neither.
    assert_eq!(h.call_ok("f", &[]), Value::Float(10.0 + 1.0 + 100.0));
}

#[test]
fn nested_structs_and_arrays_of_structs() {
    let src = "struct Inner { v: vec3\n n: int = 1 }\nstruct Outer { inner: Inner\n tag: str = \"o\" }\n\
               var items: [Outer]\n\
               fn f() -> str {\n var o = Outer { inner: Inner { v: vec3(1, 2, 3) } }\n o.inner.v.y += 10.0\n o.inner.n *= 7\n\
               items.push(o)\n items.push(Outer { inner: Inner { v: vec3.zero(), n: 2 }, tag: \"b\" })\n\
               items[1].inner.n += 40\n items[0].tag = items[0].tag + \"!\"\n\
               let copy = items[1]\n items[1].inner.v.x = 9.0\n\
               return str(o.inner) + \" | \" + str(items[0]) + \" | \" + str(items[1].inner) + \" | \" + str(copy.inner.v)\n}";
    let mut h = Harness::new(src);
    assert_eq!(
        h.call_ok("f", &[]),
        Value::str(
            "Inner { v: vec3(1.0, 12.0, 3.0), n: 7 } | Outer { inner: Inner { v: vec3(1.0, 12.0, 3.0), n: 7 }, tag: \"o!\" } | Inner { v: vec3(9.0, 0.0, 0.0), n: 42 } | vec3(0.0, 0.0, 0.0)"
        )
    );
}

#[test]
fn global_struct_updates_in_place() {
    let src = "struct S { hp: int = 10\n name: str = \"x\" }\nvar s: S\nvar snapshot: S\n\
               fn hit(n: int) { s.hp -= n }\nfn snap() { snapshot = s }\nfn hp() -> int { return s.hp * 100 + snapshot.hp }";
    let mut h = Harness::new(src);
    h.call_ok("snap", &[]);
    h.call_ok("hit", &[Value::Int(3)]);
    h.call_ok("hit", &[Value::Int(2)]);
    // The snapshot taken before the hits is unaffected (copy on write).
    assert_eq!(h.call_ok("hp", &[]), Value::Int(510));
}

#[test]
fn field_updates_do_not_copy_unshared_structs() {
    // An array of large structs updated many times stays within a small
    // allocation budget: in-place updates allocate nothing. (`Big { }` is a
    // constant shared by every element, so the first write to each element
    // copies it; that happens in `setup`.)
    let fields: String = (0..64).map(|i| format!("f{i}: int\n")).collect();
    let src = format!(
        "struct Big {{\n{fields}}}\nvar items: [Big]\nvar g: Big\n\
         fn setup() {{ for i in 0..10 {{ items.push(Big {{ }})\n items[i].f3 = 0 }}\n g.f5 = 0 }}\n\
         fn update() {{ for k in 0..1000 {{ items[k % 10].f3 += 1\n g.f5 += 1 }} }}\n\
         fn total() -> int {{ var t = 0\n for b in items {{ t += b.f3 }}\n return t + g.f5 }}"
    );
    let mut h = Harness::new(&src);
    h.call_ok("setup", &[]);
    h.vm.config_mut().max_allocation_bytes = Some(4096);
    h.call_ok("update", &[]);
    h.vm.config_mut().max_allocation_bytes = Some(256 << 20);
    assert_eq!(h.call_ok("total", &[]), Value::Int(2000));
}

#[test]
fn nested_fields_of_array_elements_update_in_place() {
    // `items[i].inner.v.y += 1` detaches the inner struct inside the element
    // (`ClearIndexField`), updates it and writes it back: no copies, so a
    // small allocation budget suffices.
    let fields: String = (0..64).map(|i| format!("f{i}: int\n")).collect();
    let src = format!(
        "struct Inner {{\n{fields} v: vec3\n}}\nstruct Outer {{ inner: Inner\n n: int }}\nvar items: [Outer]\n\
         fn setup() {{ for i in 0..4 {{ items.push(Outer {{ }})\n items[i].inner.f1 = i\n items[i].n = 0 }} }}\n\
         fn update() {{ for k in 0..1000 {{ items[k % 4].inner.v.y += 1.0\n items[k % 4].inner.f2 += 2\n items[k % 4].n -= 1 }} }}\n\
         fn total() -> float {{ var t = 0.0\n for o in items {{ t += o.inner.v.y + float(o.inner.f2 + o.n + o.inner.f1) }}\n return t }}"
    );
    let mut h = Harness::new(&src);
    h.call_ok("setup", &[]);
    h.vm.config_mut().max_allocation_bytes = Some(4096);
    h.call_ok("update", &[]);
    h.vm.config_mut().max_allocation_bytes = Some(256 << 20);
    // 1000 * (1.0 + 2 - 1) plus the indices 0+1+2+3.
    assert_eq!(h.call_ok("total", &[]), Value::Float(2006.0));
    // `items` is a global, so the array is addressed through the global.
    let asm = compile_ok(&src).disassemble();
    assert!(
        asm.contains("SetGlobalIndexField") && asm.contains("ClearGlobalIndexField"),
        "{asm}"
    );
    assert!(!asm.contains("ClearIndex {"), "{asm}");
}

#[test]
fn global_array_elements_are_addressed_through_the_global() {
    let src = "struct Inner { v: vec3 }
struct B { x: float, n: int, inner: Inner }
var bs: [B] = [B { x: 1.0 }, B { x: 2.0 }]
var flags = [true, false]
fn f() -> str {
    bs[0].x += 0.5
    bs[1].n = 3
    bs[1].inner.v.y = 4.0
    bs[0].inner.v.z -= 1.0
    let a = bs[1].x + bs[0].x
    let first = bs[0]
    bs[0].x = 10.0
    return str(a) + \" \" + str(first.x) + \" \" + str(bs[0].x) + \" \" + str(bs[1].n) + \" \" + str(bs[1].inner.v) + \" \" + str(bs[0].inner.v) + \" \" + str(flags[1])
}";
    let mut h = Harness::new(src);
    assert_eq!(
        h.call_ok("f", &[]),
        Value::str("3.5 1.5 10.0 3 vec3(0.0, 4.0, 0.0) vec3(0.0, 0.0, -1.0) false")
    );
    let asm = compile_ok(src).disassemble();
    for op in [
        "GetGlobalIndexField",
        "SetGlobalIndexField",
        "ClearGlobalIndexField",
        "GetGlobalIndex {",
    ] {
        assert!(asm.contains(op), "missing {op} in\n{asm}");
    }
    assert!(!asm.contains("GetGlobal {"), "{asm}");
}

#[test]
fn global_array_index_with_effects_reads_the_array_first() {
    // The array operand is evaluated before the index (spec 7.1). An index
    // that calls a function replacing the global array therefore still
    // reads from, and writes to, the array that was there before.
    let src = "struct P { x: float }
var g: [P] = [P { x: 1.0 }]
var old: [P] = []
fn swap() -> int { old = g
 g = [P { x: 5.0 }]
 return 0 }
fn read() -> float { return g[swap()].x }
fn write() -> str { g[swap()].x = 3.0
 return str(old[0].x) + \" \" + str(g[0].x) }
fn whole() -> float { let p = g[swap()]
 return p.x }";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("read", &[]), Value::Float(1.0));
    assert_eq!(h.call_ok("write", &[]), Value::str("3.0 5.0"));
    assert_eq!(h.call_ok("whole", &[]), Value::Float(5.0));
    // The accesses with a calling index use the array in a register.
    let asm = compile_ok(src).disassemble();
    for op in ["  GetIndexField", "  SetIndexField", "  GetIndex {"] {
        assert!(asm.contains(op), "missing {op} in\n{asm}");
    }
}

#[test]
fn global_array_field_access_errors() {
    let src = "struct P { x: float }
var g: [P] = [P { x: 1.0 }]
fn read(i: int) -> float { return g[i].x }
fn write(i: int) { g[i].x = 2.0 }
fn elem(i: int) -> P { return g[i] }";
    let mut h = Harness::new(src);
    for f in ["read", "write", "elem"] {
        let e = h.call(f, &[Value::Int(1)]).unwrap_err();
        assert!(e.message.contains("out of bounds"), "{f}: {}", e.message);
        let e = h.call(f, &[Value::Int(-1)]).unwrap_err();
        assert!(e.message.contains("out of bounds"), "{f}: {}", e.message);
    }
}

#[test]
fn shared_array_elements_are_copied_on_write() {
    let src = with_point(
        "struct W { inner: P }
fn f() -> str {
    var a = [P { x: 1.0 }, P { x: 2.0 }]
    var b: [P] = []
    b.push(a[0])
    let c = a[1]
    a[0].x = 9.0
    a[1].x += 5.0
    a[1].shift(0.5)
    var ws = [W { inner: P { x: 3.0 } }]
    let keep = ws[0]
    ws[0].inner.x *= 2.0
    ws[0].inner.shift(1.0)
    return str(a[0].x) + \" \" + str(b[0].x) + \" \" + str(a[1].x) + \" \" + str(c.x) + \" \" + str(ws[0].inner.x) + \" \" + str(keep.inner.x)
}",
    );
    let mut h = Harness::new(&src);
    assert_eq!(
        h.call_ok("f", &[]),
        Value::Str("9.0 1.0 7.5 2.0 7.0 3.0".into())
    );
}

#[test]
fn array_element_field_access_out_of_bounds_is_an_error() {
    let src = with_point(
        "var a: [P]
fn setup() { a.push(P { x: 1.0 }) }
fn read(i: int) -> float { return a[i].x }
fn write(i: int) { a[i].x = 2.0 }
fn bump(i: int) { a[i].y += 1.0 }
fn nested(i: int) { var w = [a]
 w[0][i].x = 3.0 }",
    );
    let mut h = Harness::new(&src);
    h.call_ok("setup", &[]);
    for f in ["read", "write", "bump", "nested"] {
        for i in [1, -1] {
            let e = h.call(f, &[Value::Int(i)]).unwrap_err();
            assert_eq!(
                e.message,
                format!("index {i} out of bounds for array of length 1"),
                "{f}({i})"
            );
        }
    }
    assert_eq!(h.call_ok("read", &[Value::Int(0)]), Value::Float(1.0));
}

#[test]
fn methods_read_and_mutate() {
    let src = with_point(
        "var g = P { x: 1.0, y: 1.0 }\nvar arr: [P]\n\
         fn f() -> float {\n var p = P { x: 1.0 }\n p.shift(2.0)\n g.shift(10.0)\n arr.push(P { x: 0.0, y: 0.0 })\n arr[0].shift(0.5)\n\
         return p.sum() + g.sum() * 10.0 + arr[0].sum() * 1000.0\n}",
    );
    let mut h = Harness::new(&src);
    assert_eq!(
        h.call_ok("f", &[]),
        Value::Float((3.0 + 4.0) + (11.0 + 11.0) * 10.0 + 1.0 * 1000.0)
    );
}

#[test]
fn mutating_methods_can_return_values_and_this() {
    let src = "struct C { n: int\n mut fn next() -> int { this.n += 1\n return this.n }\n mut fn reset() -> C { this.n = 0\n return this } }\n\
               fn f() -> int {\n var c = C { n: 5 }\n let a = c.next()\n let b = c.next()\n let r = c.reset()\n return a * 100 + b * 10 + c.n + r.n\n}";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("f", &[]), Value::Int(670));
}

#[test]
fn mutating_method_arguments_may_read_the_receiver() {
    let src = with_point(
        "struct W { inner: P }\n\
         fn f() -> float {\n var p = P { x: 1.0 }\n p.shift(p.x + p.y)\n var w = W { inner: P { x: 2.0 } }\n w.inner.shift(w.inner.x)\n return p.x * 100.0 + w.inner.x\n}",
    );
    let mut h = Harness::new(&src);
    // p.x = 1 + 3, w.inner.x = 2 + 2.
    assert_eq!(h.call_ok("f", &[]), Value::Float(400.0 + 4.0));
}

#[test]
fn faulting_mutating_method_leaves_the_receiver_unchanged() {
    let src = "struct C { n: int\n mut fn bad() { this.n = 99\n let z = 0\n this.n = 1 / z } }\nvar c = C { n: 5 }\n\
               fn f() { c.bad() }\nfn n() -> int { return c.n }";
    let mut h = Harness::new(src);
    let e = h.call("f", &[]).unwrap_err();
    assert_eq!(e.message, "integer division by zero");
    assert_eq!(h.call_ok("n", &[]), Value::Int(5));
}

#[test]
fn equality_and_constants() {
    let src = "struct V { a: int\n b: str = \"x\" }\nconst ORIGIN = V { a: 0 }\nlet K = V { a: 2, b: \"k\" }\n\
               fn f() -> bool { return V { a: 0 } == ORIGIN and K != ORIGIN and ORIGIN.a == 0 and K.b == \"k\" }";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("f", &[]), Value::Bool(true));
    // `ORIGIN.a` folds to a constant.
    let m = compile_ok(src);
    assert!(m.disassemble().contains("LoadConst"));
}

#[test]
fn exported_structs_are_flattened_into_fields() {
    let src = "struct Stats { hp: int = 100\n speed: float = 2.5\n pos: vec3 }\nstruct Wrap { stats: Stats\n on: bool = true }\n\
               export var stats: Stats\nexport var w = Wrap { stats: Stats { hp: 7 } }\n\
               fn hp() -> int { return stats.hp + w.stats.hp }";
    let m = compile_ok(src);
    let names: Vec<(String, String)> = m
        .exports()
        .iter()
        .map(|e| (e.name.clone(), e.ty.to_string()))
        .collect();
    assert_eq!(
        names,
        vec![
            ("stats.hp".into(), "int".into()),
            ("stats.speed".into(), "float".into()),
            ("stats.pos".into(), "vec3".into()),
            ("w.stats.hp".into(), "int".into()),
            ("w.stats.speed".into(), "float".into()),
            ("w.stats.pos".into(), "vec3".into()),
            ("w.on".into(), "bool".into()),
        ]
    );
    assert_eq!(m.exports()[3].default, Value::Int(7));
    let mut h = Harness::new(src);
    h.inst.set_export("stats.hp", Value::Int(40)).unwrap();
    h.inst.set_export("w.stats.speed", Value::Int(3)).unwrap();
    assert_eq!(h.inst.get_export("w.stats.speed"), Some(&Value::Float(3.0)));
    assert!(h.inst.set_export("stats.hp", Value::str("no")).is_err());
    assert!(h.inst.set_export("stats.nope", Value::Int(1)).is_err());
    assert_eq!(h.call_ok("hp", &[]), Value::Int(47));
    assert_eq!(h.inst.exports().count(), 7);
}

#[test]
fn struct_errors() {
    assert_error(
        &with_point("fn f() {\n let p = P { x: 1.0, z: 2.0 }\n}"),
        "struct `P` has no field `z`",
        9,
        22,
    );
    let d = assert_error(
        &with_point("fn f() -> float {\n let p = P { x: 1.0 }\n return p.yy\n}"),
        "unknown field `yy` on struct `P`",
        10,
        11,
    );
    assert!(
        d.notes.iter().any(|n| n.contains("did you mean `y`?")),
        "{d:?}"
    );
    assert_error(
        &with_point("fn f() {\n let p = P { x: 1.0, x: 2.0 }\n}"),
        "field `x` is initialized twice",
        9,
        22,
    );
    assert_error(
        &with_point("fn f() {\n let p = P { x: \"s\" }\n}"),
        "mismatched types: expected `float`, found `str`",
        9,
        17,
    );
    assert_error(
        "struct A { b: B }\nstruct B { a: [A] }",
        "recursive type `A`",
        2,
        16,
    );
    assert_error(
        "struct A { n: int = f() }\nfn f() -> int { return 1 }",
        "`f` cannot be called in a constant",
        1,
        21,
    );
    assert_error("struct A { n: int\n n: int }", "duplicate field `n`", 2, 2);
    assert_error("struct int { }", "`int` is a built-in type", 1, 8);
    assert_error(
        "struct A { n: int }\nstruct A { m: int }",
        "duplicate type `A`",
        2,
        8,
    );
    assert_error(
        "struct A { items: [int] = [1] }",
        "cannot have a default value",
        1,
        27,
    );
    assert_error(
        "struct A { n: int }\nfn f() { let a = A }",
        "`A` is a type, not a value",
        2,
        18,
    );
}

#[test]
fn mutating_method_errors() {
    let d = assert_error(
        &with_point("fn f() {\n let p = P { x: 1.0 }\n p.shift(1.0)\n}"),
        "cannot call mutating method `shift` on immutable variable `p`",
        10,
        2,
    );
    assert!(d.notes[0].contains("with `var`"));
    assert_error(
        &with_point("fn f(p: P) {\n p.shift(1.0)\n}"),
        "cannot call mutating method `shift` on parameter `p`",
        9,
        2,
    );
    assert_error(
        &with_point("fn make() -> P { return P { x: 0.0 } }\nfn f() {\n make().shift(1.0)\n}"),
        "cannot call mutating method `shift` on a temporary value",
        10,
        2,
    );
    let d = assert_error(
        "struct C { n: int\n fn bad() { this.n = 1 } }",
        "cannot assign to parameter `this`",
        2,
        13,
    );
    assert!(d.notes.iter().any(|n| n.contains("`mut fn`")), "{d:?}");
    assert_error(
        "struct C { n: int\n fn n() -> int { return 1 } }",
        "method `n` has the same name as a field of `C`",
        2,
        5,
    );
    assert_error(
        &with_point("fn f() -> float {\n let p = P { x: 1.0 }\n return p.sum\n}"),
        "`sum` is a method of `P`; call it with `sum()`",
        10,
        11,
    );
}

#[test]
fn arrays_inside_struct_defaults_are_fresh() {
    let src = "struct Bag { items: [int]\n counts: {str: int} }\n\
               fn f() -> int {\n var a: Bag\n var b: Bag\n a.items.push(1)\n a.counts[\"x\"] = 2\n let c = Bag { }\n return b.items.len() + b.counts.len() + c.items.len() + a.items.len() * 10 + a.counts[\"x\"] * 100\n}";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("f", &[]), Value::Int(210));
}

#[test]
fn struct_warnings_and_unused() {
    let m = compile_ok(&with_point("fn f() {\n P { x: 1.0 }\n}"));
    assert!(
        m.warnings()
            .iter()
            .any(|w| w.severity == Severity::Warning && w.message == "unused expression result")
    );
}
