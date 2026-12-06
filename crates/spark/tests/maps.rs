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
fn bool_keyed_maps_iterate_each_key_once() {
    // The key `false` must not be mistaken for the loop's start marker.
    let v = run_body(
        "str",
        "let m = {false: 10, true: 20}\n var out = \"\"\n\
         for k, v in m { out += f\"{k}={v} \" }\n\
         let only = {false: 1}\n var n = 0\n\
         for a in only { for b in only { n += 1 } }\n\
         for k in m { for j in m { n += 10 } }\n\
         var none: {bool: int} = {}\n for k in none { n += 1000 }\n\
         return out + str(n)",
    );
    assert_eq!(v, Value::str("false=10 true=20 41"));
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

#[test]
fn has_get_and_remove_have_their_own_instructions() {
    let asm = compile_ok(
        "fn f(m: {int: int}, k: int) -> int {\n var n = m.get(k, 5)\n if m.has(k) { n += 1 }\n if m.remove(k) { n += 1 }\n return n\n}",
    )
    .disassemble();
    for instr in ["MapGetOr", "MapHas", "MapRemove"] {
        assert!(asm.contains(instr), "{instr} missing:\n{asm}");
    }
    assert!(!asm.contains("CallBuiltin"), "{asm}");
}

#[test]
fn map_operands_are_evaluated_left_to_right() {
    // The receiver is read before the key and the default run code that
    // replaces it.
    let src = "var g: {int: int} = {1: 10}\n\
               fn swap() -> int { g = {1: 99}\n return 1 }\n\
               fn get_first() -> int { return g.get(swap(), 0) }\n\
               fn has_first() -> bool { return g.has(swap()) }\n\
               fn default_last() -> int { return g.get(2, swap() + 1000) }\n\
               fn remove_first() -> bool { return g.remove(swap()) }\n\
               fn after() -> int { return g[1] }";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("get_first", &[]), Value::Int(10));
    assert_eq!(h.call_ok("has_first", &[]), Value::Bool(true));
    assert_eq!(h.call_ok("default_last", &[]), Value::Int(1001));
    // `g` is the fresh map now, and `remove` took the old one's key.
    assert_eq!(h.call_ok("after", &[]), Value::Int(99));
    assert_eq!(h.call_ok("remove_first", &[]), Value::Bool(true));
    assert_eq!(h.call_ok("after", &[]), Value::Int(99));
}

#[test]
fn string_keys_built_at_runtime_find_their_entries() {
    let v = run_body(
        "int",
        "var m: {str: int} = {}\n\
         for i in 0..3000 { m[\"key\" + str(i)] = i }\n\
         for i in 0..3000 { m[f\"k{i % 7}-{i}\"] = -i }\n\
         for i in 0..3000 { m[f\"n{10000 + i}\"] = i }\n\
         var acc = 0\n\
         for i in 0..3000 {\n acc += m.get(\"key\" + str(i), -1)\n if m.has(f\"k{i % 7}-{i}\") { acc += 1 }\n }\n\
         for i in 0..3000 step 3 { if m.remove(\"key\" + str(i)) { acc += 10000 } }\n\
         for i in 0..3000 step 3 { if m.has(\"key\" + str(i)) { return -1 } }\n\
         var last = 0\n var n = 0\n\
         for k, v in m {\n n += 1\n if k.starts_with(\"n\") {\n if v < last { return -2 }\n last = v\n }\n }\n\
         return acc * 10 + n % 10 + m.len()",
    );
    // 3000 + 3000 + 3000 keys, a third of the first kind removed (the
    // `n` keys come in ascending order of their numbers).
    let n = 9000 - 1000;
    let acc: i64 = (0..3000).sum::<i64>() + 3000 + 1000 * 10_000;
    assert_eq!(v, Value::Int(acc * 10 + n % 10 + n));
}

#[test]
fn big_int_maps_iterate_in_order_through_removal_and_reinsertion() {
    let v = run_body(
        "int",
        "var m: {int: int} = {}\n\
         for i in 0..5000 { m[(i * 7919) % 100003 - 50000] = i }\n\
         for i in 0..5000 step 2 { m.remove((i * 7919) % 100003 - 50000) }\n\
         for i in 0..5000 step 4 { m[(i * 7919) % 100003 - 50000] = -i }\n\
         var last = -1000000\n var n = 0\n var sum = 0\n\
         for k, v in m {\n if k <= last { return -1 }\n last = k\n n += 1\n sum += v\n }\n\
         if n != m.len() { return -2 }\n\
         return sum * 10000 + n",
    );
    let (mut n, mut sum) = (0, 0i64);
    // Odd i were never removed; every fourth i came back (with -i).
    for i in 0..5000i64 {
        if i % 2 == 1 {
            n += 1;
            sum += i;
        } else if i % 4 == 0 {
            n += 1;
            sum -= i;
        }
    }
    assert_eq!(v, Value::Int(sum * 10_000 + n));
}

#[test]
fn a_cleared_map_takes_any_kind_of_key_again() {
    let v = run_body(
        "str",
        "var m: {int: str} = {1: \"a\", 2: \"b\"}\n m.clear()\n m[5] = \"e\"\n m[3] = \"c\"\n\
         var e: {entity: int} = {}\n e[self] = 1\n e.clear()\n\
         return str(m) + str(e.len()) + str(m.has(1)) + str(m.get(3, \"?\"))",
    );
    assert_eq!(v, Value::str("{3: \"c\", 5: \"e\"}0falsec"));
}

#[test]
fn keys_of_different_kinds_hash_and_order_apart() {
    let v = run_body(
        "str",
        "var a: {int: int} = {7: 1}\n var b: {entity: int} = {}\n b[self] = 2\n\
         var c: {bool: int} = {true: 3}\n var d: {str: int} = {\"7\": 4}\n\
         return str(a.get(7, 0)) + str(b.get(self, 0)) + str(c.get(true, 0)) + str(c.get(false, -1)) + str(d.get(\"7\", 0)) + str(d.has(\"8\"))",
    );
    assert_eq!(v, Value::str("123-14false"));
}

#[test]
fn keys_at_the_ends_of_int_iterate_in_order_while_the_loop_changes_the_map() {
    // `hi` is removed before the loop reaches it; keys next to both ends
    // are added after the cursor passes the first.
    let v = run_body(
        "str",
        "let hi = 9223372036854775807\n let lo = -hi - 1\n\
         var m: {int: int} = {hi: 1, lo: 2, 0: 3}\n var out = \"\"\n\
         for k, v in m {\n  out += str(v)\n\
         if k == lo { m[lo + 1] = 5\n m[hi - 1] = 6\n m.remove(hi) }\n }\n\
         m[hi] = 7\n m[lo] = 8\n\
         var keys = \"\"\n for k in m { keys += str(m[k]) }\n\
         return out + \"|\" + keys + \"|\" + str(m.len()) + str(m.has(hi)) + str(m.get(lo, 0))",
    );
    assert_eq!(v, Value::str("2536|85367|5true8"));
}

#[test]
fn int_keys_a_whole_range_apart_and_runs_of_ascending_keys_iterate_in_order() {
    // Keys more than 2^38 apart cannot be sorted packed with a position.
    let v = run_body(
        "int",
        "var m: {int: int} = {}\n\
         for i in 0..3000 { m[(i * 7919) % 3001 * 1000000000000000 - 1500000000000000000] = i }\n\
         for i in 0..3000 step 3 { m.remove((i * 7919) % 3001 * 1000000000000000 - 1500000000000000000) }\n\
         var last = -9223372036854775807 - 1\n var n = 0\n var sum = 0\n\
         for k, v in m {\n if n > 0 and k <= last { return -1 }\n last = k\n n += 1\n sum += v\n }\n\
         if n != m.len() { return -2 }\n\
         return sum * 10000 + n",
    );
    let (mut n, mut sum) = (0i64, 0i64);
    for i in 0..3000i64 {
        if i % 3 != 0 {
            n += 1;
            sum += i;
        }
    }
    assert_eq!(v, Value::Int(sum * 10_000 + n));
    // Ids counting up, one stray key, then counting up again (and down).
    let v = run_body(
        "int",
        "var m: {int: int} = {}\n\
         for i in 100..200 { m[i] = i }\n m[5] = 5\n\
         for i in 300..400 { m[i] = i }\n for i in 0..50 { m[299 - i] = i }\n\
         var last = -1\n var n = 0\n var sum = 0\n\
         for k, v in m {\n if k <= last { return -1 }\n last = k\n n += 1\n sum += k\n }\n\
         return sum * 1000 + n",
    );
    let keys: Vec<i64> = [5].into_iter().chain(100..200).chain(250..400).collect();
    assert_eq!(
        v,
        Value::Int(keys.iter().sum::<i64>() * 1000 + keys.len() as i64)
    );
}
