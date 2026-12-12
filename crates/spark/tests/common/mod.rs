//! Shared helpers for the Spark integration tests: a mock engine context, a
//! host registry exposing it, and compile/run shortcuts.

#![allow(dead_code)]

use glam::{Quat, Vec3};
use spark::{
    Diagnostic, HostRegistry, Instance, Module, RuntimeError, StandardHooks, Type, Value, Vm,
    compile, render_all,
};
use std::collections::HashMap;
use std::rc::Rc;

/// The entity handle used as `self` by the helpers.
pub const SELF: u64 = 1;
/// A second entity that exists in the default world.
pub const OTHER: u64 = 2;

/// A tiny mock of the engine state scripts manipulate.
#[derive(Debug, Default)]
pub struct World {
    pub positions: HashMap<u64, Vec3>,
    pub rotations: HashMap<u64, Quat>,
    pub names: HashMap<u64, String>,
    pub tags: HashMap<u64, Vec<String>>,
    pub forces: Vec<(u64, Vec3)>,
    pub destroyed: Vec<u64>,
    pub keys_down: Vec<String>,
    pub log: Vec<String>,
    pub getter_calls: usize,
    pub setter_calls: usize,
    pub next_entity: u64,
}

impl World {
    /// A world containing `SELF` ("player") and `OTHER` ("goblin", tagged
    /// "enemy").
    pub fn new() -> Self {
        let mut w = World {
            next_entity: 100,
            ..World::default()
        };
        w.positions.insert(SELF, Vec3::ZERO);
        w.rotations.insert(SELF, Quat::IDENTITY);
        w.names.insert(SELF, "player".into());
        w.positions.insert(OTHER, Vec3::new(10.0, 0.0, 0.0));
        w.rotations.insert(OTHER, Quat::IDENTITY);
        w.names.insert(OTHER, "goblin".into());
        w.tags.insert(OTHER, vec!["enemy".into()]);
        w
    }
}

fn entity_arg(args: &[Value], i: usize) -> Result<u64, String> {
    args.get(i)
        .and_then(Value::as_entity)
        .ok_or_else(|| "expected an entity".to_string())
}

/// Builds the registry used by most tests.
pub fn registry() -> (HostRegistry<World>, StandardHooks) {
    let mut r: HostRegistry<World> = HostRegistry::new();
    r.function("input", "key_down", &[Type::Str], Type::Bool, |w, args| {
        let key = args[0].as_str().unwrap_or_default();
        Ok(Value::Bool(w.keys_down.iter().any(|k| k == key)))
    })
    .unwrap();
    r.function(
        "world",
        "destroy",
        &[Type::Entity],
        Type::Unit,
        |w, args| {
            w.destroyed.push(entity_arg(args, 0)?);
            Ok(Value::Unit)
        },
    )
    .unwrap();
    r.function("world", "spawn", &[Type::Str], Type::Entity, |w, args| {
        let id = w.next_entity;
        w.next_entity += 1;
        w.names
            .insert(id, args[0].as_str().unwrap_or_default().to_string());
        w.positions.insert(id, Vec3::ZERO);
        Ok(Value::Entity(id))
    })
    .unwrap();
    r.function("world", "fail", &[Type::Str], Type::Unit, |_, args| {
        Err(args[0].as_str().unwrap_or_default().to_string())
    })
    .unwrap();
    r.function("world", "bad_return", &[], Type::Int, |_, _| {
        Ok(Value::str("not an int"))
    })
    .unwrap();
    r.function("world", "log", &[Type::Str], Type::Unit, |w, args| {
        w.log.push(args[0].to_string());
        Ok(Value::Unit)
    })
    .unwrap();
    r.function("world", "scale", &[Type::Float], Type::Float, |_, args| {
        Ok(Value::Float(
            args[0].as_float().ok_or("expected float")? * 2.0,
        ))
    })
    .unwrap();
    r.global_function("host_add", &[Type::Int, Type::Int], Type::Int, |_, args| {
        Ok(Value::Int(
            args[0].as_int().unwrap_or(0) + args[1].as_int().unwrap_or(0),
        ))
    })
    .unwrap();
    // Host functions that change an array's storage behind the script's
    // back (the JIT's container guards must notice).
    r.function(
        "arrays",
        "generalize",
        &[Type::array(Type::Int)],
        Type::Unit,
        |w, args| {
            if let Some(Value::Array(a)) = args.first() {
                a.borrow_mut().generalize();
            }
            w.log.push("generalize".into());
            Ok(Value::Unit)
        },
    )
    .unwrap();
    r.function(
        "arrays",
        "devalue",
        &[Type::array(Type::Float)],
        Type::Unit,
        |w, args| {
            if let Some(Value::Array(a)) = args.first() {
                let items = a.borrow().to_vec();
                let mut v = spark::Array::with_kind(spark::ArrayKind::Values, items.len());
                for x in items {
                    v.push(x);
                }
                v.generalize();
                *a.borrow_mut() = v;
            }
            w.log.push("devalue".into());
            Ok(Value::Unit)
        },
    )
    .unwrap();
    r.function(
        "arrays",
        "clear",
        &[Type::array(Type::Int)],
        Type::Unit,
        |w, args| {
            if let Some(Value::Array(a)) = args.first() {
                a.borrow_mut().clear();
            }
            w.log.push("clear".into());
            Ok(Value::Unit)
        },
    )
    .unwrap();
    r.function(
        "arrays",
        "grow",
        &[Type::array(Type::Int), Type::Int],
        Type::Unit,
        |w, args| {
            if let (Some(Value::Array(a)), Some(v)) = (args.first(), args.get(1)) {
                a.borrow_mut().push(v.clone());
            }
            w.log.push("grow".into());
            Ok(Value::Unit)
        },
    )
    .unwrap();
    r.global_function(
        "make_list",
        &[Type::Int],
        Type::array(Type::Int),
        |_, args| {
            let n = args[0].as_int().unwrap_or(0);
            Ok(Value::array((0..n).map(Value::Int).collect()))
        },
    )
    .unwrap();
    r.property(
        Type::Entity,
        "position",
        Type::Vec3,
        |w, args| {
            w.getter_calls += 1;
            let e = entity_arg(args, 0)?;
            w.positions
                .get(&e)
                .map(|p| Value::Vec3(*p))
                .ok_or_else(|| format!("entity {e} has no position"))
        },
        |w, args| {
            w.setter_calls += 1;
            let e = entity_arg(args, 0)?;
            let v = args[1].as_vec3().ok_or("expected vec3")?;
            w.positions.insert(e, v);
            Ok(Value::Unit)
        },
    )
    .unwrap();
    r.property(
        Type::Entity,
        "rotation",
        Type::Quat,
        |w, args| {
            let e = entity_arg(args, 0)?;
            Ok(Value::from(
                w.rotations.get(&e).copied().unwrap_or(Quat::IDENTITY),
            ))
        },
        |w, args| {
            let e = entity_arg(args, 0)?;
            w.rotations
                .insert(e, args[1].as_quat().ok_or("expected quat")?);
            Ok(Value::Unit)
        },
    )
    .unwrap();
    r.readonly_property(Type::Entity, "name", Type::Str, |w, args| {
        let e = entity_arg(args, 0)?;
        Ok(Value::str(w.names.get(&e).map_or("", String::as_str)))
    })
    .unwrap();
    r.method(
        Type::Entity,
        "apply_force",
        &[Type::Vec3],
        Type::Unit,
        |w, args| {
            let e = entity_arg(args, 0)?;
            w.forces
                .push((e, args[1].as_vec3().ok_or("expected vec3")?));
            Ok(Value::Unit)
        },
    )
    .unwrap();
    r.method(
        Type::Entity,
        "has_tag",
        &[Type::Str],
        Type::Bool,
        |w, args| {
            let e = entity_arg(args, 0)?;
            let tag = args[1].as_str().unwrap_or_default();
            Ok(Value::Bool(
                w.tags.get(&e).is_some_and(|t| t.iter().any(|x| x == tag)),
            ))
        },
    )
    .unwrap();
    // Script handles answer from the call's types and log every
    // operation, so the tiers' host traffic can be compared.
    r.enable_script_handles(|w, call, args| {
        let args: Vec<String> = args.iter().map(|a| format!("{a:?}")).collect();
        w.log
            .push(format!("{} {:?} {}", call.script, call.op, args.join(",")));
        if w.keys_down.iter().any(|k| k == "fail") {
            return Err("no such script".into());
        }
        Ok(match call.ret {
            Type::Bool => Value::Bool(true),
            Type::Int => Value::Int(41),
            Type::Float => Value::Float(1.5),
            Type::Entity => Value::Entity(OTHER),
            _ => Value::Unit,
        })
    });
    r.asset_type("prefab", &[".prefab.ron"]).unwrap();
    r.asset_type("sound", &[".wav", ".ogg"]).unwrap();
    r.value_type("color", Type::Vec3).unwrap();
    // Module functions written in Spark: they take callbacks, may be
    // overloaded on their parameter count and generic, and call the
    // module's host functions.
    r.script_functions(
        "world",
        r#"
fn twice(x: int, f: fn(int) -> int) -> int { return f(f(x)) }
fn twice(x: int, f: fn(int) -> int, then: fn(int) -> int) -> int { return then(twice(x, f)) }
fn log_each<T>(items: [T], show: fn(T) -> str) {
    for x in items { world.log(show(x)) }
}
"#,
    )
    .unwrap();
    let hooks = r.register_standard_hooks().unwrap();
    (r, hooks)
}

/// Whether this is the `aot_suite` test binary: the JIT suite
/// (`tests/jit.rs`) run again with every module that [`compile_ok`]
/// compiles running ahead-of-time compiled C instead of JIT code (when a C
/// compiler is available). Tests about the JIT's own decisions (what it
/// compiles, code sizes) check this and skip.
pub fn aot_mode() -> bool {
    static MODE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
            .is_some_and(|s| s.starts_with("aot_suite"))
            && spark::aot::supported()
            && spark::aot::find_compiler(None).is_ok()
    })
}

/// In [`aot_mode`]: builds and loads a library with C for every function
/// of `src` the JIT would accept, so that modules compiled from it later
/// attach that code. Each source is built once per process.
pub fn aot_prepare(src: &str) {
    use std::sync::Mutex;
    static DONE: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if !aot_mode() {
        return;
    }
    if DONE.lock().unwrap().iter().any(|s| s == src) {
        return;
    }
    let (reg, _) = registry();
    let Ok(module) = compile(src, "test.spark", &reg) else {
        return;
    };
    if module.jit_stats().ahead_of_time {
        return;
    }
    let mut g = spark::aot::Generator::new().all_functions();
    g.add(&module).unwrap();
    let c = g.finish().unwrap();
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("aot_suite_{}", std::process::id()));
    let lib = dir.join(format!("lib{n}.{}", spark::aot::library_extension(None)));
    if let Err(e) = spark::aot::compile(&c, &lib, &spark::aot::CompileOptions::default()) {
        let keep = dir.join(format!("lib{n}.c"));
        let _ = std::fs::write(&keep, &c);
        panic!(
            "the generated C failed to compile ({}): {e}",
            keep.display()
        );
    }
    spark::aot::load(&lib).unwrap();
    DONE.lock().unwrap().push(src.to_string());
}

/// Compiles or panics with the rendered diagnostics.
pub fn compile_ok(src: &str) -> Rc<Module<World>> {
    aot_prepare(src);
    let (reg, _) = registry();
    match compile(src, "test.spark", &reg) {
        Ok(m) => Rc::new(m),
        Err(d) => panic!(
            "compilation failed:\n{}\nsource:\n{src}",
            render_all(&d, src, "test.spark")
        ),
    }
}

/// Compiles and returns the diagnostics, panicking if compilation succeeds.
pub fn compile_errs(src: &str) -> Vec<Diagnostic> {
    let (reg, _) = registry();
    match compile(src, "test.spark", &reg) {
        Ok(_) => panic!("expected compilation to fail:\n{src}"),
        Err(d) => d,
    }
}

/// Asserts that compiling `src` reports an error whose message contains
/// `needle` at `line:col`.
#[track_caller]
pub fn assert_error(src: &str, needle: &str, line: u32, col: u32) -> Diagnostic {
    let diags = compile_errs(src);
    let found = diags
        .iter()
        .find(|d| d.is_error() && d.message.contains(needle))
        .unwrap_or_else(|| {
            panic!(
                "no error containing {needle:?}; got:\n{}",
                render_all(&diags, src, "test.spark")
            )
        });
    assert_eq!(
        (found.span.line, found.span.col),
        (line, col),
        "wrong location for {:?}\n{}",
        found.message,
        found.render(src, "test.spark")
    );
    found.clone()
}

/// A ready-to-run instance with its VM and world.
pub struct Harness {
    pub vm: Vm,
    pub world: World,
    pub inst: Instance<World>,
    pub hooks: StandardHooks,
}

impl Harness {
    pub fn new(src: &str) -> Self {
        let (_, hooks) = registry();
        let module = compile_ok(src);
        let mut vm = Vm::new();
        let mut world = World::new();
        let mut inst = Instance::new(module, SELF);
        inst.init_globals(&mut vm, &mut world)
            .unwrap_or_else(|e| panic!("init failed: {}", e.render(src)));
        Harness {
            vm,
            world,
            inst,
            hooks,
        }
    }

    pub fn call(&mut self, name: &str, args: &[Value]) -> Result<Value, RuntimeError> {
        self.inst.call(&mut self.vm, name, args, &mut self.world)
    }

    #[track_caller]
    pub fn call_ok(&mut self, name: &str, args: &[Value]) -> Value {
        match self.call(name, args) {
            Ok(v) => v,
            Err(e) => panic!("call to `{name}` failed: {e}"),
        }
    }

    pub fn global(&self, name: &str) -> Value {
        self.inst
            .get_global(name)
            .unwrap_or_else(|| panic!("no global `{name}`"))
            .clone()
    }
}

/// Runs `fn main() -> ty { body }` and returns the result.
#[track_caller]
pub fn run_body(ty: &str, body: &str) -> Value {
    let src = format!("fn main() -> {ty} {{\n{body}\n}}\n");
    let mut h = Harness::new(&src);
    match h.call("main", &[]) {
        Ok(v) => v,
        Err(e) => panic!("runtime error: {}", e.render(&src)),
    }
}

/// Evaluates a single expression of type `ty`.
#[track_caller]
pub fn eval(ty: &str, expr: &str) -> Value {
    run_body(ty, &format!("return {expr}"))
}

/// Runs `fn main() -> ty { body }` and returns the runtime error.
#[track_caller]
pub fn run_err(ty: &str, body: &str) -> RuntimeError {
    let src = format!("fn main() -> {ty} {{\n{body}\n}}\n");
    let mut h = Harness::new(&src);
    match h.call("main", &[]) {
        Ok(v) => panic!("expected a runtime error, got {v}"),
        Err(e) => e,
    }
}

#[track_caller]
pub fn eval_float(expr: &str) -> f64 {
    eval("float", expr).as_float().expect("float")
}

#[track_caller]
pub fn eval_int(expr: &str) -> i64 {
    eval("int", expr).as_int().expect("int")
}

#[track_caller]
pub fn eval_bool(expr: &str) -> bool {
    eval("bool", expr).as_bool().expect("bool")
}

#[track_caller]
pub fn eval_vec3(expr: &str) -> Vec3 {
    eval("vec3", expr).as_vec3().expect("vec3")
}

#[track_caller]
pub fn eval_str(expr: &str) -> String {
    eval("str", expr).as_str().expect("str").to_string()
}

#[track_caller]
pub fn approx(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-5, "{a} != {b}");
}

#[track_caller]
pub fn approx_v3(a: Vec3, b: Vec3) {
    assert!(a.abs_diff_eq(b, 1e-4), "{a} != {b}");
}
