//! Values keep their declared types whatever faults happen, receivers of a
//! broadcast are isolated from each other, compound assignments and `mut fn`
//! calls never write back stale containers, and operations on deep types
//! with shared sub-types stay within the budgets.

mod common;

use common::*;
use spark::{
    Delivery, HostRegistry, Instance, Message, MessageTarget, Module, SourceMap, Value, Vm,
    VmConfig, compile, compile_with_imports,
};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Every global of the instance still holds a value of its declared type.
#[track_caller]
fn assert_typed<C>(inst: &Instance<C>, context: &str) {
    for g in inst.module().globals() {
        let v = inst.get_global(&g.name).expect("global exists");
        assert!(
            v.matches_type(&g.ty),
            "{context}: `{}` holds {v} which is not a `{}`",
            g.name,
            g.ty
        );
    }
}

const PLACES: &str = "
struct In { x: int, v: vec3 }
struct S { inner: In, hp: int, tags: [int] }
var g = S { }
var snap = S { }
var arr: [S] = [S { }, S { }]
var m: {str: S} = {\"a\": S { }}
var deep = S { }
fn spin_global() { while true { g.hp += 1 } }
fn spin_nested() { while true { g.inner.x += 1 } }
fn spin_component() { while true { g.inner.v.y += 1.0 } }
fn spin_array() { while true { arr[1].inner.x += 1 } }
fn spin_map() { while true { m[\"a\"].hp -= 1 } }
fn spin_assign() { var i = 0\n while true { i += 1\n deep.inner.x = i } }
fn spin_shared() { while true { snap = g\n g.inner.x = 5\n arr[0] = arr[1]\n arr[1].hp = 3\n m[\"b\"] = m[\"a\"]\n m[\"a\"].inner.v.x = 1.0 } }
fn spin_alloc() { var junk: [int] = []\n while true { snap = g\n g.inner.x += 1\n junk.push(1) } }
";

#[test]
fn budget_faults_never_leave_unit_in_a_typed_place() {
    let module = compile_ok(PLACES);
    let fns = [
        "spin_global",
        "spin_nested",
        "spin_component",
        "spin_array",
        "spin_map",
        "spin_assign",
        "spin_shared",
        "spin_alloc",
    ];
    let mut world = World::new();
    for f in fns {
        // Instruction budget: every instruction of the loop body is hit.
        for budget in 1..160u64 {
            let mut vm = Vm::with_config(VmConfig {
                instruction_budget: Some(budget),
                ..VmConfig::default()
            });
            let mut inst = Instance::new(Rc::clone(&module), SELF);
            vm.config_mut().instruction_budget = None;
            inst.init_globals(&mut vm, &mut world).unwrap();
            vm.config_mut().instruction_budget = Some(budget);
            let e = inst.call(&mut vm, f, &[], &mut world).unwrap_err();
            assert!(e.message.contains("budget exceeded"), "{f}: {e}");
            assert_typed(&inst, &format!("{f} with instruction budget {budget}"));
        }
        // Memory budget: copy-on-write clones fail at every size.
        for bytes in (0..2048u64).step_by(16) {
            let mut vm = Vm::with_config(VmConfig {
                instruction_budget: Some(100_000),
                max_allocation_bytes: None,
                ..VmConfig::default()
            });
            let mut inst = Instance::new(Rc::clone(&module), SELF);
            inst.init_globals(&mut vm, &mut world).unwrap();
            vm.config_mut().max_allocation_bytes = Some(bytes);
            let _ = inst.call(&mut vm, f, &[], &mut world);
            assert_typed(&inst, &format!("{f} with allocation budget {bytes}"));
        }
    }
}

#[test]
fn faults_after_a_fault_free_update_keep_the_update() {
    // A deferred allocation fault is raised after the write-back: the
    // updated value is in place.
    let src = "struct S { a: int, b: int }\nvar g = S { }\nvar snap = S { }\nfn go() { snap = g\n g.a = 5 }";
    let mut h = Harness::new(src);
    h.vm.config_mut().max_allocation_bytes = Some(8);
    let e = h.call("go", &[]).unwrap_err();
    assert!(e.message.contains("memory limit exceeded"), "{e}");
    assert_eq!(h.global("g").to_string(), "S { a: 5, b: 0 }");
    assert_eq!(h.global("snap").to_string(), "S { a: 0, b: 0 }");
}

#[test]
fn compound_assignment_keeps_changes_made_by_the_right_hand_side() {
    let src = "struct S { hp: int, mp: int }\nvar g = S { }\nvar arr: [S] = [S { hp: 1 }, S { hp: 2 }]\nvar v = vec3(1, 2, 3)\n\
               fn h() -> int { g.mp = 9\n return 3 }\n\
               fn shrink() -> int { arr.remove(0)\n arr.push(S { hp: 100 })\n return 5 }\n\
               fn bump_z() -> float { v.z = 7.0\n return 1.0 }\n\
               fn sibling() -> str { g.hp += h()\n return str(g) }\n\
               fn shifted() -> str { arr[0].hp += shrink()\n return str(arr) }\n\
               fn component() -> vec3 { v.x += bump_z()\n return v }";
    let mut h = Harness::new(src);
    assert_eq!(h.call_ok("sibling", &[]), Value::str("S { hp: 3, mp: 9 }"));
    // The element that shifted into slot 0 is the one updated, and the
    // pushed element is untouched.
    assert_eq!(
        h.call_ok("shifted", &[]),
        Value::str("[S { hp: 7, mp: 0 }, S { hp: 100, mp: 0 }]")
    );
    assert_eq!(
        h.call_ok("component", &[]),
        Value::Vec3(glam::Vec3::new(2.0, 2.0, 7.0))
    );
}

#[test]
fn mut_fn_never_overwrites_a_container_changed_during_the_call() {
    let src = "struct S { hp: int\n mut fn bump() { g.hp = 50\n this.hp += 1 }\n mut fn shuffle() { arr.remove(0)\n arr.push(S { hp: 100 })\n this.hp += 1 }\n mut fn plain() { this.hp += 1 } }\n\
               var g = S { hp: 1 }\nvar arr: [S] = [S { hp: 1 }, S { hp: 2 }]\n\
               fn global_case() { g.bump() }\nfn array_case() { arr[0].shuffle() }\nfn ok_case() -> int { g.plain()\n arr[1].plain()\n return g.hp * 100 + arr[1].hp }";
    let mut h = Harness::new(src);
    let e = h.call("global_case", &[]).unwrap_err();
    assert!(
        e.message
            .contains("receiver of a `mut fn` call was changed"),
        "{e}"
    );
    // The method's own change was not written back; the other one stays.
    assert_eq!(h.global("g").to_string(), "S { hp: 50 }");
    let e = h.call("array_case", &[]).unwrap_err();
    assert!(
        e.message
            .contains("receiver of a `mut fn` call was changed"),
        "{e}"
    );
    assert_eq!(h.global("arr").to_string(), "[S { hp: 2 }, S { hp: 100 }]");
    assert_eq!(h.call_ok("ok_case", &[]), Value::Int(51 * 100 + 101));
}

fn messages_registry() -> HostRegistry<()> {
    let mut r = HostRegistry::new();
    r.register_standard_hooks().unwrap();
    r.enable_messages("on_message").unwrap();
    r
}

#[test]
fn every_broadcast_receiver_gets_its_own_copy() {
    let reg = messages_registry();
    let receiver = Rc::new(
        compile(
            "struct Bag { items: [int], m: {str: int} }\nvar seen = 0\n\
             fn on_message(b: Bag) { b.items.push(99)\n b.m[\"x\"] = 1\n seen = b.items.len() * 10 + b.m.len() }",
            "r.spk",
            &reg,
        )
        .unwrap(),
    );
    let sender = Rc::new(
        compile(
            "struct Bag { items: [int], m: {str: int} }\nfn go() { broadcast(Bag { items: [1] }) }",
            "r.spk",
            &reg,
        )
        .unwrap(),
    );
    let mut vm = Vm::new();
    let mut s = Instance::new(sender, 9);
    s.init_globals(&mut vm, &mut ()).unwrap();
    s.call(&mut vm, "go", &[], &mut ()).unwrap();
    let msg = vm.take_messages().pop().unwrap();
    for e in 1..=3 {
        let mut r = Instance::new(Rc::clone(&receiver), e);
        r.init_globals(&mut vm, &mut ()).unwrap();
        assert_eq!(
            r.deliver_message(&mut vm, &msg, &mut ()).unwrap(),
            Delivery::Delivered
        );
        assert_eq!(r.get_global("seen"), Some(&Value::Int(21)), "receiver {e}");
    }
    assert_eq!(msg.value.to_string(), "Bag { items: [1], m: {} }");
    // Plain arrays too.
    let arrays = Rc::new(
        compile(
            "var seen = 0\nfn on_message(a: [int]) { a.push(99)\n seen = a.len() }",
            "a.spk",
            &reg,
        )
        .unwrap(),
    );
    let msg = Message {
        sender: 1,
        target: MessageTarget::Broadcast,
        value: Value::array(vec![Value::Int(1)]),
        site: None,
        trace: Vec::new(),
    };
    for e in 1..=3 {
        let mut r = Instance::new(Rc::clone(&arrays), e);
        r.deliver_message(&mut vm, &msg, &mut ()).unwrap();
        assert_eq!(r.get_global("seen"), Some(&Value::Int(2)));
    }
}

/// A module whose struct `P{n}` holds two `P{n-1}`s: the value has 2^n
/// leaves but only n distinct sub-values.
fn diamond(n: usize) -> String {
    let mut s = String::from("struct P0 { x: int }\n");
    for i in 1..=n {
        s += &format!("struct P{i} {{ a: P{}, b: P{} }}\n", i - 1, i - 1);
    }
    s + &format!("enum Msg {{ Ping, Big(P{n}) }}\n")
}

fn build(files: &mut SourceMap, src: &str) -> Rc<Module<()>> {
    let reg = messages_registry();
    match compile_with_imports(src, "main.spk", &reg, files) {
        Ok(m) => Rc::new(m),
        Err(d) => panic!("{}", spark::render_all(&d, src, "main.spk")),
    }
}

#[test]
fn deep_shared_types_are_cheap_across_compilations() {
    let lib = diamond(40);
    let mut files = SourceMap::new().with("lib.spk", lib.as_str());
    let sender = build(
        &mut files,
        "import \"lib.spk\"\nvar p: lib.P40\nvar q: lib.P40\n\
         fn go() { self.send(lib.Msg.Ping)\n self.send(lib.Msg.Big(p)) }\n\
         fn same() -> bool { return p == p }\n\
         fn differ() -> bool { q.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.x = 1\n return p == q }",
    );
    let receiver = build(
        &mut files,
        "import \"lib.spk\"\nvar got = 0\nvar keep = lib.Msg.Ping\nfn on_message(m: lib.Msg) { got += 1\n keep = m }",
    );
    let started = Instant::now();
    let mut vm = Vm::new();
    let mut s = Instance::new(sender, 1);
    s.init_globals(&mut vm, &mut ()).unwrap();
    s.call(&mut vm, "go", &[], &mut ()).unwrap();
    assert_eq!(
        s.call(&mut vm, "same", &[], &mut ()).unwrap(),
        Value::Bool(true)
    );
    // Values that share most of their structure compare in time
    // proportional to the part that differs (shared parts match by pointer).
    assert_eq!(
        s.call(&mut vm, "differ", &[], &mut ()).unwrap(),
        Value::Bool(false)
    );
    let mut r = Instance::new(Rc::clone(&receiver), 2);
    r.init_globals(&mut vm, &mut ()).unwrap();
    for msg in vm.take_messages() {
        assert_eq!(
            r.deliver_message(&mut vm, &msg, &mut ()).unwrap(),
            Delivery::Delivered
        );
    }
    assert_eq!(r.get_global("got"), Some(&Value::Int(2)));
    // Hot reload of a separately compiled, identical module, and of one
    // whose leaf type changed (every level migrates).
    let same = build(
        &mut files,
        "import \"lib.spk\"\nvar got = 0\nvar keep = lib.Msg.Ping\nfn on_message(m: lib.Msg) { got += 2\n keep = m }",
    );
    let (r, report) = r.migrate(same, &mut vm, &mut ()).unwrap();
    assert_eq!(report.preserved, vec!["got", "keep"]);
    let changed = diamond(40).replace("struct P0 { x: int }", "struct P0 { x: int, y: int }");
    let mut files2 = SourceMap::new().with("lib.spk", changed.as_str());
    let new = build(
        &mut files2,
        "import \"lib.spk\"\nvar got = 0\nvar keep = lib.Msg.Ping\nfn on_message(m: lib.Msg) { got += 3 }",
    );
    let (_, report) = r.migrate(new, &mut vm, &mut ()).unwrap();
    assert_eq!(report.migrated, vec!["keep"]);
    assert_eq!(
        report.notes,
        vec!["`keep`: `P0.y` was added".to_string()],
        "{report:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "took {:?}",
        started.elapsed()
    );
}

#[test]
fn migration_notes_are_one_line_per_variable() {
    let v1 = "struct E { hp: int }\nvar list: [E]\nfn fill() { for i in 0..1000 { list.push(E { hp: i }) } }";
    let v2 = "struct E { hp: int, armor: int = 2 }\nvar list: [E]\nfn fill() { }";
    let mut h = Harness::new(v1);
    h.call_ok("fill", &[]);
    let (inst, report) = h
        .inst
        .migrate(compile_ok(v2), &mut h.vm, &mut h.world)
        .unwrap();
    assert_eq!(
        report.notes,
        vec!["`list`: `E.armor` was added".to_string()]
    );
    let list = inst.get_global("list").unwrap();
    assert_eq!(list.as_array().unwrap().borrow().len(), 1000);
    // An element whose enum variant disappeared gets the default; the rest
    // are kept.
    let e1 = "enum K { A(int), B, C }\nvar ks: [K] = [K.A(1), K.C, K.B]";
    let e2 = "enum K { A(int), B }\nvar ks: [K] = []";
    let h = Harness::new(e1);
    let (inst, report) = h
        .inst
        .migrate(compile_ok(e2), &mut Vm::new(), &mut World::new())
        .unwrap();
    assert_eq!(report.migrated, vec!["ks"]);
    assert_eq!(
        inst.get_global("ks").unwrap().to_string(),
        "[K.A(1), K.A(0), K.B]"
    );
}

#[test]
fn values_stay_small() {
    assert!(size_of::<Value>() <= 32);
}

#[test]
fn unused_compile_helper_registry_is_valid() {
    // `compile` with the plain test registry still rejects messages.
    let (reg, _) = registry();
    assert!(compile("fn f() { broadcast(1) }", "x.spk", &reg).is_err());
}
