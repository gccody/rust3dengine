//! Instances: exports and defaults, independent per-instance state and hot
//! reload state migration.

mod common;

use common::*;
use glam::{Quat, Vec3};
use spark::{ExportError, ExportInfo, INVALID_ENTITY, Instance, Type, Value, Vm};
use std::rc::Rc;

#[test]
fn export_metadata_and_defaults() {
    let m = compile_ok(
        "
export var speed: float = 5
export var jumps = 2
export var label = \"hero\"
export var offset = vec3(0, -1.5, 2) * 2
export var facing = quat.identity()
export var target: entity
export var enabled: bool
export var angle = -math.pi() / 4
var hidden = 3
let CONST = 1
",
    );
    let names: Vec<&str> = m.exports().iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "speed", "jumps", "label", "offset", "facing", "target", "enabled", "angle"
        ]
    );
    assert_eq!(
        m.exports()[0],
        ExportInfo {
            name: "speed".into(),
            ty: Type::Float,
            default: Value::Float(5.0),
            asset: None,
        }
    );
    assert_eq!(m.exports()[1].default, Value::Int(2));
    assert_eq!(m.exports()[2].default, Value::str("hero"));
    assert_eq!(
        m.exports()[3].default,
        Value::Vec3(Vec3::new(0.0, -3.0, 4.0))
    );
    assert_eq!(m.exports()[4].default, Value::from(Quat::IDENTITY));
    assert_eq!(m.exports()[5].default, Value::Entity(INVALID_ENTITY));
    assert_eq!(m.exports()[6].default, Value::Bool(false));
    assert_eq!(
        m.exports()[7].default,
        Value::Float(-std::f64::consts::FRAC_PI_4)
    );
    assert_eq!(m.globals().len(), 10);
    assert!(m.globals()[8].mutable && !m.globals()[8].exported);
    assert!(!m.globals()[9].mutable);
}

#[test]
fn exports_can_be_read_and_written() {
    let src = "export var speed = 1.5\nexport var name = \"a\"\nvar secret = 1\nlet K = 2\nfn get() -> float { return speed }";
    let mut h = Harness::new(src);
    assert_eq!(h.inst.get_export("speed"), Some(&Value::Float(1.5)));
    h.inst.set_export("speed", Value::Float(9.0)).unwrap();
    assert_eq!(h.call_ok("get", &[]), Value::Float(9.0));
    // int → float widening for convenience (e.g. values from JSON).
    h.inst.set_export("speed", Value::Int(3)).unwrap();
    assert_eq!(h.inst.get_export("speed"), Some(&Value::Float(3.0)));
    assert_eq!(
        h.inst.set_export("speed", Value::str("fast")),
        Err(ExportError::TypeMismatch {
            name: "speed".into(),
            expected: Type::Float,
            found: "str"
        })
    );
    assert_eq!(
        h.inst.set_export("secret", Value::Int(1)),
        Err(ExportError::Unknown("secret".into()))
    );
    assert_eq!(h.inst.get_export("secret"), None);
    let all: Vec<(String, Value)> = h
        .inst
        .exports()
        .map(|(n, v)| (n.to_string(), v.clone()))
        .collect();
    assert_eq!(
        all,
        vec![
            ("speed".to_string(), Value::Float(3.0)),
            ("name".to_string(), Value::str("a"))
        ]
    );
    // Non-exported globals are reachable through the global API.
    h.inst.set_global("secret", Value::Int(7)).unwrap();
    assert_eq!(h.inst.get_global("secret"), Some(&Value::Int(7)));
    assert_eq!(
        h.inst.set_global("K", Value::Int(3)),
        Err(ExportError::Immutable("K".into()))
    );
    assert_eq!(
        h.inst.set_global("nope", Value::Int(3)),
        Err(ExportError::Unknown("nope".into()))
    );
    assert!(
        ExportError::Immutable("K".into())
            .to_string()
            .contains("immutable")
    );
}

#[test]
fn many_instances_share_one_module_with_independent_state() {
    let module = compile_ok(
        "export var step = 1\nvar count = 0\nvar items: [int] = []\nfn on_update(dt: float) { count += step\n items.push(count) }\nfn get() -> int { return count * 1000 + items.len() }",
    );
    let (_, hooks) = registry();
    let mut vm = Vm::new();
    let mut world = World::new();
    let mut instances: Vec<Instance<World>> = (0..100)
        .map(|i| {
            let mut inst = Instance::new(Rc::clone(&module), 1000 + i);
            inst.init_globals(&mut vm, &mut world).unwrap();
            inst.set_export("step", Value::Int(i64::try_from(i).unwrap()))
                .unwrap();
            inst
        })
        .collect();
    assert_eq!(Rc::strong_count(&module), 101);
    for _ in 0..3 {
        for inst in &mut instances {
            inst.call_hook_id(&mut vm, hooks.on_update, &[Value::Float(0.016)], &mut world)
                .unwrap();
        }
    }
    for (i, inst) in instances.iter_mut().enumerate() {
        let expected = i64::try_from(i).unwrap() * 3 * 1000 + 3;
        assert_eq!(
            inst.call(&mut vm, "get", &[], &mut world),
            Ok(Value::Int(expected))
        );
        assert_eq!(inst.self_entity(), 1000 + u64::try_from(i).unwrap());
    }
}

#[test]
fn self_is_bound_per_instance() {
    let module = compile_ok("fn me() -> entity { return self }");
    let mut vm = Vm::new();
    let mut world = World::new();
    let mut a = Instance::new(Rc::clone(&module), 7);
    let mut b = Instance::new(module, 8);
    assert_eq!(a.call(&mut vm, "me", &[], &mut world), Ok(Value::Entity(7)));
    assert_eq!(b.call(&mut vm, "me", &[], &mut world), Ok(Value::Entity(8)));
    b.set_self_entity(9);
    assert_eq!(b.call(&mut vm, "me", &[], &mut world), Ok(Value::Entity(9)));
}

#[test]
fn new_instance_has_constant_values_before_init() {
    let module = compile_ok("export var a = 4\nvar b = a + 1\nvar c = host_add(1, 2)");
    let mut vm = Vm::new();
    let mut world = World::new();
    let mut inst = Instance::new(module, SELF);
    assert_eq!(inst.get_global("a"), Some(&Value::Int(4)));
    // Initializers that read other globals or call functions run in
    // `init_globals`; until then the global holds its type's default.
    assert_eq!(inst.get_global("b"), Some(&Value::Int(0)));
    assert_eq!(inst.get_global("c"), Some(&Value::Int(0)));
    inst.init_globals(&mut vm, &mut world).unwrap();
    assert_eq!(inst.get_global("b"), Some(&Value::Int(5)));
    assert_eq!(inst.get_global("c"), Some(&Value::Int(3)));
}

#[test]
fn global_initializer_errors_are_reported() {
    let module = compile_ok("var a = [1, 2]\nvar b = a[5]");
    let mut vm = Vm::new();
    let mut world = World::new();
    let mut inst = Instance::new(module, SELF);
    let e = inst.init_globals(&mut vm, &mut world).unwrap_err();
    assert_eq!(e.message, "index 5 out of bounds for array of length 2");
    assert_eq!(e.line(), 2);
    assert_eq!(e.trace[0].function, "<init b>");
}

const V1: &str = "
export var speed = 5.0
var counter = 0
var path: [vec3] = []
var label = \"v1\"
var removed_later = 1
let VERSION = 1
fn on_update(dt: float) {
    counter += 1
    path.push(vec3(1, 2, 3))
}
fn describe() -> str { return \"v1 \" + str(counter) }
";

const V2: &str = "
export var speed = 8.0
var counter = 0
var path: [vec3] = []
var label = 42
var fresh = counter * 100
let VERSION = 2
fn on_update(dt: float) { counter += 10 }
fn describe() -> str { return \"v2 \" + str(counter) + \" \" + str(fresh) + \" \" + str(VERSION) + \" \" + str(label) }
";

#[test]
fn hot_reload_migrates_matching_globals() {
    let mut h = Harness::new(V1);
    let hooks = h.hooks;
    h.inst.set_export("speed", Value::Float(12.0)).unwrap();
    for _ in 0..3 {
        h.inst
            .call_hook_id(
                &mut h.vm,
                hooks.on_update,
                &[Value::Float(0.1)],
                &mut h.world,
            )
            .unwrap();
    }
    assert_eq!(h.call_ok("describe", &[]), Value::str("v1 3"));

    let v2 = compile_ok(V2);
    let (mut new_inst, report) = h.inst.migrate(v2, &mut h.vm, &mut h.world).unwrap();
    assert_eq!(report.preserved, vec!["speed", "counter", "path"]);
    assert_eq!(report.reset, vec!["label", "VERSION"]);
    assert_eq!(report.added, vec!["fresh"]);
    assert_eq!(report.removed, vec!["removed_later"]);

    // Exported values edited in the editor survive even if the default changed.
    assert_eq!(new_inst.get_export("speed"), Some(&Value::Float(12.0)));
    assert_eq!(
        new_inst
            .get_global("path")
            .unwrap()
            .to_string()
            .matches("vec3")
            .count(),
        3
    );
    // New globals run their initializer and may read preserved values.
    assert_eq!(new_inst.get_global("fresh"), Some(&Value::Int(300)));
    // `let` constants and type-changed globals take the new initializer.
    assert_eq!(new_inst.get_global("VERSION"), Some(&Value::Int(2)));
    assert_eq!(new_inst.get_global("label"), Some(&Value::Int(42)));
    assert_eq!(new_inst.self_entity(), SELF);

    // The new code runs against the migrated state.
    new_inst
        .call_hook_id(
            &mut h.vm,
            hooks.on_update,
            &[Value::Float(0.1)],
            &mut h.world,
        )
        .unwrap();
    assert_eq!(
        new_inst.call(&mut h.vm, "describe", &[], &mut h.world),
        Ok(Value::str("v2 13 300 2 42"))
    );
}

#[test]
fn hot_reload_deep_copies_arrays() {
    let mut h = Harness::new("var items = [[1], [2]]\nfn add() { items[0].push(9) }");
    let new_module = compile_ok("var items = [[1], [2]]\nfn add() { items[0].push(9) }");
    let (mut new_inst, _) = h.inst.migrate(new_module, &mut h.vm, &mut h.world).unwrap();
    new_inst.call(&mut h.vm, "add", &[], &mut h.world).unwrap();
    assert_eq!(h.global("items").to_string(), "[[1], [2]]");
    assert_eq!(
        new_inst.get_global("items").unwrap().to_string(),
        "[[1, 9], [2]]"
    );
}

#[test]
fn hot_reload_propagates_initializer_errors() {
    let h = Harness::new("var a = 1");
    let mut vm = Vm::new();
    let mut world = World::new();
    let broken = compile_ok("var a = 1\nvar b = int(\"x\")");
    let e = h.inst.migrate(broken, &mut vm, &mut world).unwrap_err();
    assert_eq!(e.message, "cannot convert \"x\" to int");
}

#[test]
fn hot_reload_to_identical_module_preserves_everything() {
    let mut h = Harness::new(V1);
    h.call_ok("on_update", &[Value::Float(0.1)]);
    let (mut new_inst, report) = h
        .inst
        .migrate(compile_ok(V1), &mut h.vm, &mut h.world)
        .unwrap();
    assert_eq!(report.preserved.len(), 5);
    assert_eq!(report.reset, vec!["VERSION"]);
    assert!(report.added.is_empty() && report.removed.is_empty());
    assert_eq!(
        new_inst.call(&mut h.vm, "describe", &[], &mut h.world),
        Ok(Value::str("v1 1"))
    );
}

#[test]
fn enum_exports_are_stored_by_variant_name() {
    let src = "enum Mode { Idle, Patrol, Chase }\nexport var mode = Mode.Patrol\nexport var other: Mode\nfn is_chasing() -> bool { return mode == Mode.Chase }";
    let mut h = Harness::new(src);
    let m = h.inst.module().clone();
    let info = &m.exports()[0];
    let Type::Enum(e) = &info.ty else {
        panic!("enum export has type {}", info.ty)
    };
    let names: Vec<&str> = e.variants().iter().map(|v| v.name()).collect();
    assert_eq!(names, ["Idle", "Patrol", "Chase"]);
    assert_eq!(info.default.export_variant_name(), Some("Patrol"));
    // Without an initializer the first variant is the default.
    assert_eq!(m.exports()[1].default.export_variant_name(), Some("Idle"));
    // Editors and scene files store the variant's name.
    h.inst.set_export("mode", Value::str("Chase")).unwrap();
    assert_eq!(h.call_ok("is_chasing", &[]), Value::Bool(true));
    assert_eq!(
        h.inst
            .get_export("mode")
            .and_then(Value::export_variant_name),
        Some("Chase")
    );
    // A renamed or removed variant is a type mismatch, the default stays.
    assert!(matches!(
        h.inst.set_export("mode", Value::str("Sleep")),
        Err(ExportError::TypeMismatch { .. })
    ));
    assert!(matches!(
        h.inst.set_export("mode", Value::Int(1)),
        Err(ExportError::TypeMismatch { .. })
    ));
    // The value itself is accepted too (live edits from an inspector).
    let idle = Value::str("Idle").coerce_export(&info.ty).unwrap();
    h.inst.set_export("mode", idle).unwrap();
    assert_eq!(h.call_ok("is_chasing", &[]), Value::Bool(false));
}

#[test]
fn enums_with_payloads_cannot_be_exported() {
    let d = compile_errs("enum Hit { Miss, Damage(int) }\nexport var last = Hit.Miss");
    assert!(
        d.iter().any(|d| d.message.contains("cannot be exported")
            && d.notes.iter().any(|n| n.contains("carry no values"))),
        "{d:?}"
    );
}

#[test]
fn asset_typed_exports_name_their_kind_and_are_strings() {
    let src = "export var enemy: prefab = \"prefabs/grunt.prefab.ron\"\nexport var hit: sound\nexport var plain = \"x\"\nfn path() -> str { let p: str = enemy\n return p + \"!\" }\nfn take(s: sound) -> str { return s }";
    let mut h = Harness::new(src);
    let m = h.inst.module().clone();
    let kinds: Vec<(&str, Option<&str>, &Type)> = m
        .exports()
        .iter()
        .map(|e| (e.name.as_str(), e.asset.as_deref(), &e.ty))
        .collect();
    assert_eq!(
        kinds,
        [
            ("enemy", Some("prefab"), &Type::Str),
            ("hit", Some("sound"), &Type::Str),
            ("plain", None, &Type::Str)
        ]
    );
    assert_eq!(m.exports()[1].default, Value::str(""));
    assert_eq!(
        h.call_ok("path", &[]),
        Value::str("prefabs/grunt.prefab.ron!")
    );
    assert_eq!(
        h.call_ok("take", &[Value::str("a.wav")]),
        Value::str("a.wav")
    );
    assert!(m.warnings().is_empty(), "{:?}", m.warnings());
}

#[test]
fn value_typed_exports_name_their_kind_and_keep_their_type() {
    let src = "export var tint: color = vec3(1, 0.5, 0)\nexport var plain = vec3(0, 0, 0)\nfn red(c: color) -> float { return c.x }\nfn g() -> float { let c: vec3 = tint\n return c.y }";
    let mut h = Harness::new(src);
    let m = h.inst.module().clone();
    let kinds: Vec<(&str, Option<&str>, &Type)> = m
        .exports()
        .iter()
        .map(|e| (e.name.as_str(), e.asset.as_deref(), &e.ty))
        .collect();
    assert_eq!(
        kinds,
        [
            ("tint", Some("color"), &Type::Vec3),
            ("plain", None, &Type::Vec3)
        ]
    );
    assert_eq!(h.call_ok("g", &[]), Value::Float(0.5));
    assert!(m.warnings().is_empty(), "{:?}", m.warnings());
    // A colour is a vec3: a number is not one.
    let d = compile_errs("export var tint: color = 3.0");
    assert!(!d.is_empty());
    // A struct named like the value type is that struct.
    let m = compile_ok("struct color { r: float }\nexport var c: color");
    assert_eq!(m.exports()[0].name, "c.r");
    assert_eq!(m.exports()[0].asset, None);
    // Struct fields keep the asset or value type they were declared with,
    // for editors of data built from the struct.
    let m = compile_ok("struct Item { tint: color, drop: prefab, n: int }");
    let fields: Vec<(&str, Option<&str>, &Type)> = m.structs()[0]
        .fields()
        .iter()
        .map(|f| (f.name(), f.asset(), f.ty()))
        .collect();
    assert_eq!(
        fields,
        [
            ("tint", Some("color"), &Type::Vec3),
            ("drop", Some("prefab"), &Type::Str),
            ("n", None, &Type::Int)
        ]
    );
}

#[test]
fn asset_typed_defaults_of_another_kind_are_warned() {
    let m = compile_ok(
        "export var enemy: prefab = \"art/grunt.png\"\nexport var ok: prefab = \"a/B.PREFAB.RON\"",
    );
    let msgs: Vec<String> = m
        .warnings()
        .iter()
        .map(|w| format!("{} | {}", w.message, w.notes.join(" ")))
        .collect();
    assert_eq!(msgs.len(), 1, "{msgs:?}");
    assert!(
        msgs[0].contains("`art/grunt.png` is not a prefab file"),
        "{msgs:?}"
    );
    assert!(msgs[0].contains("`.prefab.ron`"), "{msgs:?}");
}

#[test]
fn script_types_shadow_asset_type_names() {
    // A struct named like an asset type is that struct, not a path.
    let m = compile_ok("struct prefab { n: int }\nexport var p: prefab");
    assert_eq!(m.exports()[0].name, "p.n");
    assert_eq!(m.exports()[0].asset, None);
}
