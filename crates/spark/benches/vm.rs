//! Spark VM benchmarks: recursion, float loops, vector math, host calls,
//! structs, enums, maps, compilation speed, and debuggable calls with a
//! debugger attached (which must stay on the fast path unless the called
//! script has breakpoints).

use criterion::{Criterion, criterion_group, criterion_main};
use glam::Vec3;
use spark::{CallOutcome, Debugger, HostRegistry, Instance, Type, Value, Vm, VmConfig, compile};
use std::hint::black_box;
use std::rc::Rc;

#[derive(Default)]
struct Ctx {
    position: Vec3,
    calls: u64,
}

fn registry() -> HostRegistry<Ctx> {
    let mut r = HostRegistry::new();
    r.function(
        "host",
        "noop",
        &[Type::Float],
        Type::Float,
        |c: &mut Ctx, args| {
            c.calls += 1;
            Ok(args[0].clone())
        },
    )
    .expect("register host.noop");
    r.property(
        Type::Entity,
        "position",
        Type::Vec3,
        |c: &mut Ctx, _| Ok(Value::Vec3(c.position)),
        |c: &mut Ctx, args| {
            c.position = args[1].as_vec3().unwrap_or_default();
            Ok(Value::Unit)
        },
    )
    .expect("register entity.position");
    r.register_standard_hooks().expect("register hooks");
    r
}

const SOURCE: &str = "
fn fib(n: int) -> int {
    if n < 2 { return n }
    return fib(n - 1) + fib(n - 2)
}

fn float_loop(n: int) -> float {
    var acc = 0.0
    var x = 0.5
    for i in 0..n {
        acc = acc * 0.999 + x * 1.5 - 0.25
        x += 0.001
    }
    return acc
}

fn vec_loop(n: int) -> vec3 {
    var p = vec3(0, 0, 0)
    var v = vec3(1, 0.5, -0.25)
    let q = quat.from_euler(0.0, 0.01, 0.0)
    for i in 0..n {
        v = q * v
        p += v * 0.016
        p.y -= 0.0001
    }
    return p + p.normalized() * p.dot(v)
}

fn host_calls(n: int) -> float {
    var acc = 0.0
    for i in 0..n {
        acc += host.noop(1.0)
    }
    return acc
}

fn property_rmw(n: int) {
    for i in 0..n {
        self.position.y += 0.5
    }
}
";

/// Structs, enums and maps (kept out of `SOURCE`, which is also the
/// compile-speed corpus).
const DATA_SOURCE: &str = "
struct Particle {
    pos: vec3
    vel: vec3
    life: float = 1.0
}
enum Kind { Spark, Smoke(float), Ember(int) }
var particles: [Particle]

fn setup(n: int) {
    particles.clear()
    for i in 0..n { particles.push(Particle { vel: vec3(1, 2, 3) }) }
}

fn struct_update(rounds: int) -> float {
    let n = particles.len()
    for r in 0..rounds {
        for i in 0..n {
            particles[i].pos += particles[i].vel * 0.016
            particles[i].life -= 0.001
        }
    }
    return particles[0].life
}

fn enum_match(n: int) -> int {
    var acc = 0
    for i in 0..n {
        var k = Kind.Spark
        if i % 3 == 1 { k = Kind.Smoke(0.5) } else if i % 3 == 2 { k = Kind.Ember(i) }
        match k {
            Spark => acc += 1
            Smoke(_) => acc += 2
            Ember(v) => acc += v % 7
        }
    }
    return acc
}

fn map_ops(n: int) -> int {
    var m: {int: int} = {}
    for i in 0..n { m[i % 512] = i }
    var acc = 0
    for i in 0..n { acc += m.get(i % 1024, 0) }
    return acc
}
";

fn setup() -> (Vm, Instance<Ctx>, Ctx) {
    let reg = registry();
    let module = Rc::new(compile(SOURCE, "bench.spark", &reg).expect("bench source compiles"));
    let vm = Vm::with_config(VmConfig {
        instruction_budget: None,
        ..VmConfig::default()
    });
    (vm, Instance::new(module, 1), Ctx::default())
}

fn benches(c: &mut Criterion) {
    let (mut vm, mut inst, mut ctx) = setup();

    c.bench_function("fib(25)", |b| {
        b.iter(|| {
            inst.call(&mut vm, "fib", &[Value::Int(black_box(25))], &mut ctx)
                .expect("fib runs")
        });
    });
    c.bench_function("float loop 100k", |b| {
        b.iter(|| {
            inst.call(
                &mut vm,
                "float_loop",
                &[Value::Int(black_box(100_000))],
                &mut ctx,
            )
            .expect("float loop runs")
        });
    });
    c.bench_function("vec3/quat loop 100k", |b| {
        b.iter(|| {
            inst.call(
                &mut vm,
                "vec_loop",
                &[Value::Int(black_box(100_000))],
                &mut ctx,
            )
            .expect("vec loop runs")
        });
    });
    c.bench_function("host call x10k", |b| {
        b.iter(|| {
            inst.call(
                &mut vm,
                "host_calls",
                &[Value::Int(black_box(10_000))],
                &mut ctx,
            )
            .expect("host calls run")
        });
    });
    c.bench_function("property read-modify-write x10k", |b| {
        b.iter(|| {
            inst.call(
                &mut vm,
                "property_rmw",
                &[Value::Int(black_box(10_000))],
                &mut ctx,
            )
            .expect("property loop runs")
        });
    });
    let reg = registry();
    let data = Rc::new(compile(DATA_SOURCE, "data.spark", &reg).expect("data source compiles"));
    let mut data_inst = Instance::new(data, 1);
    data_inst
        .call(&mut vm, "setup", &[Value::Int(1000)], &mut ctx)
        .expect("setup runs");
    c.bench_function("struct array field update 1000x10", |b| {
        b.iter(|| {
            data_inst
                .call(
                    &mut vm,
                    "struct_update",
                    &[Value::Int(black_box(10))],
                    &mut ctx,
                )
                .expect("struct update runs")
        });
    });
    c.bench_function("enum construct + match 100k", |b| {
        b.iter(|| {
            data_inst
                .call(
                    &mut vm,
                    "enum_match",
                    &[Value::Int(black_box(100_000))],
                    &mut ctx,
                )
                .expect("enum match runs")
        });
    });
    c.bench_function("map set + get 10k", |b| {
        b.iter(|| {
            data_inst
                .call(
                    &mut vm,
                    "map_ops",
                    &[Value::Int(black_box(10_000))],
                    &mut ctx,
                )
                .expect("map ops run")
        });
    });
    let big: String = (0..250)
        .map(|i| {
            [
                "fib",
                "float_loop",
                "vec_loop",
                "host_calls",
                "property_rmw",
            ]
            .iter()
            .fold(SOURCE.to_string(), |src, name| {
                src.replace(&format!("{name}("), &format!("{name}_{i}("))
            })
        })
        .collect();
    c.bench_function("compile ~12k lines", |b| {
        b.iter(|| compile(black_box(&big), "big.spark", &reg).expect("compiles"));
    });
    debugger_benches(c);
}

/// A hook running fib(22), called through the debuggable API under each
/// debugger configuration.
fn debugger_benches(c: &mut Criterion) {
    let reg = registry();
    let hook = reg.hook_id("on_update").expect("on_update hook");
    let src = "fn fib(n: int) -> int {\n    if n < 2 { return n }\n    return fib(n - 1) + fib(n - 2)\n}\nfn on_update(dt: float) {\n    let r = fib(22)\n}\n";
    let module = Rc::new(compile(src, "hook.spark", &reg).expect("hook source compiles"));
    let mut inst = Instance::new(module, 1);
    let mut ctx = Ctx::default();
    let configs: [(&str, Option<Debugger>); 4] = [
        ("debuggable fib(22): no debugger", None),
        ("debuggable fib(22): pause on error", {
            let mut d = Debugger::new();
            d.set_pause_on_error(true);
            Some(d)
        }),
        ("debuggable fib(22): breakpoint in another file", {
            let mut d = Debugger::new();
            d.set_breakpoints("other.spark", [1])
                .expect("valid breakpoint");
            Some(d)
        }),
        ("debuggable fib(22): breakpoint in this file, not hit", {
            let mut d = Debugger::new();
            d.set_breakpoints("hook.spark", [99])
                .expect("valid breakpoint");
            Some(d)
        }),
    ];
    for (name, debugger) in configs {
        let mut vm = Vm::with_config(VmConfig {
            instruction_budget: None,
            ..VmConfig::default()
        });
        vm.set_debugger(debugger);
        c.bench_function(name, |b| {
            b.iter(|| {
                let out = inst
                    .call_hook_debuggable(&mut vm, hook, &[Value::Float(black_box(0.1))], &mut ctx)
                    .expect("hook runs");
                assert_eq!(out, CallOutcome::Done(Value::Unit));
            });
        });
    }
}

criterion_group!(vm_benches, benches);
criterion_main!(vm_benches);
