//! Runs a standalone Spark program for the cross-language benchmarks
//! (`benches/cross`): compiles the file, initializes its globals, calls
//! `main() -> int` without instruction or allocation limits and prints
//! anything it printed, then the result. Compile and run times and the
//! number of instructions executed go to stderr.
//!
//! `cargo run --release -p spark-lang --example sparkrun -- prog.spk`
//! (`SPARK_DISASM=1` also prints the bytecode; `SPARK_JIT=0` interprets
//! only, `SPARK_JIT=force` compiles every function on its first call, and
//! `SPARK_JIT_DUMP=1` prints the Cranelift IR and machine-code size of
//! every compiled function; `SPARK_RSS=1` prints the process's resident
//! memory by kind at the end, `SPARK_RSS=2` also every mapping with at
//! least 256 KiB resident; Linux only). The host registers one
//! import, `host.noop(x: float) -> float`, for the host-call benchmark.
//!
//! Ahead-of-time code (`spark::aot`): `SPARK_AOT_BUILD=<lib>` translates
//! the program to C, builds the shared library `<lib>` and exits;
//! `SPARK_AOT_LIB=<lib>` loads such a library before compiling, so the
//! program runs its code (`SPARK_AOT_ALL=1` translates every function the
//! JIT would accept, not only those expected to pay off).

#![allow(clippy::print_stdout, clippy::print_stderr)]

use spark::{HostRegistry, Instance, Type, Value, Vm, VmConfig, compile};
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Instant;

/// The allocator of the engine's player and editor, so allocation-heavy
/// programs measure what games get.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        println!("usage: sparkrun <program.spk>");
        return ExitCode::FAILURE;
    };
    let src = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cannot read {path}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut reg: HostRegistry<u64> = HostRegistry::new();
    let noop = reg.function("host", "noop", &[Type::Float], Type::Float, |calls, a| {
        *calls += 1;
        Ok(a[0].clone())
    });
    if let Err(e) = noop {
        eprintln!("cannot register host.noop: {e}");
        return ExitCode::FAILURE;
    }
    if let Some(lib) = std::env::var_os("SPARK_AOT_LIB") {
        match spark::aot::load(std::path::Path::new(&lib)) {
            Ok(l) => eprintln!("aot: loaded {} functions", l.functions),
            Err(e) => eprintln!("aot: not loaded: {e}"),
        }
    }
    let t0 = Instant::now();
    let module = match compile(&src, &path, &reg) {
        Ok(m) => Rc::new(m),
        Err(d) => {
            eprintln!("{}", spark::render_all(&d, &src, &path));
            return ExitCode::FAILURE;
        }
    };
    let compile_time = t0.elapsed();
    if let Some(lib) = std::env::var_os("SPARK_AOT_BUILD") {
        let mut g = spark::aot::Generator::new();
        if std::env::var_os("SPARK_AOT_ALL").is_some() {
            g = g.all_functions();
        }
        let t = Instant::now();
        let r = g.add(&*module).and_then(|s| {
            eprintln!(
                "aot: {} of {} functions translated",
                s.compiled, s.functions
            );
            for (f, why) in &s.refused {
                eprintln!("aot: `{f}` stays interpreted: {why}");
            }
            g.finish()
        });
        let r = r.and_then(|c| {
            spark::aot::compile(
                &c,
                std::path::Path::new(&lib),
                &spark::aot::CompileOptions {
                    keep_source: std::env::var_os("SPARK_AOT_KEEP_C").is_some(),
                    ..Default::default()
                },
            )
        });
        return match r {
            Ok(cc) => {
                eprintln!(
                    "aot: built with {} in {:.0} ms",
                    cc.program.display(),
                    t.elapsed().as_secs_f64() * 1e3
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("aot: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if std::env::var_os("SPARK_DISASM").is_some() {
        eprintln!("{}", module.disassemble());
    }
    let mut vm = Vm::with_config(VmConfig {
        instruction_budget: None,
        max_allocation_bytes: None,
        ..VmConfig::default()
    });
    let mut calls = 0u64;
    let mut inst = Instance::new(Rc::clone(&module), 1);
    if let Err(e) = inst.init_globals(&mut vm, &mut calls) {
        eprintln!("runtime error: {e}");
        return ExitCode::FAILURE;
    }
    let t1 = Instant::now();
    let result = inst.call(&mut vm, "main", &[], &mut calls);
    let run_time = t1.elapsed();
    for line in vm.take_output() {
        println!("{line}");
    }
    match result {
        Ok(Value::Int(v)) => println!("{v}"),
        Ok(v) => println!("{v:?}"),
        Err(e) => {
            eprintln!("runtime error: {e}");
            return ExitCode::FAILURE;
        }
    }
    let instructions = vm.last_instruction_count();
    #[allow(clippy::cast_precision_loss)]
    let per = run_time.as_secs_f64() * 1e9 / instructions.max(1) as f64;
    let (code_bytes, ir) = module.jit_code_size();
    let js = module.jit_stats();
    eprintln!(
        "compile_ms={:.3} run_ms={:.3} instructions={instructions} ns_per_instruction={per:.2} jit_functions={} jit_code_bytes={code_bytes} jit_ir={ir} jit_code_memory={} jit_fact_hits={} jit_hoisted_loops={} jit_hoisted_entries={} jit_loop_fallbacks={}",
        compile_time.as_secs_f64() * 1e3,
        run_time.as_secs_f64() * 1e3,
        module.jit_compiled_functions(),
        js.code_memory,
        js.fact_hits,
        js.hoisted_loops,
        js.hoisted_entries,
        js.loop_fallbacks,
    );
    // `SPARK_RSS=1`: where the resident memory is (Linux), for the JIT's
    // memory measurements.
    if std::env::var_os("SPARK_RSS").is_some()
        && let Ok(status) = std::fs::read_to_string("/proc/self/status")
    {
        let keep = [
            "VmRSS", "RssAnon", "RssFile", "RssShmem", "VmHWM", "VmData", "VmPTE",
        ];
        let line: Vec<&str> = status
            .lines()
            .filter(|l| keep.iter().any(|k| l.starts_with(k)))
            .collect();
        eprintln!(
            "{}",
            line.join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    if std::env::var_os("SPARK_RSS").is_some_and(|v| v == "2")
        && let Ok(smaps) = std::fs::read_to_string("/proc/self/smaps")
    {
        // Mappings with at least 256 KiB resident.
        let mut head = "";
        for l in smaps.lines() {
            if l.split_whitespace().next().is_some_and(|w| w.contains('-')) {
                head = l;
            } else if let Some(kb) = l.strip_prefix("Rss:")
                && kb
                    .trim()
                    .trim_end_matches(" kB")
                    .parse::<u64>()
                    .is_ok_and(|k| k >= 256)
            {
                eprintln!("{kb:>12}  {head}");
            }
        }
    }
    ExitCode::SUCCESS
}
