//! Typed messages: `send`/`broadcast`, handler signatures, typed delivery,
//! deep copies, per-call limits and budgets inside handlers.

use spark::{
    Delivery, HostRegistry, Instance, Message, MessageTarget, Module, SourceMap, Type, Value, Vm,
    VmConfig, compile, compile_with_imports, render_all,
};
use std::rc::Rc;

fn registry(messages: bool) -> HostRegistry<()> {
    let mut r = HostRegistry::new();
    r.register_standard_hooks().unwrap();
    if messages {
        r.enable_messages("on_message").unwrap();
    }
    r
}

fn build(src: &str) -> Rc<Module<()>> {
    let reg = registry(true);
    match compile(src, "m.spk", &reg) {
        Ok(m) => Rc::new(m),
        Err(d) => panic!("{}", render_all(&d, src, "m.spk")),
    }
}

fn errors(src: &str, messages: bool) -> Vec<String> {
    let reg = registry(messages);
    match compile(src, "m.spk", &reg) {
        Ok(_) => panic!("expected errors"),
        Err(d) => d.into_iter().map(|d| d.message).collect(),
    }
}

fn instance(m: &Rc<Module<()>>, entity: u64, vm: &mut Vm) -> Instance<()> {
    let mut inst = Instance::new(Rc::clone(m), entity);
    inst.init_globals(vm, &mut ()).unwrap();
    inst
}

#[test]
fn send_and_broadcast_queue_messages_in_order() {
    let m = build(
        "enum Msg { Damage(int), Heal }\nfn go(target: entity) {\n target.send(Msg.Damage(5))\n broadcast(Msg.Heal)\n target.send(3)\n}",
    );
    let mut vm = Vm::new();
    let mut a = instance(&m, 7, &mut vm);
    a.call(&mut vm, "go", &[Value::Entity(9)], &mut ()).unwrap();
    assert_eq!(vm.pending_messages(), 3);
    let msgs = vm.take_messages();
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[0].sender, 7);
    assert_eq!(msgs[0].target, MessageTarget::Entity(9));
    assert_eq!(msgs[0].value.to_string(), "Msg.Damage(5)");
    assert_eq!(msgs[1].target, MessageTarget::Broadcast);
    assert_eq!(msgs[2].value, Value::Int(3));
    assert!(vm.take_messages().is_empty());
}

#[test]
fn delivery_checks_the_handler_type() {
    let receiver = build(
        "enum Msg { Damage(int), Heal }\nvar hp = 10\nvar last: entity\n\
         fn on_message(m: Msg, from: entity) {\n last = from\n match m {\n  Damage(n) => hp -= n\n  Heal => hp = 10\n }\n}",
    );
    let sender =
        build("enum Msg { Damage(int), Heal }\nfn go(t: entity) { t.send(Msg.Damage(4)) }");
    let other = build("enum Msg { Damage(float) }\nfn go(t: entity) { t.send(Msg.Damage(4.0)) }");
    let mut vm = Vm::new();
    let mut r = instance(&receiver, 1, &mut vm);
    let mut s = instance(&sender, 2, &mut vm);
    let mut o = instance(&other, 3, &mut vm);
    assert_eq!(r.message_type().unwrap().to_string(), "Msg");
    s.call(&mut vm, "go", &[Value::Entity(1)], &mut ()).unwrap();
    o.call(&mut vm, "go", &[Value::Entity(1)], &mut ()).unwrap();
    let msgs = vm.take_messages();
    assert_eq!(
        r.deliver_message(&mut vm, &msgs[0], &mut ()).unwrap(),
        Delivery::Delivered
    );
    assert_eq!(r.get_global("hp"), Some(&Value::Int(6)));
    assert_eq!(r.get_global("last"), Some(&Value::Entity(2)));
    // Same enum name, different layout (another script's `Msg`): not
    // delivered.
    assert_eq!(
        r.deliver_message(&mut vm, &msgs[1], &mut ()).unwrap(),
        Delivery::TypeMismatch
    );
    assert_eq!(r.get_global("hp"), Some(&Value::Int(6)));
    // Scripts without a handler.
    assert_eq!(
        s.deliver_message(&mut vm, &msgs[0], &mut ()).unwrap(),
        Delivery::NoHandler
    );
    assert!(s.message_type().is_none());
}

#[test]
fn shared_message_types_through_imports() {
    let mut files = SourceMap::new().with("msgs.spk", "enum Msg { Ping(int) }");
    let reg = registry(true);
    let recv_src = "import \"msgs.spk\"\nvar got = 0\nfn on_message(m: msgs.Msg) { match m { Ping(n) => got += n } }";
    let send_src = "import \"msgs.spk\"\nfn go(t: entity) { t.send(msgs.Msg.Ping(5)) }";
    let recv = Rc::new(compile_with_imports(recv_src, "r.spk", &reg, &mut files).unwrap());
    let send = Rc::new(compile_with_imports(send_src, "s.spk", &reg, &mut files).unwrap());
    let mut vm = Vm::new();
    let mut r = instance(&recv, 1, &mut vm);
    let mut s = instance(&send, 2, &mut vm);
    s.call(&mut vm, "go", &[Value::Entity(1)], &mut ()).unwrap();
    for msg in vm.take_messages() {
        assert_eq!(
            r.deliver_message(&mut vm, &msg, &mut ()).unwrap(),
            Delivery::Delivered
        );
    }
    assert_eq!(r.get_global("got"), Some(&Value::Int(5)));
}

#[test]
fn messages_are_deep_copies() {
    let m = build(
        "var items = [1, 2]\nfn go() {\n broadcast(items)\n items.push(3)\n}\nfn on_message(xs: [int]) { items = xs }",
    );
    let mut vm = Vm::new();
    let mut a = instance(&m, 1, &mut vm);
    a.call(&mut vm, "go", &[], &mut ()).unwrap();
    let msgs = vm.take_messages();
    assert_eq!(msgs[0].value.to_string(), "[1, 2]");
    a.deliver_message(&mut vm, &msgs[0], &mut ()).unwrap();
    assert_eq!(a.get_global("items").unwrap().to_string(), "[1, 2]");
}

#[test]
fn int_messages_widen_for_float_handlers() {
    let m = build("var got = 0.0\nfn on_message(x: float) { got = x }");
    let mut vm = Vm::new();
    let mut a = instance(&m, 1, &mut vm);
    let msg = Message {
        sender: 2,
        target: MessageTarget::Entity(1),
        value: Value::Int(3),
        site: None,
        trace: Vec::new(),
    };
    assert_eq!(
        a.deliver_message(&mut vm, &msg, &mut ()).unwrap(),
        Delivery::Delivered
    );
    assert_eq!(a.get_global("got"), Some(&Value::Float(3.0)));
}

#[test]
fn per_call_message_limit() {
    let m = build("fn spam(n: int) { for i in 0..n { broadcast(i) } }");
    let mut vm = Vm::new();
    vm.set_message_limit(10);
    assert_eq!(vm.message_limit(), 10);
    let mut a = instance(&m, 1, &mut vm);
    a.call(&mut vm, "spam", &[Value::Int(10)], &mut ()).unwrap();
    assert_eq!(vm.take_messages().len(), 10);
    let e = a
        .call(&mut vm, "spam", &[Value::Int(11)], &mut ())
        .unwrap_err();
    assert_eq!(
        e.message,
        "message limit exceeded: a single call may send at most 10 messages"
    );
    // Messages sent before the fault stay queued.
    assert_eq!(vm.take_messages().len(), 10);
}

#[test]
fn pending_queue_is_bounded() {
    let m = build("fn spam(n: int) { for i in 0..n { broadcast(i) } }");
    let mut vm = Vm::new();
    vm.set_message_limit(u32::MAX);
    let mut a = instance(&m, 1, &mut vm);
    let e = a
        .call(&mut vm, "spam", &[Value::Int(70_000)], &mut ())
        .unwrap_err();
    assert!(e.message.contains("message queue full"), "{e}");
    assert_eq!(vm.pending_messages(), spark::MAX_PENDING_MESSAGES);
}

#[test]
fn budgets_apply_inside_handlers() {
    let m = build("var n = 0\nfn on_message(x: int) {\n while true { n += x }\n}");
    let mut vm = Vm::with_config(VmConfig {
        instruction_budget: Some(10_000),
        ..VmConfig::default()
    });
    let mut a = instance(&m, 1, &mut vm);
    let msg = Message {
        sender: 2,
        target: MessageTarget::Entity(1),
        value: Value::Int(1),
        site: None,
        trace: Vec::new(),
    };
    let e = a.deliver_message(&mut vm, &msg, &mut ()).unwrap_err();
    assert!(e.message.contains("instruction budget exceeded"), "{e}");
    assert_eq!(e.trace[0].function, "on_message");
    // The instance stays usable.
    assert!(a.get_global("n").unwrap().as_int().unwrap() > 0);
}

#[test]
fn message_compile_errors() {
    let e = errors("fn f() { self.send(1) }", false);
    assert!(e[0].contains("`send` is not available"), "{e:?}");
    let e = errors("fn f() { broadcast(1) }", false);
    assert!(e[0].contains("`broadcast` is not available"), "{e:?}");
    let e = errors("fn g() { }\nfn f() { self.send(g()) }", true);
    assert!(e[0].contains("cannot send a value of type `unit`"), "{e:?}");
    let e = errors("fn f() { broadcast(1, 2) }", true);
    assert!(e[0].contains("expects 1 argument, found 2"), "{e:?}");
    let e = errors("fn on_message() { }", true);
    assert!(
        e[0].contains("invalid signature for message handler `on_message`"),
        "{e:?}"
    );
    let e = errors("fn on_message(a: int, b: int) { }", true);
    assert!(
        e[0].contains("invalid signature for message handler"),
        "{e:?}"
    );
    let e = errors("fn on_message(a: int) -> int { return a }", true);
    assert!(
        e[0].contains("invalid signature for message handler"),
        "{e:?}"
    );
    let e = errors("const X = broadcast(1)", true);
    assert!(
        e.iter()
            .any(|m| m.contains("cannot be called in a constant")),
        "{e:?}"
    );
}

#[test]
fn on_message_is_a_plain_function_without_messages() {
    let reg = registry(false);
    let m = compile(
        "fn on_message(a: int, b: int) -> int { return a + b }",
        "m.spk",
        &reg,
    )
    .unwrap();
    assert!(m.message_type().is_none());
    assert!(m.has_function("on_message"));
    // The registry rejects a host method named `send`.
    let mut r: HostRegistry<()> = HostRegistry::new();
    assert!(
        r.method(Type::Entity, "send", &[], Type::Unit, |_, _| Ok(
            Value::Unit
        ))
        .is_err()
    );
}
