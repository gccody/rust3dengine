//! Runtime representations of arrays, structs and enums.
//!
//! Arrays of plain elements are stored unboxed (`spark::Array`), and
//! struct and enum values are single allocations. Both are optimizations
//! only: these tests check that every array operation behaves the same
//! whatever the storage kind (results, printing, instruction counts), that
//! kinds change as documented, that the allocation budget sees the real
//! element sizes, and that structs of every size, nested structs, copy on
//! write and enums keep their value semantics.

mod common;

use common::*;
use spark::{Array, ArrayKind, Instance, Value, Vm, VmConfig};
use std::rc::Rc;

/// The operations every element type goes through. `samples()` yields
/// three distinct values `a`, `b`, `c` of type `T`.
const OPS: &str = r#"
fn ops(xs: [T], a: T, b: T, c: T) -> str {
    xs.push(a)
    xs.insert(0, b)
    xs[1] = b
    let p = xs.pop()
    xs.push(p)
    let r = xs.remove(0)
    var out = f"{xs} {r} {xs.len()} {xs.contains(a)} {xs.contains(c)}"
    let ys = xs.copy()
    ys.push(c)
    ys[0] = c
    out = out + f" {xs.len()} {ys.len()} {xs[0]} {ys[0]}"
    for y in ys { out = out + " " + str(y) }
    let lit = [a, b, c]
    out = out + f" {lit} {lit[2]}"
    xs.clear()
    out = out + f" {xs.len()} {xs}"
    xs.push(c)
    return out + f" {xs}"
}
fn fresh() -> str {
    let s = samples()
    var xs: [T] = []
    xs.push(s[0])
    xs.push(s[1])
    return ops(xs, s[0], s[1], s[2])
}
"#;

/// Element types with the script code producing three samples, and the
/// storage kind arrays of them use.
fn cases() -> Vec<(&'static str, &'static str, ArrayKind)> {
    vec![
        ("bool", "[true, false, true]", ArrayKind::Bool),
        ("int", "[1, -2, 3]", ArrayKind::Int),
        ("float", "[0.5, -2.25, 1e10]", ArrayKind::Float),
        (
            "vec2",
            "[vec2(1.0, 2.0), vec2(0.0, -1.0), vec2(3.5, 3.5)]",
            ArrayKind::Vec2,
        ),
        (
            "vec3",
            "[vec3(1.0, 2.0, 3.0), vec3(0.0, -1.0, 0.0), vec3(9.0, 8.0, 7.0)]",
            ArrayKind::Vec3,
        ),
        (
            "quat",
            "[quat.identity(), quat.from_euler(0.5, 0.0, 0.0), quat.from_euler(0.0, 0.0, 1.0)]",
            ArrayKind::Quat,
        ),
        ("entity", "[ents[0], ents[1], ents[2]]", ArrayKind::Entity),
        ("str", "[\"a\", \"\", \"ccc\"]", ArrayKind::Values),
        ("[int]", "[[1], [], [2, 3]]", ArrayKind::Values),
        (
            "P",
            "[P { x: 1.0 }, P { x: 2.0, tag: \"t\" }, P {}]",
            ArrayKind::Values,
        ),
        (
            "Shape",
            "[Shape.Dot, Shape.Circle(1.5), Shape.Rect(1.0, 2.0)]",
            ArrayKind::Values,
        ),
    ]
}

fn program(ty: &str, samples: &str) -> String {
    format!(
        "struct P {{\n    x: float\n    tag: str = \"p\"\n}}\n\
         enum Shape {{ Dot, Circle(float), Rect(float, float) }}\n\
         var ents = [self, world.spawn(\"a\"), world.spawn(\"b\")]\n\
         fn samples() -> [{ty}] {{ return {samples} }}\n{}",
        OPS.replace("[T]", &format!("[{ty}]"))
            .replace(": T", &format!(": {ty}"))
    )
}

/// Runs `ops` on `xs` and returns its result and instruction count.
fn run_ops(h: &mut Harness, xs: Value, s: &[Value]) -> (Value, u64) {
    let out = h.call_ok("ops", &[xs, s[0].clone(), s[1].clone(), s[2].clone()]);
    (out, h.vm.last_instruction_count())
}

#[test]
fn every_storage_kind_behaves_like_boxed_values() {
    for (ty, samples, kind) in cases() {
        let src = program(ty, samples);
        let mut h = Harness::new(&src);
        let s = match h.call_ok("samples", &[]) {
            Value::Array(a) => {
                assert_eq!(a.borrow().kind(), kind, "{ty}: literal storage");
                a.borrow().to_vec()
            }
            other => panic!("{ty}: {other:?}"),
        };
        // The same operations on a host-built array (which picks the typed
        // kind), on one forced to boxed values, and on one the script built
        // from empty.
        let typed = Value::array(vec![s[0].clone(), s[1].clone()]);
        let general = Value::from_array(Array::Values(vec![s[0].clone(), s[1].clone()]));
        let (out_typed, n_typed) = run_ops(&mut h, typed.clone(), &s);
        let (out_general, n_general) = run_ops(&mut h, general.clone(), &s);
        let out_fresh = h.call_ok("fresh", &[]);
        assert_eq!(out_typed, out_general, "{ty}");
        assert_eq!(out_typed, out_fresh, "{ty}");
        assert_eq!(
            n_typed, n_general,
            "{ty}: instruction counts do not depend on the storage"
        );
        // Both were emptied by `clear` and adopted the kind of the element
        // pushed next.
        assert_eq!(typed.as_array().unwrap().borrow().kind(), kind, "{ty}");
        assert_eq!(general.as_array().unwrap().borrow().kind(), kind, "{ty}");
        // The arrays end up equal, whatever their storage.
        assert_eq!(typed, general, "{ty}");
        assert_eq!(typed.to_string(), general.to_string(), "{ty}");
        assert_eq!(
            typed.as_array().unwrap().borrow().to_vec(),
            vec![s[2].clone()]
        );
    }
}

#[test]
fn ops_results_are_the_expected_ones() {
    let src = program("int", "[1, -2, 3]");
    let mut h = Harness::new(&src);
    assert_eq!(
        h.call_ok("fresh", &[]).as_str().unwrap(),
        "[-2, -2, 1] -2 3 true false 3 4 -2 3 3 -2 1 3 [1, -2, 3] 3 0 [] [3]"
    );
    let src = program(
        "vec3",
        "[vec3(1.0, 2.0, 3.0), vec3(0.0, -1.0, 0.0), vec3(9.0, 8.0, 7.0)]",
    );
    let mut h = Harness::new(&src);
    let out = h.call_ok("fresh", &[]).to_string();
    assert!(
        out.starts_with(
            "[vec3(0.0, -1.0, 0.0), vec3(0.0, -1.0, 0.0), vec3(1.0, 2.0, 3.0)] vec3(0.0, -1.0, 0.0) 3 true"
        ),
        "{out}"
    );
}

#[test]
fn printing_and_string_builtins() {
    assert_eq!(eval_str("str([true, false])"), "[true, false]");
    assert_eq!(eval_str("str([1.0, 2.5, -0.0])"), "[1.0, 2.5, -0.0]");
    assert_eq!(eval_str("str([vec2(1.0, 2.0)])"), "[vec2(1.0, 2.0)]");
    assert_eq!(
        eval_str("str([quat.identity()])"),
        "[quat(0.0, 0.0, 0.0, 1.0)]"
    );
    assert_eq!(eval_str("str([self])"), "[entity(1)]");
    assert_eq!(eval_str("\"a,b,c\".split(\",\").join(\"+\")"), "a+b+c");
    let keys = run_body("[int]", "let m = {3: \"c\", 1: \"a\"}\n return m.keys()");
    assert_eq!(keys.as_array().unwrap().borrow().kind(), ArrayKind::Int);
    assert_eq!(keys.to_string(), "[1, 3]");
    let values = run_body(
        "[float]",
        "let m = {\"x\": 2.0, \"a\": 1.0}\n return m.values()",
    );
    assert_eq!(values.as_array().unwrap().borrow().kind(), ArrayKind::Float);
    assert_eq!(values.to_string(), "[1.0, 2.0]");
    // `join` on an empty `[str]` whatever its storage.
    let joined = run_body("str", "let e: [str] = []\n return e.join(\"-\")");
    assert_eq!(joined, Value::str(""));
}

#[test]
fn global_arrays_and_loops_over_typed_storage() {
    let mut h = Harness::new(
        "var g: [float] = [1.0, 2.0]\n\
         var flags: [bool]\n\
         fn f() -> float {\n\
             g[1] = g[0] + g[1]\n\
             for i in 0..10 { flags.push(i % 2 == 0) }\n\
             var n = 0\n\
             for b in flags { if b { n += 1 } }\n\
             var acc = 0.0\n\
             for x in g { acc += x }\n\
             return acc * 100.0 + float(n)\n\
         }",
    );
    assert_eq!(h.call_ok("f", &[]), Value::Float(405.0));
    let flags = h.global("flags");
    assert_eq!(flags.as_array().unwrap().borrow().kind(), ArrayKind::Bool);
    assert_eq!(
        h.global("g").as_array().unwrap().borrow().kind(),
        ArrayKind::Float
    );
}

#[test]
fn foreign_values_from_the_host_generalize_the_storage() {
    let mut h = Harness::new(
        "var xs: [int] = [1, 2]\n\
         fn sum() -> int { return xs[0] + xs[1] }\n\
         fn count() -> int { return xs.len() }",
    );
    let xs = h.global("xs");
    let arr = xs.as_array().unwrap();
    assert_eq!(arr.borrow().kind(), ArrayKind::Int);
    // A host may store anything; the array becomes general.
    arr.borrow_mut().push(Value::str("not an int"));
    assert_eq!(arr.borrow().kind(), ArrayKind::Values);
    assert_eq!(h.call_ok("sum", &[]), Value::Int(3));
    assert_eq!(h.call_ok("count", &[]), Value::Int(3));
    // The host's escape hatch keeps working on every kind.
    let ys = Value::array(vec![Value::Bool(true)]);
    ys.as_array()
        .unwrap()
        .borrow_mut()
        .values_mut()
        .push(Value::Bool(false));
    assert_eq!(ys.to_string(), "[true, false]");
}

#[test]
fn host_arrays_pick_their_kind_and_round_trip() {
    let mut h = Harness::new(
        "fn total(xs: [float]) -> float {\n\
             var s = 0.0\n\
             for x in xs { s += x }\n\
             xs.push(s)\n\
             return s\n\
         }\n\
         fn grow(xs: [entity]) { xs.push(self) }",
    );
    let xs = Value::array(vec![Value::Float(1.0), Value::Float(2.5)]);
    assert_eq!(xs.as_array().unwrap().borrow().kind(), ArrayKind::Float);
    assert_eq!(
        h.call_ok("total", std::slice::from_ref(&xs)),
        Value::Float(3.5)
    );
    assert_eq!(
        xs.as_array().unwrap().borrow().to_vec(),
        vec![Value::Float(1.0), Value::Float(2.5), Value::Float(3.5)]
    );
    // An empty host array adopts the kind of the first element.
    let es = Value::array(Vec::new());
    h.call_ok("grow", std::slice::from_ref(&es));
    assert_eq!(es.as_array().unwrap().borrow().kind(), ArrayKind::Entity);
    assert_eq!(es.to_string(), "[entity(1)]");
    // Host arrays of the wrong element type are still rejected.
    assert!(
        h.call("total", &[Value::array(vec![Value::Int(1)])])
            .is_err()
    );
}

fn vm_with_heap(bytes: u64) -> Vm {
    Vm::with_config(VmConfig {
        max_allocation_bytes: Some(bytes),
        ..VmConfig::default()
    })
}

fn call_heap(bytes: u64, src: &str, f: &str) -> Result<Value, spark::RuntimeError> {
    let mut vm = vm_with_heap(bytes);
    let mut world = World::new();
    let mut inst = Instance::new(compile_ok(src), SELF);
    inst.init_globals(&mut vm, &mut world)?;
    inst.call(&mut vm, f, &[], &mut world)
}

#[test]
fn the_allocation_budget_charges_real_element_sizes() {
    let src = "
fn bools() -> int { var a: [bool] = []\n for i in 0..5000 { a.push(true) }\n return a.len() }
fn ints() -> int { var a: [int] = []\n for i in 0..5000 { a.push(i) }\n return a.len() }
fn strs() -> int { var a: [str] = []\n for i in 0..500 { a.push(\"\") }\n return a.len() }
fn copies() -> int { var a: [bool] = []\n for i in 0..3000 { a.push(true) }\n return a.copy().len() }
fn vec3s() -> int { var a = [vec3(0, 0, 0)]\n for i in 0..999 { a.insert(0, vec3(1, 1, 1)) }\n return a.len() }
";
    // 1 byte per bool, 8 per int, 24 per boxed value, 12 per vec3.
    assert_eq!(call_heap(6000, src, "bools"), Ok(Value::Int(5000)));
    let e = call_heap(6000, src, "ints").unwrap_err();
    assert!(e.message.contains("memory limit"), "{}", e.message);
    assert_eq!(call_heap(41_000, src, "ints"), Ok(Value::Int(5000)));
    assert_eq!(call_heap(12_000, src, "strs"), Ok(Value::Int(500)));
    assert!(call_heap(11_000, src, "strs").is_err());
    // A copy of 3000 bools costs another 3000 bytes.
    assert_eq!(call_heap(6000, src, "copies"), Ok(Value::Int(3000)));
    assert!(call_heap(5900, src, "copies").is_err());
    assert_eq!(call_heap(12_000, src, "vec3s"), Ok(Value::Int(1000)));
    assert!(call_heap(11_000, src, "vec3s").is_err());
}

#[test]
fn messages_deep_copy_typed_arrays() {
    let mut h = Harness::new("fn make() -> [vec3] { return [vec3(1, 2, 3)] }");
    let a = h.call_ok("make", &[]);
    let copy = a.deep_clone();
    a.as_array()
        .unwrap()
        .borrow_mut()
        .push(Value::Vec3(glam::Vec3::ONE));
    assert_eq!(copy.to_string(), "[vec3(1.0, 2.0, 3.0)]");
    assert_eq!(copy.as_array().unwrap().borrow().kind(), ArrayKind::Vec3);
    assert!(copy.matches_type(&spark::Type::array(spark::Type::Vec3)));
    assert!(!copy.matches_type(&spark::Type::array(spark::Type::Vec2)));
    let empty = Value::from_array(Array::with_kind(ArrayKind::Int, 0));
    assert!(empty.matches_type(&spark::Type::array(spark::Type::Str)));
}

/// A struct with `n` int fields `f0..f{n-1}`.
fn wide_struct(n: usize) -> String {
    let fields: Vec<String> = (0..n).map(|i| format!("    f{i}: int")).collect();
    let inits: Vec<String> = (0..n).map(|i| format!("f{i}: {i}")).collect();
    let last = n.saturating_sub(1);
    let (read, write) = if n == 0 {
        ("0".to_string(), String::new())
    } else {
        (
            format!("t.f{last} * 1000 + s.f{last}"),
            format!("s.f{last} = 999\n"),
        )
    };
    format!(
        "struct S {{\n{}\n}}\n\
         fn make() -> S {{ return S {{ {} }} }}\n\
         fn run() -> int {{\n var s = make()\n let t = s\n {write} return {read}\n}}",
        fields.join("\n"),
        inits.join(", ")
    )
}

#[test]
fn structs_of_every_size_up_to_the_limit() {
    for n in [0usize, 1, 2, 3, 7, 8, 16, 31, 100, 254, 255] {
        let src = wide_struct(n);
        let mut h = Harness::new(&src);
        let v = h.call_ok("make", &[]);
        let s = v.as_struct().expect("a struct");
        assert_eq!(s.fields().len(), n);
        assert_eq!(s.ty().fields().len(), n);
        for (i, f) in s.fields().iter().enumerate() {
            assert_eq!(f, &Value::Int(i as i64));
        }
        if n > 0 {
            let last = format!("f{}", n - 1);
            assert_eq!(s.field(&last), Some(&Value::Int(n as i64 - 1)));
        }
        let expected = if n == 0 {
            0
        } else {
            (n as i64 - 1) * 1000 + 999
        };
        assert_eq!(h.call_ok("run", &[]), Value::Int(expected), "{n} fields");
        if n == 0 {
            assert_eq!(v.to_string(), "S {}");
        }
        if n == 2 {
            assert_eq!(v.to_string(), "S { f0: 0, f1: 1 }");
            assert_eq!(format!("{s:?}"), "S { f0: 0, f1: 1 }");
        }
        assert_eq!(v, v.deep_clone());
    }
}

#[test]
fn nested_structs_copy_on_write() {
    let mut h = Harness::new(
        "struct Inner { v: int\n w: vec3 }\n\
         struct Outer { inner: Inner\n tags: [str]\n n: int }\n\
         var shared = Outer { inner: Inner { v: 1 } }\n\
         fn run() -> str {\n\
             var a = Outer { inner: Inner { v: 1 }, n: 5 }\n\
             let b = a\n\
             a.inner.v = 2\n\
             a.inner.w.y = 3.0\n\
             var xs = [a, b]\n\
             let c = xs[0]\n\
             xs[0].inner.v = 7\n\
             xs[1].n += 1\n\
             return f\"{a.inner.v} {b.inner.v} {c.inner.v} {xs[0].inner.v} {xs[1].n} {b.n} {a.inner.w}\"\n\
         }\n\
         fn bump() { shared.inner.v += 1 }",
    );
    assert_eq!(
        h.call_ok("run", &[]).as_str().unwrap(),
        "2 1 2 7 6 5 vec3(0.0, 3.0, 0.0)"
    );
    // A host's copy of a global struct is not changed by later writes.
    let before = h.global("shared");
    h.call_ok("bump", &[]);
    let after = h.global("shared");
    let inner = |v: &Value| v.as_struct().unwrap().field("inner").unwrap().clone();
    assert_eq!(
        inner(&before).as_struct().unwrap().field("v"),
        Some(&Value::Int(1))
    );
    assert_eq!(
        inner(&after).as_struct().unwrap().field("v"),
        Some(&Value::Int(2))
    );
    assert_ne!(before, after);
}

#[test]
fn enums_with_and_without_payloads() {
    let mut h = Harness::new(
        "enum Shape { Dot, Circle(float), Rect(float, float) }\n\
         enum Slot { Empty, Full([int]) }\n\
         struct Holder { slot: Slot\n n: int }\n\
         fn dots() -> [Shape] {\n\
             var xs: [Shape] = []\n\
             for i in 0..2 { xs.push(Shape.Dot) }\n\
             return xs\n\
         }\n\
         fn holders(n: int) -> [Holder] {\n\
             var xs: [Holder] = []\n\
             for i in 0..2 { xs.push(Holder { n: n + i }) }\n\
             return xs\n\
         }\n\
         fn area(s: Shape) -> float {\n\
             match s {\n\
                 Dot => return 0.0\n\
                 Circle(r) => return r * r\n\
                 Rect(w, h) => return w * h\n\
             }\n\
         }\n\
         fn run() -> str {\n\
             let shapes = [Shape.Dot, Shape.Circle(2.0), Shape.Rect(2.0, 3.0)]\n\
             var total = 0.0\n\
             for s in shapes { total += area(s) }\n\
             let same = Shape.Rect(2.0, 3.0) == shapes[2]\n\
             var full = Slot.Full([1, 2])\n\
             return f\"{total} {same} {shapes} {full}\"\n\
         }",
    );
    assert_eq!(
        h.call_ok("run", &[]).as_str().unwrap(),
        "10.0 true [Shape.Dot, Shape.Circle(2.0), Shape.Rect(2.0, 3.0)] Slot.Full([1, 2])"
    );
    // Unit variants never allocate per construction: a `Shape.Dot` (also
    // as the default of a field) is a constant, shared by every value
    // built from it.
    let ptr = |v: &Value| match v {
        Value::Enum(e) => Rc::as_ptr(e) as *const u8,
        other => panic!("{other:?}"),
    };
    let dots = h.call_ok("dots", &[]).as_array().unwrap().borrow().to_vec();
    assert_eq!(ptr(&dots[0]), ptr(&dots[1]));
    let holders = h
        .call_ok("holders", &[Value::Int(1)])
        .as_array()
        .unwrap()
        .borrow()
        .to_vec();
    let slot = |v: &Value| v.as_struct().unwrap().field("slot").unwrap().clone();
    assert_eq!(ptr(&slot(&holders[0])), ptr(&slot(&holders[1])));
    assert_eq!(slot(&holders[0]).to_string(), "Slot.Empty");
    let e = dots[0].as_enum().unwrap();
    assert_eq!((e.tag(), e.variant(), e.payload().len()), (0, "Dot", 0));
    assert_eq!(format!("{e:?}"), "Shape.Dot");
}

#[test]
fn value_and_array_sizes() {
    assert_eq!(size_of::<Value>(), 24);
    assert_eq!(size_of::<Array>(), 32);
}
