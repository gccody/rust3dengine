//! Generic host functions (`HostRegistry::generic_function`): one parameter
//! of type `T` instantiated at the argument's static type, so hosts can take
//! and build script structs, enums and nested containers.

use spark::{HostRegistry, Instance, JitMode, RegistryError, Type, Value, Vm, compile, render_all};
use std::collections::BTreeMap;
use std::rc::Rc;

/// The host context: a key/value store of script values plus the type
/// names each call was instantiated at.
#[derive(Default)]
struct Store {
    values: BTreeMap<String, Value>,
    seen: Vec<String>,
}

fn no_entities(ty: &Type) -> Result<(), String> {
    fn has_entity(ty: &Type) -> bool {
        match ty {
            Type::Entity => true,
            Type::Array(e) => has_entity(e),
            Type::Map(kv) => has_entity(&kv.0) || has_entity(&kv.1),
            Type::Struct(s) => s.fields().iter().any(|f| has_entity(f.ty())),
            Type::Enum(e) => e
                .variants()
                .iter()
                .any(|v| v.fields().iter().any(has_entity)),
            _ => false,
        }
    }
    if has_entity(ty) {
        Err("entity handles cannot be stored".into())
    } else {
        Ok(())
    }
}

/// Rebuilds `v` (of type `ty`) field by field through the public
/// constructors, as a host converting from its own format would.
fn rebuild(v: &Value, ty: &Type) -> Option<Value> {
    match (v, ty) {
        (Value::Struct(s), Type::Struct(t)) => {
            let fields: Option<Vec<Value>> = s
                .fields()
                .iter()
                .zip(t.fields())
                .map(|(v, f)| rebuild(v, f.ty()))
                .collect();
            Value::new_struct(t, &fields?)
        }
        (Value::Enum(e), Type::Enum(t)) => {
            let def = t.variants().get(e.tag() as usize)?;
            let payload: Option<Vec<Value>> = e
                .payload()
                .iter()
                .zip(def.fields())
                .map(|(v, t)| rebuild(v, t))
                .collect();
            Value::new_enum(t, e.tag() as usize, &payload?)
        }
        (Value::Array(items), Type::Array(elem)) => {
            let items: Option<Vec<Value>> = items
                .borrow()
                .to_vec()
                .iter()
                .map(|v| rebuild(v, elem))
                .collect();
            Some(Value::array(items?))
        }
        (Value::Map(map), Type::Map(kv)) => {
            let entries: Option<Vec<(Value, Value)>> = map
                .borrow()
                .iter()
                .map(|(k, v)| Some((k.to_value(), rebuild(v, &kv.1)?)))
                .collect();
            Some(Value::map(entries?))
        }
        _ => Some(v.clone()),
    }
}

fn registry() -> HostRegistry<Store> {
    let mut r: HostRegistry<Store> = HostRegistry::new();
    r.generic_function(
        "store",
        "put",
        &[Some(Type::Str), None],
        Some(Type::Unit),
        no_entities,
        |s: &mut Store, a: &[Value], ty: &Type| {
            s.seen.push(ty.to_string());
            let key = a[0].as_str().ok_or("key")?.to_string();
            s.values.insert(key, a[1].deep_clone());
            Ok(Value::Unit)
        },
    )
    .unwrap();
    r.generic_function(
        "store",
        "get",
        &[Some(Type::Str), None],
        None,
        no_entities,
        |s: &mut Store, a: &[Value], ty: &Type| {
            s.seen.push(ty.to_string());
            let key = a[0].as_str().ok_or("key")?;
            Ok(match s.values.get(key) {
                Some(v) if v.matches_type(ty) => rebuild(v, ty).ok_or("rebuild failed")?,
                _ => a[1].clone(),
            })
        },
    )
    .unwrap();
    // Returns a value of the wrong type: the VM must catch it.
    r.generic_function(
        "store",
        "liar",
        &[None],
        None,
        |_| Ok(()),
        |_: &mut Store, _: &[Value], _: &Type| Ok(Value::Int(1)),
    )
    .unwrap();
    r
}

const SCRIPT: &str = r#"
struct Item { name: str, count: int = 1 }
enum Slot { Empty, Holding(Item), Pair(Item, Item) }
struct Inventory {
    items: [Item]
    slots: {str: Slot}
    grid: [[int]]
    weights: {int: float}
}

fn run() -> str {
    let inv = Inventory {
        items: [Item { name: "sword" }, Item { name: "potion", count: 3 }],
        slots: {"left": Slot.Holding(Item { name: "shield" }), "right": Slot.Empty},
        grid: [[1, 2], [3]],
        weights: {1: 0.5, 2: 2.0},
    }
    store.put("inv", inv)
    store.put("slot", Slot.Pair(Item { name: "a" }, Item { name: "b", count: 2 }))
    store.put("n", 7)
    let empty: [Item] = []
    let back = store.get("inv", Inventory { items: empty, slots: {}, grid: [], weights: {} })
    let slot = store.get("slot", Slot.Empty)
    let n = store.get("n", 0)
    let missing = store.get("nope", Item { name: "default" })
    let mismatch = store.get("n", "not an int")
    var out = str(back.items.len()) + " " + back.items[1].name + " " + str(back.items[1].count)
    match back.slots["left"] {
        Holding(i) => out += " " + i.name
        _ => out += " ?"
    }
    out += " " + str(back.grid[0][1]) + " " + str(back.weights[2])
    match slot {
        Pair(a, b) => out += " " + a.name + b.name + str(b.count)
        _ => out += " ?"
    }
    return out + " " + str(n) + " " + missing.name + " " + mismatch
}

fn lie() -> int { return store.liar(5) }
fn lie_str() -> str { return store.liar("x") }
"#;

fn compile_script(src: &str) -> Rc<spark::Module<Store>> {
    match compile(src, "test.spk", &registry()) {
        Ok(m) => Rc::new(m),
        Err(d) => panic!("{}", render_all(&d, src, "test.spk")),
    }
}

fn call(
    module: &Rc<spark::Module<Store>>,
    mode: JitMode,
    f: &str,
) -> (Result<Value, String>, Store) {
    let mut vm = Vm::new();
    vm.config_mut().jit = mode;
    let mut store = Store::default();
    let mut inst = Instance::new(Rc::clone(module), 1);
    inst.init_globals(&mut vm, &mut store).unwrap();
    let r = inst
        .call(&mut vm, f, &[], &mut store)
        .map_err(|e| e.to_string());
    (r, store)
}

#[test]
fn structs_enums_and_nested_containers_round_trip() {
    let module = compile_script(SCRIPT);
    for mode in [JitMode::Off, JitMode::Eager] {
        let (r, store) = call(&module, mode, "run");
        assert_eq!(
            r.unwrap(),
            Value::str("2 potion 3 shield 2 2.0 ab2 7 default not an int"),
            "{mode:?}"
        );
        assert_eq!(
            store.seen,
            [
                "Inventory",
                "Slot",
                "int",
                "Inventory",
                "Slot",
                "int",
                "Item",
                "str"
            ],
            "the host sees the type of each call"
        );
        let inv = store.values["inv"].as_struct().unwrap();
        assert_eq!(inv.ty().name(), "Inventory");
        assert!(inv.field("items").unwrap().as_array().is_some());
    }
}

#[test]
fn calls_are_imported_once_per_type() {
    let module = compile_script(
        "fn f() { store.put(\"a\", 1)\nstore.put(\"b\", 2)\nstore.put(\"c\", 1.5)\nstore.put(\"d\", [1]) }",
    );
    let listing = module.disassemble();
    let imports: std::collections::BTreeSet<&str> = listing
        .match_indices("import: ")
        .map(|(i, _)| &listing[i..i + 9])
        .collect();
    assert_eq!(imports.len(), 3, "one import per instantiation:\n{listing}");
}

#[test]
fn results_of_the_wrong_type_are_runtime_errors() {
    let module = compile_script(SCRIPT);
    for mode in [JitMode::Off, JitMode::Eager] {
        let (r, _) = call(&module, mode, "lie");
        assert_eq!(r.unwrap(), Value::Int(1), "an int is an int");
        let (r, _) = call(&module, mode, "lie_str");
        let e = r.unwrap_err();
        assert!(
            e.contains("store.liar") && e.contains("declared to return `str`"),
            "{e}"
        );
    }
}

fn errors(src: &str) -> String {
    match compile(src, "test.spk", &registry()) {
        Ok(_) => panic!("expected an error:\n{src}"),
        Err(d) => render_all(&d, src, "test.spk"),
    }
}

#[test]
fn rejected_and_unknown_types_are_compile_errors() {
    let e = errors("fn f(e: entity) { store.put(\"k\", e) }");
    assert!(
        e.contains(
            "`store.put` cannot take a value of type `entity`: entity handles cannot be stored"
        ),
        "{e}"
    );
    let e = errors("struct H { who: entity }\nfn f(e: entity) { store.put(\"k\", H { who: e }) }");
    assert!(e.contains("cannot take a value of type `H`"), "{e}");
    let e = errors("fn g() {}\nfn f() { store.put(\"k\", g()) }");
    assert!(e.contains("it has no value"), "{e}");
    // `T` comes from the argument alone: an empty literal has no type.
    let e = errors("fn f() { store.put(\"k\", []) }");
    assert!(e.contains("type"), "{e}");
    let e = errors("fn f() { store.put(\"k\") }");
    assert!(e.contains("expects 2 arguments, found 1"), "{e}");
    let e = errors("fn f() { store.put(1, 2) }");
    assert!(e.contains("str"), "{e}");
    // The result has the argument's type.
    let e = errors("fn f() -> str { return store.get(\"k\", 1) }");
    assert!(e.contains("int"), "{e}");
}

#[test]
fn registration_needs_exactly_one_type_parameter() {
    let mut r: HostRegistry<()> = HostRegistry::new();
    let f = |_: &mut (), _: &[Value], _: &Type| Ok(Value::Unit);
    for params in [&[][..], &[None, None][..], &[Some(Type::Int)][..]] {
        assert!(matches!(
            r.generic_function("m", "f", params, Some(Type::Unit), |_| Ok(()), f),
            Err(RegistryError::InvalidType(_))
        ));
    }
    r.generic_function("m", "f", &[None], None, |_| Ok(()), f)
        .unwrap();
    assert!(matches!(
        r.generic_function("m", "f", &[None], None, |_| Ok(()), f),
        Err(RegistryError::Duplicate(_))
    ));
    assert!(matches!(
        r.generic_function("m", "g", &[Some(Type::Unit), None], None, |_| Ok(()), f),
        Err(RegistryError::InvalidType(_))
    ));
}

#[test]
fn constructors_validate_fields_and_variants() {
    let module = compile_script(
        "struct P { x: int, tags: [str] }\nenum E { A, B(float) }\nfn f() { store.put(\"p\", P { x: 1, tags: [] })\nstore.put(\"e\", E.B(1.0)) }",
    );
    let (r, store) = call(&module, JitMode::Off, "f");
    r.unwrap();
    let p = store.values["p"].as_struct().unwrap();
    let ty = Rc::clone(p.ty());
    let tags = Value::array(vec![Value::str("a")]);
    assert!(Value::new_struct(&ty, &[Value::Int(2), tags.clone()]).is_some());
    assert!(
        Value::new_struct(&ty, &[Value::Int(2)]).is_none(),
        "missing field"
    );
    assert!(
        Value::new_struct(&ty, &[Value::Float(2.0), tags]).is_none(),
        "wrong type"
    );
    let ints = Value::array(vec![Value::Int(1)]);
    assert!(
        Value::new_struct(&ty, &[Value::Int(2), ints]).is_none(),
        "wrong element type"
    );
    let e = store.values["e"].as_enum().unwrap();
    let ty = Rc::clone(e.ty());
    assert_eq!(
        Value::new_enum(&ty, 0, &[])
            .unwrap()
            .as_enum()
            .unwrap()
            .variant(),
        "A"
    );
    assert!(Value::new_enum(&ty, 1, &[Value::Float(2.0)]).is_some());
    assert!(Value::new_enum(&ty, 1, &[]).is_none(), "missing payload");
    assert!(
        Value::new_enum(&ty, 0, &[Value::Int(1)]).is_none(),
        "extra payload"
    );
    assert!(Value::new_enum(&ty, 2, &[]).is_none(), "no such variant");
}
