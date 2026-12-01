//! Maps (`{K: V}`): literals, methods, indexing, iteration, reference
//! semantics, nested updates, budgets and misuse errors.

mod common;

use common::*;
use spark::{Type, Value, VmConfig};

#[test]
fn literals_methods_and_indexing() {
    let v = run_body(
        "str",
        "var m = {\"b\": 2, \"a\": 1}\n m[\"c\"] = 3\n m[\"a\"] += 10\n m.set(\"d\", 4)\n\
         let had = m.remove(\"b\")\n let again = m.remove(\"b\")\n\
         return str(m) + \" \" + str(m.len()) + \" \" + str(m.has(\"a\")) + \" \" + str(m.get(\"zz\", -1)) + \" \" + str(m.keys()) + \" \" + str(m.values()) + \" \" + str(had) + str(again)",
    );
    assert_eq!(
        v,
        Value::str(
            "{\"a\": 11, \"c\": 3, \"d\": 4} 3 true -1 [\"a\", \"c\", \"d\"] [11, 3, 4] truefalse"
        )
    );
}

#[test]
fn keys_of_every_kind_are_ordered() {
    let v = run_body(
        "str",
        "let a = {3: \"c\", -1: \"a\", 2: \"b\"}\n let b = {true: 1, false: 0}\n var c: {entity: float} = {}\n c[self] = 1.5\n\
         return str(a) + str(b) + str(c)",
    );
    assert_eq!(
        v,
        Value::str("{-1: \"a\", 2: \"b\", 3: \"c\"}{false: 0, true: 1}{entity(1): 1.5}")
    );
}

#[test]
fn iteration_is_in_key_order_and_tolerates_changes() {
    let v = run_body(
        "str",
        "var m = {5: 50, 1: 10, 3: 30}\n var out = \"\"\n\
         for k, v in m {\n  out += f\"{k}={v} \"\n  if k == 1 { m[4] = 40\n m.remove(5) }\n }\n\
         var keys = \"\"\n for k in m { keys += str(k) }\n return out + \"| \" + keys",
    );
    // Keys added after the cursor are visited, removed ones are not.
    assert_eq!(v, Value::str("1=10 3=30 4=40 | 134"));
}

#[test]
fn maps_have_reference_semantics() {
    let v = run_body(
        "int",
        "let a: {str: int} = {}\n let b = a\n b[\"x\"] = 7\n return a[\"x\"]",
    );
    assert_eq!(v, Value::Int(7));
}

#[test]
fn map_of_structs_and_arrays() {
    let src = "struct E { hp: int = 10\n pos: vec3 }\nvar enemies: {int: E}\nvar lists: {str: [int]}\n\
               fn f() -> str {\n enemies[1] = E { }\n enemies[2] = E { hp: 3 }\n enemies[1].hp -= 4\n enemies[2].pos.y = 2.0\n\
               lists[\"a\"] = []\n lists[\"a\"].push(5)\n lists[\"a\"][0] += 1\n\
               return str(enemies[1].hp) + \" \" + str(enemies[2]) + \" \" + str(lists)\n}";
    let mut h = Harness::new(src);
    assert_eq!(
        h.call_ok("f", &[]),
        Value::str("6 E { hp: 3, pos: vec3(0.0, 2.0, 0.0) } {\"a\": [6]}")
    );
}

#[test]
fn missing_keys_are_runtime_errors() {
    let e = run_err("int", "let m = {\"a\": 1}\n return m[\"b\"]");
    assert_eq!(
        e.message,
        "key \"b\" not found in map (use `has` or `get` with a default)"
    );
    assert_eq!(e.line(), 3);
    let e = run_err("int", "var m = {1: 1}\n m[2] += 1\n return 0");
    assert!(e.message.contains("key 2 not found"));
}

#[test]
fn map_growth_is_charged_against_the_allocation_budget() {
    let src = "fn fill(n: int) -> int {\n var m: {int: int} = {}\n for i in 0..n { m[i] = i }\n return m.len()\n}";
    let mut h = Harness::new(src);
    h.vm = spark::Vm::with_config(VmConfig {
        max_allocation_bytes: Some(10_000),
        ..VmConfig::default()
    });
    assert_eq!(h.call_ok("fill", &[Value::Int(10)]), Value::Int(10));
    let e = h.call("fill", &[Value::Int(100_000)]).unwrap_err();
    assert!(e.message.contains("memory limit exceeded"), "{e}");
}

#[test]
fn host_functions_can_take_and_return_maps() {
    let mut reg: spark::HostRegistry<()> = spark::HostRegistry::new();
    reg.global_function("counts", &[], Type::map(Type::Str, Type::Int), |_, _| {
        Ok(Value::map([(Value::str("x"), Value::Int(2))]))
    })
    .unwrap();
    reg.global_function(
        "total",
        &[Type::map(Type::Str, Type::Int)],
        Type::Int,
        |_, args| {
            let m = args[0].as_map().ok_or("map")?.borrow();
            Ok(Value::Int(m.values().filter_map(Value::as_int).sum()))
        },
    )
    .unwrap();
    let src = "fn f() -> int {\n var m = counts()\n m[\"y\"] = 5\n return total(m)\n}";
    let m = std::rc::Rc::new(spark::compile(src, "m.spk", &reg).unwrap());
    let mut vm = spark::Vm::new();
    let mut inst = spark::Instance::new(m, 1);
    assert_eq!(
        inst.call(&mut vm, "f", &[], &mut ()).unwrap(),
        Value::Int(7)
    );
    // Arguments from the host are checked deeply.
    let bad = Value::map([(Value::str("x"), Value::str("no"))]);
    let src2 = "fn g(m: {str: int}) -> int { return m.len() }";
    let m2 = std::rc::Rc::new(spark::compile(src2, "m.spk", &reg).unwrap());
    let mut inst2 = spark::Instance::new(m2, 1);
    assert!(inst2.call(&mut vm, "g", &[bad], &mut ()).is_err());
}

#[test]
fn map_misuse_errors() {
    assert_error(
        "fn f() {\n let m = {}\n}",
        "cannot infer the type of an empty map",
        2,
        10,
    );
    assert_error(
        "fn f() {\n var m: {float: int}\n}",
        "`float` cannot be a map key",
        2,
        10,
    );
    assert_error(
        "fn f() {\n let m = {1.5: 2}\n}",
        "`float` cannot be a map key",
        2,
        11,
    );
    assert_error(
        "fn f() {\n let m = {\"a\": 1}\n let x = m[1]\n}",
        "mismatched types: expected `str`, found `int`",
        3,
        12,
    );
    assert_error(
        "fn f() {\n let m = {\"a\": 1, \"a\": 2}\n}",
        "duplicate key a in map literal",
        2,
        19,
    );
    assert_error(
        "fn f() {\n let m = {\"a\": 1}\n m.push(1)\n}",
        "unknown method `push` on type `{str: int}`",
        3,
        4,
    );
    assert_error(
        "fn f() {\n let m = {\"a\": 1}\n let b = m == m\n}",
        "operator `==` cannot be applied to types `{str: int}` and `{str: int}`",
        3,
        10,
    );
    assert_error(
        "const M = {1: 2}",
        "constant `M` cannot be an array or a map",
        1,
        11,
    );
    assert_error(
        "fn f() {\n for k, v in 0..3 { }\n}",
        "a range loop has one variable",
        2,
        9,
    );
}
