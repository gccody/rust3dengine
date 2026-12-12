//! Host bindings: module/global functions, properties, methods, hooks and
//! error propagation, using a mock engine context.

mod common;

use common::*;
use glam::{Quat, Vec3};
use spark::{HostRegistry, Instance, RegistryError, Type, Value, Vm, compile};
use std::cell::Cell;
use std::rc::Rc;

#[test]
fn module_functions() {
    let src = "fn moving() -> bool { return input.key_down(\"W\") or input.key_down(\"S\") }";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("moving", &[]), Value::Bool(false));
    h.world.keys_down.push("S".into());
    assert_eq!(h.call_ok("moving", &[]), Value::Bool(true));
}

#[test]
fn global_host_functions_and_argument_coercion() {
    let src = "fn f() -> int { return host_add(2, 3) * 10 }\nfn g() -> float { return world.scale(2) }\nfn h() -> int { return make_list(4).len() }";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("f", &[]), Value::Int(50));
    // The int literal is widened to the host's declared float parameter.
    assert_eq!(h.call_ok("g", &[]), Value::Float(4.0));
    assert_eq!(h.call_ok("h", &[]), Value::Int(4));
}

#[test]
fn property_get_and_set() {
    let src = "
fn place() { self.position = vec3(1, 2, 3) }
fn read() -> vec3 { return self.position }
fn nudge() { self.position += vec3(1, 0, 0) }
fn other_x(o: entity) -> float { return o.position.x }
fn name_of(o: entity) -> str { return o.name }
";
    let mut h = Harness::new(src);
    h.call_ok("place", &[]);
    assert_eq!(h.world.positions[&SELF], Vec3::new(1.0, 2.0, 3.0));
    assert_eq!(
        h.call_ok("read", &[]),
        Value::Vec3(Vec3::new(1.0, 2.0, 3.0))
    );
    h.call_ok("nudge", &[]);
    assert_eq!(h.world.positions[&SELF], Vec3::new(2.0, 2.0, 3.0));
    assert_eq!(
        h.call_ok("other_x", &[Value::Entity(OTHER)]),
        Value::Float(10.0)
    );
    assert_eq!(
        h.call_ok("name_of", &[Value::Entity(OTHER)]),
        Value::str("goblin")
    );
    assert_eq!(
        h.call_ok("name_of", &[Value::Entity(SELF)]),
        Value::str("player")
    );
}

#[test]
fn component_read_modify_write_of_host_property() {
    let src = "
fn lift() { self.position.y += 1 }
fn set_x() { self.position.x = 5.0 }
fn scale_z() { self.position.z *= 3 }
fn spin(dt: float) { self.rotation = self.rotation * quat.from_euler(0.0, dt, 0.0) }
fn tilt() { self.rotation.w = 0.5 }
";
    let mut h = Harness::new(src);
    h.world.positions.insert(SELF, Vec3::new(1.0, 1.0, 2.0));
    let (g0, s0) = (h.world.getter_calls, h.world.setter_calls);
    h.call_ok("lift", &[]);
    assert_eq!(h.world.positions[&SELF], Vec3::new(1.0, 2.0, 2.0));
    // Exactly one get and one set per read-modify-write.
    assert_eq!(
        (h.world.getter_calls - g0, h.world.setter_calls - s0),
        (1, 1)
    );
    h.call_ok("set_x", &[]);
    h.call_ok("scale_z", &[]);
    assert_eq!(h.world.positions[&SELF], Vec3::new(5.0, 2.0, 6.0));
    h.call_ok("spin", &[Value::Float(std::f64::consts::FRAC_PI_2)]);
    let q = h.world.rotations[&SELF];
    assert!((q * Vec3::X).abs_diff_eq(Vec3::NEG_Z, 1e-5));
    h.world.rotations.insert(SELF, Quat::IDENTITY);
    h.call_ok("tilt", &[]);
    assert_eq!(h.world.rotations[&SELF].w, 0.5);
}

#[test]
fn host_methods_receive_the_receiver_first() {
    let src = "
fn push() { self.apply_force(vec3(0, 10, 0)) }
fn check(o: entity) -> bool { return o.has_tag(\"enemy\") }
";
    let mut h = Harness::new(src);
    h.call_ok("push", &[]);
    assert_eq!(h.world.forces, vec![(SELF, Vec3::new(0.0, 10.0, 0.0))]);
    assert_eq!(
        h.call_ok("check", &[Value::Entity(OTHER)]),
        Value::Bool(true)
    );
    assert_eq!(
        h.call_ok("check", &[Value::Entity(SELF)]),
        Value::Bool(false)
    );
}

#[test]
fn host_errors_become_runtime_errors_with_location() {
    let src = "fn f() {\n    let x = 1\n    world.fail(\"boom\")\n}\nfn g() -> int {\n    return world.bad_return()\n}\nfn h(e: entity) -> vec3 {\n    return e.position\n}\n";
    let mut h = Harness::new(src);
    let e = h.call("f", &[]).unwrap_err();
    assert_eq!(e.message, "host function `world.fail` failed: boom");
    assert_eq!((e.line(), e.col()), (3, 5));
    let e = h.call("g", &[]).unwrap_err();
    assert_eq!(
        e.message,
        "host function `world.bad_return` returned a value of type `str` but is declared to return `int`"
    );
    assert_eq!(e.line(), 6);
    let e = h.call("h", &[Value::Entity(999)]).unwrap_err();
    assert_eq!(
        e.message,
        "host function `entity.position` failed: entity 999 has no position"
    );
    assert_eq!(e.line(), 9);
}

#[test]
fn hooks_are_detected_and_invoked() {
    let src = "
var ticks = 0
var elapsed = 0.0
fn on_start() { world.log(\"start \" + self.name) }
fn on_update(dt: float) {
    ticks += 1
    elapsed += dt
}
fn on_collision(other: entity) {
    if other.has_tag(\"enemy\") { world.destroy(self) }
}
";
    let mut h = Harness::new(src);
    let hooks = h.hooks;
    assert!(h.inst.has_hook("on_start"));
    assert!(h.inst.has_hook_id(hooks.on_update));
    assert!(h.inst.has_hook_id(hooks.on_collision));
    assert!(!h.inst.has_hook_id(hooks.on_fixed_update));
    assert!(!h.inst.has_hook("on_destroy"));
    assert!(!h.inst.has_hook("not_a_hook"));
    assert_eq!(h.inst.module().hook_id("on_update"), Some(hooks.on_update));

    h.inst
        .call_hook(&mut h.vm, "on_start", &[], &mut h.world)
        .unwrap();
    assert_eq!(h.world.log, vec!["start player".to_string()]);
    for _ in 0..3 {
        h.inst
            .call_hook_id(
                &mut h.vm,
                hooks.on_update,
                &[Value::Float(0.25)],
                &mut h.world,
            )
            .unwrap();
    }
    // int widens to float for hook arguments too.
    h.inst
        .call_hook_id(&mut h.vm, hooks.on_update, &[Value::Int(1)], &mut h.world)
        .unwrap();
    assert_eq!(h.global("ticks"), Value::Int(4));
    assert_eq!(h.global("elapsed"), Value::Float(1.75));
    // Missing hooks are a cheap no-op.
    assert_eq!(
        h.inst
            .call_hook_id(&mut h.vm, hooks.on_destroy, &[], &mut h.world),
        Ok(Value::Unit)
    );
    h.inst
        .call_hook(
            &mut h.vm,
            "on_collision",
            &[Value::Entity(OTHER)],
            &mut h.world,
        )
        .unwrap();
    assert_eq!(h.world.destroyed, vec![SELF]);
    // Wrong arguments and undeclared hooks are errors.
    let e = h
        .inst
        .call_hook_id(&mut h.vm, hooks.on_update, &[], &mut h.world)
        .unwrap_err();
    assert!(e.message.contains("expects 1 argument"));
    let e = h
        .inst
        .call_hook(&mut h.vm, "on_teleport", &[], &mut h.world)
        .unwrap_err();
    assert_eq!(e.message, "`on_teleport` is not a declared hook");
}

#[test]
fn custom_hooks_are_validated() {
    let mut reg: HostRegistry<()> = HostRegistry::new();
    let hit = reg.hook("on_hit", &[Type::Entity, Type::Float]).unwrap();
    let ok = compile(
        "var dmg = 0.0\nfn on_hit(by: entity, amount: float) { dmg += amount }",
        "h.spark",
        &reg,
    )
    .unwrap();
    let bad = compile("fn on_hit(amount: float) { }", "h.spark", &reg).unwrap_err();
    assert!(
        bad[0]
            .message
            .contains("expected `fn on_hit(entity, float)`")
    );
    let mut vm = Vm::new();
    let mut inst = Instance::new(Rc::new(ok), 5);
    inst.init_globals(&mut vm, &mut ()).unwrap();
    inst.call_hook_id(
        &mut vm,
        hit,
        &[Value::Entity(2), Value::Float(3.5)],
        &mut (),
    )
    .unwrap();
    assert_eq!(inst.get_global("dmg"), Some(&Value::Float(3.5)));
}

#[test]
fn entity_valid_can_be_overridden_by_the_host() {
    let mut reg: HostRegistry<Vec<u64>> = HostRegistry::new();
    reg.method(
        Type::Entity,
        "valid",
        &[],
        Type::Bool,
        |alive: &mut Vec<u64>, args| {
            Ok(Value::Bool(
                alive.contains(&args[0].as_entity().unwrap_or(0)),
            ))
        },
    )
    .unwrap();
    let m = Rc::new(
        compile(
            "fn alive(e: entity) -> bool { return e.valid() }",
            "v.spark",
            &reg,
        )
        .unwrap(),
    );
    let mut vm = Vm::new();
    let mut alive = vec![3];
    let mut inst = Instance::new(m, 1);
    assert_eq!(
        inst.call(&mut vm, "alive", &[Value::Entity(3)], &mut alive),
        Ok(Value::Bool(true))
    );
    assert_eq!(
        inst.call(&mut vm, "alive", &[Value::Entity(4)], &mut alive),
        Ok(Value::Bool(false))
    );
}

#[test]
fn closures_can_capture_shared_state() {
    let counter = Rc::new(Cell::new(0));
    let mut reg: HostRegistry<()> = HostRegistry::new();
    let c = counter.clone();
    reg.global_function("bump", &[], Type::Int, move |_, _| {
        c.set(c.get() + 1);
        Ok(Value::Int(c.get()))
    })
    .unwrap();
    let m = Rc::new(
        compile(
            "fn run() -> int { bump()\nbump()\nreturn bump() }",
            "c.spark",
            &reg,
        )
        .unwrap(),
    );
    let mut vm = Vm::new();
    let mut inst = Instance::new(m, 1);
    assert_eq!(inst.call(&mut vm, "run", &[], &mut ()), Ok(Value::Int(3)));
    assert_eq!(counter.get(), 3);
}

#[test]
fn modules_outlive_the_registry() {
    let module = {
        let (reg, _) = registry();
        Rc::new(compile("fn f() -> int { return host_add(40, 2) }", "m.spark", &reg).unwrap())
    };
    let mut vm = Vm::new();
    let mut world = World::new();
    let mut inst = Instance::new(module, SELF);
    assert_eq!(inst.call(&mut vm, "f", &[], &mut world), Ok(Value::Int(42)));
}

#[test]
fn host_functions_can_take_and_return_arrays_and_strings() {
    let mut reg: HostRegistry<()> = HostRegistry::new();
    reg.global_function(
        "sum",
        &[Type::array(Type::Float)],
        Type::Float,
        |_, args| {
            let a = args[0].as_array().ok_or("expected array")?;
            Ok(Value::Float(
                a.borrow().iter().filter_map(|v| v.as_float()).sum(),
            ))
        },
    )
    .unwrap();
    reg.global_function("shout", &[Type::Str], Type::Str, |_, args| {
        Ok(Value::from(
            args[0].as_str().unwrap_or_default().to_uppercase(),
        ))
    })
    .unwrap();
    let m = Rc::new(
        compile(
            "fn f() -> float { return sum([1, 2.5, 3]) }\nfn g() -> str { return shout(\"hi\") }",
            "a.spark",
            &reg,
        )
        .unwrap(),
    );
    let mut vm = Vm::new();
    let mut inst = Instance::new(m, 1);
    assert_eq!(inst.call(&mut vm, "f", &[], &mut ()), Ok(Value::Float(6.5)));
    assert_eq!(inst.call(&mut vm, "g", &[], &mut ()), Ok(Value::str("HI")));
}

#[test]
fn hook_example_from_the_language_brief() {
    let src = r#"
export var speed: float = 5.0
export var target: entity
var timer = 0.0
let GRAVITY = 9.81
fn on_start() { world.log("spawned " + self.name) }
fn on_update(dt: float) {
    var dir = vec3(0, 0, 0)
    if input.key_down("W") { dir.z -= 1.0 } else if input.key_down("S") { dir.z += 1.0 }
    self.position += dir.normalized() * speed * dt
    for i in 0..10 { }
    timer += dt
    while timer > 1.0 { timer -= 1.0; break }
    let q = quat.from_euler(0.0, dt, 0.0)
    self.rotation = self.rotation * q
    let hits = [1, 2, 3]; hits.push(4); let n = hits.len()
}
fn on_collision(other: entity) { if other.has_tag("enemy") { world.destroy(self) } }
fn helper(a: float, b: float) -> float { return a * b }
"#;
    let mut h = Harness::new(src);
    let hooks = h.hooks;
    h.inst
        .call_hook_id(&mut h.vm, hooks.on_start, &[], &mut h.world)
        .unwrap();
    assert_eq!(h.world.log, vec!["spawned player".to_string()]);
    h.world.keys_down.push("W".into());
    h.inst
        .call_hook_id(
            &mut h.vm,
            hooks.on_update,
            &[Value::Float(0.5)],
            &mut h.world,
        )
        .unwrap();
    approx_v3(h.world.positions[&SELF], Vec3::new(0.0, 0.0, -2.5));
    h.inst
        .call_hook_id(
            &mut h.vm,
            hooks.on_collision,
            &[Value::Entity(OTHER)],
            &mut h.world,
        )
        .unwrap();
    assert_eq!(h.world.destroyed, vec![SELF]);
    assert_eq!(
        h.call_ok("helper", &[Value::Float(2.0), Value::Float(4.0)]),
        Value::Float(8.0)
    );
}

/// `name_arg` marks `str` arguments that name something the host knows;
/// the module lists the constants scripts pass there, with their spans.
#[test]
fn named_arguments_list_the_literals_scripts_pass() {
    let mut r: HostRegistry<()> = HostRegistry::new();
    r.function("input", "pressed", &[Type::Str], Type::Bool, |_, _| {
        Ok(Value::Bool(false))
    })
    .unwrap();
    r.method(
        Type::Entity,
        "play",
        &[Type::Int, Type::Str],
        Type::Unit,
        |_, _| Ok(Value::Unit),
    )
    .unwrap();
    r.name_arg("input.pressed", 0, "action").unwrap();
    r.name_arg("entity.play", 1, "state").unwrap();
    assert!(matches!(
        r.name_arg("input.nope", 0, "action"),
        Err(RegistryError::Unknown(_))
    ));
    assert!(matches!(
        r.name_arg("entity.play", 0, "state"),
        Err(RegistryError::Unknown(_))
    ));
    let src = "const JUMP = \"jump\"\nfn f(e: entity, s: str) {\n    if input.pressed(\"quiksave\") { }\n    if input.pressed(JUMP) { }\n    if input.pressed(s) { }\n    e.play(0, \"Run\")\n}\n";
    let m = compile(src, "t.spk", &r).unwrap();
    let lits: Vec<(&str, &str, &str)> = m
        .named_literals()
        .iter()
        .map(|l| {
            (
                &*l.kind,
                l.text.as_str(),
                &src[l.span.start as usize..l.span.end as usize],
            )
        })
        .collect();
    assert_eq!(
        lits,
        [
            ("action", "quiksave", "\"quiksave\""),
            ("action", "jump", "JUMP"),
            ("state", "Run", "\"Run\""),
        ]
    );
    assert_eq!(m.named_literals()[2].function, "entity.play");
}
