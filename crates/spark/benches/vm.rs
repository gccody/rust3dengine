//! Spark VM benchmarks: recursion, float loops, vector math, host calls and
//! compilation speed.

use criterion::{Criterion, criterion_group, criterion_main};
use glam::Vec3;
use spark::{HostRegistry, Instance, Type, Value, Vm, VmConfig, compile};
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
}

criterion_group!(vm_benches, benches);
criterion_main!(vm_benches);
