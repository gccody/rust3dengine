//! Ahead-of-time compilation (`spark::aot`): generated libraries load,
//! attach to the modules they were generated for and to nothing else, run
//! as fast native code, and are refused when they do not belong to this
//! build. The full equivalence suite runs in `tests/aot_suite.rs`.

// `print_generated_c` prints the C on stdout.
#![allow(clippy::print_stdout)]

mod common;

use common::*;
use spark::{Instance, JitMode, Value, Vm};
use std::path::PathBuf;
use std::rc::Rc;

/// Skips (with a note) where ahead-of-time code cannot be built here.
fn have_compiler() -> bool {
    if !spark::aot::supported() {
        eprintln!("skipped: this build has no native-code tier");
        return false;
    }
    if let Err(e) = spark::aot::find_compiler(None) {
        eprintln!("skipped: {e}");
        return false;
    }
    true
}

fn out_dir(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("aot_{name}_{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Generates and builds a library for `src`; returns its path and C.
fn build(src: &str, name: &str, all: bool) -> (PathBuf, String) {
    let module = compile_ok(src);
    let mut g = spark::aot::Generator::new();
    if all {
        g = g.all_functions();
    }
    let summary = g.add(&module).unwrap();
    assert!(summary.compiled > 0, "{summary:?}");
    let c = g.finish().unwrap();
    let lib = out_dir(name).join(format!("lib.{}", spark::aot::library_extension(None)));
    spark::aot::compile(&c, &lib, &spark::aot::CompileOptions::default())
        .unwrap_or_else(|e| panic!("{e}\n{c}"));
    (lib, c)
}

fn call(module: &Rc<spark::Module<World>>, mode: JitMode, f: &str, args: &[Value]) -> (Value, u64) {
    let mut vm = Vm::new();
    vm.config_mut().jit = mode;
    let mut world = World::new();
    let mut inst = Instance::new(Rc::clone(module), SELF);
    inst.init_globals(&mut vm, &mut world).unwrap();
    let v = inst.call(&mut vm, f, args, &mut world).unwrap();
    (v, vm.last_instruction_count())
}

const FIB: &str = r#"
fn fib(n: int) -> int {
    if n < 2 { return n }
    return fib(n - 1) + fib(n - 2)
}
fn sum_to(n: int) -> float {
    var s = 0.0
    for i in 0..n { s += float(i) * 0.5 }
    return s
}
"#;

#[test]
fn a_library_attaches_to_its_module_and_runs_natively() {
    if !have_compiler() {
        return;
    }
    let (lib, c) = build(FIB, "fib", false);
    assert!(c.contains("spark_aot_lib"));
    let loaded = spark::aot::load(&lib).unwrap();
    assert_eq!(loaded.modules, 1);
    assert!(loaded.functions >= 2, "{loaded:?}");

    let module = compile_ok(FIB);
    let stats = module.jit_stats();
    assert!(stats.ahead_of_time, "{stats:?}");
    assert!(stats.compiled >= 2);
    let reference = call(&compile_ok(FIB), JitMode::Off, "fib", &[Value::Int(20)]);
    assert_eq!(reference.0, Value::Int(6765));
    let native = call(&module, JitMode::Auto, "fib", &[Value::Int(20)]);
    assert_eq!(native, reference);
    let runs = module.jit_stats().native_runs;
    assert!(runs > 0, "the library's code did not run");
    let sum = call(&module, JitMode::Auto, "sum_to", &[Value::Int(1000)]);
    assert_eq!(
        sum,
        call(&module, JitMode::Off, "sum_to", &[Value::Int(1000)])
    );

    // Another module (one instruction differs) does not attach.
    let other = compile_ok(&FIB.replace("0.5", "0.25"));
    assert!(!other.jit_stats().ahead_of_time);
}

/// Loops entered with a stale heap value in a dead register the loop
/// writes plain values to: the value is dropped on the way in (`dropped`)
/// or the plain copy of the function runs (`copied`, where a store comes
/// first); neither leaves native code.
const STALE: &str = r#"
struct Q {
    x: float
    n: int
}
fn dropped(n: int) -> float {
    var acc = float(("abc" + str(n)).len())
    for k in 0..n {
        let d = float(k) * 0.5
        acc += d * d
    }
    return acc
}
fn copied(n: int) -> float {
    var qs: [Q] = [Q { x: 1.0, n: 1 }, Q { x: 2.0, n: 2 }]
    var acc = float(("abc" + str(n)).len())
    for k in 0..n {
        qs[k % 2].x = float(k)
        let d = qs[0].x * 0.5
        acc += d * d
    }
    return acc + float(qs[1].n)
}
"#;

#[test]
fn stale_heap_values_before_loops_stay_in_native_code() {
    if !have_compiler() {
        return;
    }
    let (lib, c) = build(STALE, "stale", true);
    assert!(c.contains("goto P"), "no plain copy:\n{c}");
    spark::aot::load(&lib).unwrap();
    let module = compile_ok(STALE);
    assert!(module.jit_stats().ahead_of_time);
    for f in ["dropped", "copied"] {
        for n in [0, 1, 7, 300] {
            let reference = call(&compile_ok(STALE), JitMode::Off, f, &[Value::Int(n)]);
            let native = call(&module, JitMode::Auto, f, &[Value::Int(n)]);
            assert_eq!(native, reference, "{f}({n})");
        }
    }
    let st = module.jit_stats();
    assert!(st.native_runs > 0, "{st:?}");
    assert_eq!(st.side_exits, 0, "{st:?}");
}

#[test]
fn foreign_files_and_libraries_are_refused() {
    let dir = out_dir("foreign");
    let missing = spark::aot::load(&dir.join("missing.so"));
    assert!(missing.is_err());
    let junk = dir.join("junk.so");
    std::fs::write(&junk, b"not a library").unwrap();
    assert!(spark::aot::load(&junk).is_err());
    if !have_compiler() {
        return;
    }
    // A library from another engine build: same layout, other ABI hash.
    let (_, c) = build(FIB, "abi", false);
    let start = c.find("static const spk_lib_desc spk_lib = {").unwrap();
    let abi_at = c[start..].find("{0x").unwrap() + start;
    let abi_at = c[abi_at + 1..].find("{0x").unwrap() + abi_at + 1;
    // Flip the first hex digit of the first ABI word.
    let mut bad = c.clone();
    let digit = &c[abi_at + 3..abi_at + 4];
    let flipped = if digit == "0" { "1" } else { "0" };
    bad.replace_range(abi_at + 3..abi_at + 4, flipped);
    let lib = dir.join(format!("other.{}", spark::aot::library_extension(None)));
    spark::aot::compile(&bad, &lib, &spark::aot::CompileOptions::default()).unwrap();
    let e = spark::aot::load(&lib).unwrap_err();
    assert!(e.to_string().contains("another engine build"), "{e}");
}

#[test]
fn compile_errors_are_reported() {
    if !have_compiler() {
        return;
    }
    let lib = out_dir("broken").join("lib.so");
    let e = spark::aot::compile(
        "this is not C",
        &lib,
        &spark::aot::CompileOptions::default(),
    )
    .unwrap_err();
    assert!(matches!(e, spark::aot::AotError::Compile { .. }), "{e}");
    assert!(!lib.exists());
}

/// A library path relative to the current directory builds (the C
/// compiler runs in the output directory, so the paths it gets are made
/// absolute first).
#[test]
fn relative_output_paths_build() {
    if !have_compiler() {
        return;
    }
    let module = compile_ok(FIB);
    let mut g = spark::aot::Generator::new();
    g.add(&module).unwrap();
    let c = g.finish().unwrap();
    let dir = out_dir("relative");
    // `dir` as seen from the current directory: up to the common
    // ancestor, then down.
    let cwd = std::env::current_dir().unwrap();
    let common = cwd
        .ancestors()
        .find(|a| dir.starts_with(a))
        .expect("a common ancestor")
        .to_path_buf();
    let mut rel = PathBuf::new();
    for _ in cwd.strip_prefix(&common).unwrap().components() {
        rel.push("..");
    }
    rel.push(dir.strip_prefix(&common).unwrap());
    assert!(rel.is_relative());
    let lib = rel
        .join("sub")
        .join(format!("lib.{}", spark::aot::library_extension(None)));
    spark::aot::compile(&c, &lib, &spark::aot::CompileOptions::default())
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(dir.join("sub").join(lib.file_name().unwrap()).exists());
}

#[test]
fn module_fingerprints_ignore_paths_and_follow_code() {
    if !have_compiler() {
        return;
    }
    let (reg, _) = registry();
    // Struct and enum types record the path of the script declaring them;
    // the fingerprint must not.
    let src = format!(
        "{FIB}\nstruct P {{\n    x: float\n    n: int\n}}\nenum K {{\n    A\n    B(int)\n}}\nfn walk(ps: [P], k: K) -> float {{\n    var s = 0.0\n    for p in ps {{ s += p.x }}\n    match k {{\n        K.A => {{ s += 1.0 }}\n        K.B(n) => {{ s += float(n) }}\n    }}\n    return s\n}}\nfn mk() -> [P] {{ return [P {{ x: 1.0, n: 2 }}] }}\nfn kb() -> K {{ return K.B(3) }}\n"
    );
    let a = spark::compile(&src, "a/one.spark", &reg).unwrap();
    let b = spark::compile(&src, "elsewhere/two.spark", &reg).unwrap();
    let mut ga = spark::aot::Generator::new();
    ga.add(&a).unwrap();
    let mut gb = spark::aot::Generator::new();
    gb.add(&b).unwrap();
    let (ca, cb) = (ga.finish().unwrap(), gb.finish().unwrap());
    let strip = |c: &str| {
        c.lines()
            .filter(|l| !l.starts_with("/* ---- module"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(strip(&ca), strip(&cb), "generation must be deterministic");
}

#[test]
#[ignore = "prints generated C: cargo test -p spark-lang --test aot -- --ignored --nocapture"]
fn print_generated_c() {
    let src = std::env::var("SPARK_AOT_SOURCE")
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_else(|| FIB.to_string());
    let module = compile_ok(&src);
    let mut g = spark::aot::Generator::new().all_functions();
    println!("{:?}", g.add(&module).unwrap());
    println!("{}", g.finish().unwrap());
}
