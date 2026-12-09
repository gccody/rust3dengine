//! Robustness: compile speed on large inputs and "never panic on any input"
//! checks over thousands of truncated and mutated programs.

mod common;

use common::*;
use spark::{Instance, Value, Vm, VmConfig, compile};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Generates a realistic script of roughly `lines` lines.
fn generate_script(lines: usize) -> String {
    let mut src = String::from(
        "export var speed: float = 5.0\nexport var target: entity\nvar timer = 0.0\nlet GRAVITY = 9.81\nvar history: [vec3] = []\n\n",
    );
    let mut i = 0;
    while src.lines().count() < lines {
        src.push_str(&format!(
            "fn helper_{i}(a: float, b: int, v: vec3) -> float {{
    var acc = a * 2.0 + float(b)
    let dir = v.normalized() * speed
    for k in 0..b {{
        if k % 2 == 0 {{
            acc += dir.length() * 0.5
        }} else if k % 3 == 0 {{
            acc -= math.sin(float(k)) / (1.0 + math.abs(acc))
        }} else {{
            acc *= 0.99
        }}
    }}
    var arr = [1, 2, 3]
    arr.push(b)
    while acc > 1000.0 {{ acc /= 2.0 }}
    let q = quat.from_euler(0.0, a, 0.0)
    let rotated = q * vec3(1, 0, 0) + vec3.up()
    history.push(rotated)
    if input.key_down(\"W\") and not input.key_down(\"S\") {{
        self.position += rotated * 0.1
    }}
    return acc + rotated.x + float(arr.len())
}}

"
        ));
        i += 1;
    }
    src.push_str(
        "fn on_update(dt: float) {\n    timer += dt\n    let r = helper_0(dt, 3, vec3(1, 2, 3))\n}\n",
    );
    src
}

#[test]
fn compiles_five_thousand_lines_quickly() {
    let src = generate_script(5000);
    let line_count = src.lines().count();
    assert!(line_count >= 5000, "{line_count}");
    let (reg, _) = registry();
    let mut best = Duration::MAX;
    for _ in 0..3 {
        let start = Instant::now();
        let module = compile(&src, "big.spark", &reg).expect("generated script compiles");
        best = best.min(start.elapsed());
        assert!(module.instruction_count() > 10_000);
    }
    eprintln!("compiled {line_count} lines in {best:?}");
    // The strict sub-100ms goal applies to optimized builds; unoptimized
    // debug builds get a generous bound so the test is not flaky.
    let limit = if cfg!(debug_assertions) {
        Duration::from_millis(2_000)
    } else {
        Duration::from_millis(100)
    };
    assert!(
        best < limit,
        "compiling {line_count} lines took {best:?} (limit {limit:?})"
    );

    // And it actually runs.
    let mut h = Harness::new(&src);
    let hooks = h.hooks;
    h.inst
        .call_hook_id(
            &mut h.vm,
            hooks.on_update,
            &[Value::Float(0.016)],
            &mut h.world,
        )
        .unwrap();
}

#[test]
fn compile_errors_in_large_files_are_fast_and_capped() {
    let mut src = String::new();
    for i in 0..2000 {
        src.push_str(&format!("fn f{i}() {{\n    let a = undefined_{i}\n}}\n"));
    }
    let (reg, _) = registry();
    let start = Instant::now();
    let errs = compile(&src, "bad.spark", &reg).unwrap_err();
    let elapsed = start.elapsed();
    assert_eq!(errs.len(), spark::MAX_DIAGNOSTICS);
    assert!(errs.last().unwrap().message.starts_with("too many errors"));
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
}

const SAMPLES: &[&str] = &[
    "export var speed: float = 5.0\nvar t = 0.0\nfn on_update(dt: float) {\n    t += dt * speed\n    if t > 1.0 { t = 0.0 }\n    self.position.y += math.sin(t)\n}\n",
    "fn fib(n: int) -> int {\n    if n < 2 { return n }\n    return fib(n - 1) + fib(n - 2)\n}\nfn run() -> int { return fib(10) }\n",
    "var items: [str] = []\nfn add(s: str) { items.push(s + \"!\") }\nfn run() -> int {\n    for i in 0..5 { add(str(i)) }\n    var n = 0\n    for s in items { n += s.len() }\n    return n\n}\n",
    "let Q = quat.identity()\nfn run() -> vec3 {\n    var v = vec3(1, 2, 3)\n    v.x *= 2\n    let r = Q * quat.from_euler(0.1, 0.2, 0.3)\n    return r * v + vec3.up() / 2\n}\nfn on_collision(other: entity) { if other.has_tag(\"x\") { world.destroy(other) } }\n",
    "fn run() -> str {\n    var s = \"a\\n\\t\\\"\"\n    /* comment */ let b = [[1], [2, 3]]\n    b[1][0] = -9223372036854775808\n    while true { break }\n    return s + str(b) // done\n}\n",
];

/// Compiles `src`; if it compiles, runs every zero-argument function and
/// every hook under tight limits. Must never panic.
fn exercise(src: &str, vm: &mut Vm) -> bool {
    let (reg, hooks) = registry();
    let Ok(module) = compile(src, "fuzz.spark", &reg) else {
        return false;
    };
    let module = Rc::new(module);
    let mut world = World::new();
    let mut inst = Instance::new(Rc::clone(&module), SELF);
    let _ = inst.init_globals(vm, &mut world);
    let names: Vec<String> = module.function_names().map(str::to_string).collect();
    for name in names {
        let _ = inst.call(vm, &name, &[], &mut world);
    }
    let _ = inst.call_hook_id(vm, hooks.on_update, &[Value::Float(0.1)], &mut world);
    let _ = inst.call_hook_id(vm, hooks.on_collision, &[Value::Entity(OTHER)], &mut world);
    true
}

fn fuzz_vm() -> Vm {
    Vm::with_config(VmConfig {
        instruction_budget: Some(20_000),
        max_call_depth: 64,
        max_registers: 1 << 16,
        max_allocation_bytes: Some(64 << 20),
        ..VmConfig::default()
    })
}

#[test]
fn truncated_programs_never_panic() {
    let mut vm = fuzz_vm();
    let mut compiled = 0;
    for sample in SAMPLES {
        assert!(exercise(sample, &mut vm), "sample must compile:\n{sample}");
        for (cut, _) in sample.char_indices() {
            compiled += usize::from(exercise(&sample[..cut], &mut vm));
            compiled += usize::from(exercise(&sample[cut..], &mut vm));
        }
    }
    assert!(compiled > 20, "only {compiled} truncated programs compiled");
}

/// Deterministic xorshift for reproducible mutations.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(n).unwrap()).unwrap()
    }
}

const FRAGMENTS: &[&str] = &[
    "(",
    ")",
    "{",
    "}",
    "[",
    "]",
    "\"",
    ".",
    "..",
    "=",
    "==",
    "+",
    "-",
    "*",
    "/",
    "%",
    "+=",
    "\n",
    ";",
    ",",
    ":",
    "->",
    "fn",
    "let",
    "var",
    "export",
    "if",
    "else",
    "while",
    "for",
    "in",
    "return",
    "break",
    "continue",
    "and",
    "or",
    "not",
    "self",
    "0",
    "1.5",
    "-1",
    "x",
    "v",
    "dt",
    "vec3(1,2,3)",
    "quat.identity()",
    "math.sin(",
    "[1, 2]",
    "\"s\"",
    "/*",
    "*/",
    "//",
    "é",
    "@",
    "9999999999999999999999",
    "0x",
    "1e",
    ".5",
    "true",
    "int",
    "float",
    "str",
    "entity",
    "[int]",
];

#[test]
fn mutated_programs_never_panic() {
    let mut rng = Rng(0x1234_5678_9ABC_DEF1);
    let mut vm = fuzz_vm();
    let mut compiled = 0;
    for round in 0..3000 {
        let base = SAMPLES[round % SAMPLES.len()];
        let mut chars: Vec<String> = base.chars().map(String::from).collect();
        for _ in 0..1 + rng.below(4) {
            let pos = rng.below(chars.len() + 1);
            match rng.below(3) {
                0 => chars.insert(pos, FRAGMENTS[rng.below(FRAGMENTS.len())].to_string()),
                1 if pos < chars.len() => {
                    chars.remove(pos);
                }
                _ if pos < chars.len() => {
                    chars[pos] = FRAGMENTS[rng.below(FRAGMENTS.len())].to_string();
                }
                _ => {}
            }
        }
        let src: String = chars.concat();
        compiled += usize::from(exercise(&src, &mut vm));
    }
    // A healthy share of mutants still compile and therefore also run.
    assert!(compiled > 100, "only {compiled} mutants compiled");
}

#[test]
fn random_token_soup_never_panics() {
    let mut rng = Rng(42);
    let mut vm = fuzz_vm();
    for _ in 0..1500 {
        let n = 1 + rng.below(60);
        let src: String = (0..n)
            .map(|_| {
                let f = FRAGMENTS[rng.below(FRAGMENTS.len())];
                if rng.below(2) == 0 {
                    format!("{f} ")
                } else {
                    f.to_string()
                }
            })
            .collect();
        exercise(&src, &mut vm);
        exercise(&format!("fn run() {{\n{src}\n}}"), &mut vm);
    }
}

#[test]
fn worst_case_legal_nesting_fits_in_a_small_stack() {
    // Maximal block nesting combined with a maximal-height expression must
    // compile and run on a 2 MiB thread (the default test/thread stack).
    let handle = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let depth = 100;
            let mut src = String::from("fn main() -> int {\n    var x = 0\n");
            for _ in 0..depth {
                src.push_str("if true {\n");
            }
            src.push_str(&format!("x = 0{}\n", " + 1".repeat(127)));
            let parens = format!("{}x{}", "(".repeat(20), ")".repeat(20));
            src.push_str(&format!("x = {parens} - -x + -(-(-(-x)))\n"));
            for _ in 0..depth {
                src.push_str("}\n");
            }
            src.push_str("    return x\n}\n");
            let mut h = Harness::new(&src);
            h.call_ok("main", &[]).as_int()
        })
        .expect("spawn thread");
    assert_eq!(handle.join().expect("no stack overflow"), Some(381));
}

/// Guards against compile-time regressions without depending on the
/// machine's speed: compiling must stay within a fixed factor of tokenizing
/// the same source (both measured as the best of several runs).
///
/// The two are timed alternately, not one batch after the other, so both see
/// the same conditions: on a machine with fewer cores than test threads, a
/// test running alongside slowed every compile of a batched measurement and
/// none of the (earlier) lexing runs, doubling the ratio.
#[test]
fn compile_time_stays_proportional_to_lexing() {
    let src = generate_script(6000);
    let (reg, _) = registry();
    let time = |f: &mut dyn FnMut()| {
        let t = Instant::now();
        f();
        t.elapsed()
    };
    let (mut lex, mut full) = (Duration::MAX, Duration::MAX);
    for _ in 0..21 {
        lex = lex.min(time(&mut || {
            std::hint::black_box(spark::lexer::tokenize(&src));
        }));
        full = full.min(time(&mut || {
            std::hint::black_box(compile(&src, "big.spark", &reg).expect("compiles"));
        }));
    }
    let ratio = full.as_secs_f64() / lex.as_secs_f64().max(1e-9);
    eprintln!("compile/lex ratio: {ratio:.2} ({full:?} / {lex:?})");
    assert!(
        ratio < MAX_COMPILE_TO_LEX_RATIO,
        "compiling took {ratio:.1}x as long as lexing ({full:?} vs {lex:?})"
    );
}

/// The ratio measured when the guard was added was about 4.7 (debug test
/// profile, best of 11), and it still is on a developer machine; it depends
/// on the processor and the allocator, though: CI runners measured 6.1
/// (Linux) and 7.2 (Windows). The bound is about twice the local ratio, so
/// compile time doubling against lexing (or worse: a quadratic pass) fails
/// everywhere while no runner trips it by chance.
const MAX_COMPILE_TO_LEX_RATIO: f64 = 10.0;

#[test]
fn deeply_nested_type_chains_are_rejected_without_overflow() {
    // Long chains of structs, declared forwards (built recursively on
    // demand) and backwards (built one by one), on a small stack.
    let handle = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let n = 5000;
            let forward: String = (0..n)
                .map(|i| format!("struct S{i} {{ a: S{} }}\n", i + 1))
                .chain(std::iter::once(format!(
                    "struct S{n} {{ x: int }}\nfn f(s: S0) {{ }}\n"
                )))
                .collect();
            let backward: String = std::iter::once("struct S0 { x: int }\n".to_string())
                .chain(
                    (1..=n).map(|i| format!("struct S{i} {{ a: S{}, b: [S{}] }}\n", i - 1, i - 1)),
                )
                .chain(std::iter::once(format!(
                    "fn f(s: S{n}) -> bool {{ return s == s }}\n"
                )))
                .collect();
            let enums: String = std::iter::once("enum E0 { A }\n".to_string())
                .chain((1..=n).map(|i| format!("enum E{i} {{ A(E{}), B }}\n", i - 1)))
                .collect();
            let mut found = Vec::new();
            for src in [forward, backward, enums] {
                let d = compile_errs(&src);
                found.push(d.iter().any(|d| d.message.contains("nested too deeply")));
            }
            found
        })
        .expect("spawn thread");
    assert_eq!(
        handle.join().expect("no stack overflow"),
        vec![true, true, true]
    );
}
