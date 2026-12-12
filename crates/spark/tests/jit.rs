//! The native-code tier (`src/jit`) must be invisible except for speed.
//! These tests run programs three ways — interpreter only
//! ([`JitMode::Off`]), the JIT with its normal thresholds
//! ([`JitMode::Auto`]) and the JIT compiling every function on its first
//! call and entering loops at their first back-edge ([`JitMode::Eager`]) —
//! and require identical outcomes: results, errors with their messages,
//! locations and call stacks, instruction counts, printed output, host
//! side effects and global state, including when an instruction or
//! allocation budget runs out at any point, when limits are hit inside
//! native code, and on side exits from deeply nested native calls. A
//! seeded random program generator adds coverage the hand-written
//! programs miss.

mod common;

use common::*;
use spark::{Instance, JitMode, Module, Type, Value, Vm, VmConfig};
use std::rc::Rc;

const PROGRAM: &str = r#"
struct P {
    x: float
    y: float
    tags: [str]
    mut fn shift(d: float) { this.x += d
 this.y -= d }
    fn len2() -> float { return this.x * this.x + this.y * this.y }
}
enum Shape { Dot, Circle(float), Rect(float, float) }
var points: [P] = [P { x: 1.0, y: 2.0 }, P { x: 3.0, y: 4.0 }]
var counter = 0
var name = "n"
var table: {str: int} = {}

fn fib(n: int) -> int {
    if n < 2 { return n }
    return fib(n - 1) + fib(n - 2)
}
fn area(s: Shape) -> float {
    match s {
        Dot => return 0.0
        Circle(r) => return 3.0 * r * r
        Rect(w, h) => return w * h
    }
}
fn math_mix() -> str {
    var acc = 0.0
    var v = vec3(1.0, 2.0, 3.0)
    var i = 0
    while i < 40 {
        acc += float(i) * 0.5 - math.sqrt(float(i))
        v = v * 1.5 + vec3(0.0, 1.0, 0.0)
        v.y = v.y / 2.0
        if acc > 10.0 and not (v.x < 0.0) { acc -= 3.0 }
        i += 1
    }
    for k in 10..0 step -3 { acc += float(k) }
    let w = vec2(acc, -acc)
    return str(acc) + " " + str(v) + " " + str(w.x) + " " + str(fib(12))
}
fn heap_mix() -> str {
    var parts: [str] = []
    for i in 0..30 { parts.push("p" + str(i)) }
    var copy = parts
    copy[0] = "changed"
    var p = points[1]
    p.shift(0.5)
    p.tags.push("t")
    points[0].x += p.x
    points[1].tags = ["a", "b"]
    let q = points[1]
    points[1].y = 9.0
    var shapes: [Shape] = [Shape.Dot, Shape.Circle(2.0), Shape.Rect(2.0, 3.0)]
    var total = 0.0
    for s in shapes { total += area(s) }
    table["k" + str(counter)] = counter
    counter += 1
    name = name + "!"
    world.log(f"{parts[0]}/{copy[0]}/{parts.len()}")
    return f"{p.x} {p.len2()} {points[0].x} {q.y} {points[1].y} {total} {table.len()} {name} {self.name}"
}
fn host_mix() -> float {
    var acc = 0.0
    for i in 0..20 {
        acc += world.scale(float(i))
        self.position = self.position + vec3(1.0, 0.0, 0.0)
    }
    world.log(str(self.position))
    return acc + host_add(2, 3)
}
fn int_mix() -> str {
    var h = 17
    var hits = 0
    for i in 1..50 {
        h = (h * 31 + i) % 1000003
        h = h ^ (h << 3) & 65535 | (h >> 2)
        if h / 7 % 2 == 0 { hits += 1 }
        if str(i % 3) == "1" { hits += 2 }
        if self != world.spawn("x") { hits += 1 }
        var s = Shape.Dot
        if i % 2 == 1 { s = Shape.Circle(float(i)) }
        match s {
            Dot => hits += 1
            Circle(r) => hits += int(r) % 5
            Rect(w, h2) => hits -= 1
        }
    }
    return f"{h} {hits} {7.5 % 2.0}"
}
var grid: [[int]] = [[1, 2], [3]]
var ring: [int] = [2, 0, -1]
fn builtin_mix() -> str {
    var acc = 0.0
    var n = 0
    var v = vec3(0.5, -1.0, 2.0)
    var w = vec2(3.0, 4.0)
    var q = quat.from_euler(0.1, 0.2, 0.3)
    for i in 0..30 {
        let x = float(i) * 0.25 - 3.0
        acc += math.sin(x) + math.cos(x) * math.abs(x) + math.floor(x) + math.round(x * 1.5)
        acc += math.min(x, 1.0) + math.max(x, -1.0) + math.atan2(x, 2.0) + math.pow(1.1, x)
        acc += math.clamp(x, -1.5, 1.5) + math.lerp(x, 2.0, 0.25) + math.sign(x)
        n += math.min(i, 7) + math.max(i, 20) + math.abs(i - 15) + math.clamp(i, 3, 9)
        n += i * 7919 % 1000003 + i / 3 + i % -4 + (i - 17) / -5 + int(x * 10.0)
        v = v * 1.25 / 2.0 + vec3(x, 1.0, -x).normalized() * 0.5
        v = v.cross(vec3(0.0, 1.0, 0.0)) + v * v.dot(vec3(1.0, 0.0, 0.0))
        acc += v.length() + v.length_squared() + v.distance(vec3(1.0, 2.0, 3.0))
        w = w * 0.5 + vec2(x, 1.0) / 4.0
        acc += w.length() + w.dot(vec2(1.0, 1.0)) + w.distance(vec2(0.0, 0.0))
        q = (q * quat.from_euler(0.0, 0.05, 0.0)).normalized()
        acc += (q * vec3(1.0, 0.0, 0.0)).x + q.inverse().w + q.rotate(v).y
    }
    // Index reads into their own index register, and into the array's.
    var j = 0
    var hops = 0
    while j >= 0 {
        j = ring[j]
        hops += 1
    }
    var g = grid
    var row = g[0]
    let nested = g[1][0] + grid[0][1]
    let moved = row
    row = g[1]
    points[1].x = points[0].y
    points[0].tags = points[1].tags
    let t = points[0].tags
    counter = n
    return f"{acc} {n} {v} {w} {hops} {nested} {moved} {row} {t} {points[1].x} {counter}"
}
fn bad_shift(n: int) -> int { return 1 << n }
fn nested_fail(depth: int) -> int {
    if depth == 0 {
        world.log("about to fail")
        world.fail("boom")
        return 0
    }
    return nested_fail(depth - 1) + 1
}
fn bad_host() -> int { return world.bad_return() + 1 }
fn out_of_bounds() -> float {
    var i = 0
    var s = 0.0
    while true {
        s += points[i].x
        i += 1
    }
    return s
}
fn div_zero(n: int) -> int { return 10 / n }
fn recurse(n: int) -> int { return recurse(n + 1) + 1 }
fn grow() -> int {
    var items: [P] = []
    var text = ""
    for i in 0..100000 {
        items.push(P { x: float(i), y: 0.0 })
        text = text + "x"
    }
    return items.len() + text.len()
}
fn spin() -> int {
    var n = 0
    while true {
        n += 1
        counter += 1
        points[0].y += 1.0
    }
    return n
}
"#;

/// More programs for the JIT: every class of plain value live across loop
/// headers and calls, edge cases of the arithmetic it compiles, recursion
/// and side exits in nested native frames.
const JIT_PROGRAM: &str = r#"
struct Acc {
    total: float
    hits: int
    mut fn add(x: float) { this.total += x
 this.hits += 1 }
}
var gf = 1.5
var gi = 7
var gv = vec3(1.0, 2.0, 3.0)
var gacc = Acc { total: 0.0, hits: 0 }
var arr: [int] = [1, 2, 3, 4, 5, 6, 7, 8]

fn ints(a: int, b: int) -> str {
    let min = -9223372036854775807 - 1
    var s = 0
    s += a * b + a - b
    s += a / b + a % b
    s += min / -1 + min % -1
    s += (a << 3) + (a >> 1) + (a & b) + (a | b) + (a ^ b)
    s += math.abs(min) + math.abs(a - b) + math.min(a, b) + math.max(a, b)
    s += math.clamp(a, b, b + 10) + -a
    let c = a < b
    let d = a <= b and b != a or a == 3
    if c { s += 1 }
    if d { s += 10 }
    return str(s)
}

fn floats(x: float, y: float) -> str {
    let nan = 0.0 / 0.0
    let inf = 1.0 / 0.0
    var r = x * y + x - y + x / y + x % y + -x
    r += math.sqrt(x) + math.abs(-y) + math.floor(x) + math.ceil(y)
    r += math.min(x, y) + math.max(x, nan) + math.clamp(x, 0.5, 1.0) + math.lerp(x, y, 0.3)
    let i = int(x * 1000.0) + int(nan) + int(inf) + int(-inf)
    let b = nan < x or nan == nan or nan != nan or x >= y or x > y or x <= y
    let v = vec2(x, y) * 2.0 / 3.0 + vec2(1.0, -1.0) - vec2(y, x)
    let w = vec3(x, y, x) * vec3(2.0, 3.0, 4.0) / vec3(1.0, 2.0, 0.0) * 0.5
    let q = quat(x, y, 0.5, 1.0)
    return f"{r} {i} {b} {v} {w} {v.length()} {w.length_squared()} {v.dot(v)} {q.x + q.w} {w.x} {v.y}"
}

fn comps() -> float {
    var v = vec3(1.0, 2.0, 3.0)
    var w = vec2(0.5, 0.25)
    var q = quat(0.0, 0.0, 0.0, 1.0)
    var s = 0.0
    for i in 0..300 {
        v.x = v.y + 0.5
        v.z = v.x * 0.25
        w.y = w.x + float(i)
        q.z = 0.125
        s += v.x + v.y + v.z + w.x + w.y + q.z + q.w
    }
    return s
}

fn live_classes(n: int) -> str {
    var i = 0
    var f = 0.5
    var b = false
    var v2 = vec2(1.0, 2.0)
    var v3 = vec3(1.0, 2.0, 3.0)
    var q = quat(0.0, 0.0, 0.0, 1.0)
    var e = self
    var s = "x"
    var a: [int] = [1]
    var acc = Acc { total: 0.0, hits: 0 }
    while i < n {
        f = f * 1.01 + 0.5
        b = not b
        v2 = v2 + vec2(0.5, 0.25)
        v3 = v3 * 1.001
        q.w = q.w * 0.999
        if i % 100 == 0 { s = s + "y"
 a.push(i) }
        acc.add(f)
        if b { e = self } else { e = world.spawn("z") }
        i += 1
    }
    return f"{i} {f} {b} {v2} {v3} {q.w} {e == self} {s.len()} {a.len()} {acc.total} {acc.hits}"
}

fn fact(n: int) -> int {
    if n <= 1 { return 1 }
    return n * fact(n - 1)
}
fn even(n: int) -> bool {
    if n == 0 { return true }
    return odd(n - 1)
}
fn odd(n: int) -> bool {
    if n == 0 { return false }
    return even(n - 1)
}
fn recursion() -> str {
    var s = 0
    for i in 0..200 { s += fact(i % 20) % 1000 }
    var k = 0
    for i in 0..100 { if even(i) { k += 1 } }
    return f"{s} {k}"
}

fn level3(x: int) -> int { return 100 / x }
fn level2(x: int, y: float) -> int { let v = vec3(y, y, y)
 return level3(x) + int(v.x) }
fn level1(x: int) -> int {
    var t = 0
    var names: [str] = ["a"]
    for i in 0..50 { t += level2(x - i, float(i))
 names.push("n") }
    return t + names.len()
}

fn globals_loop() -> float {
    var s = 0.0
    for i in 0..500 {
        gf = gf * 0.5 + 1.0
        gi = gi * 3 % 1000
        gv = gv + vec3(0.1, 0.2, 0.3)
        gacc.total += gf
        arr[i % 8] = arr[(i + 1) % 8] + gi
        s += gf + float(gi) + gv.y + float(arr[i % 8] % 7)
    }
    return s
}

fn steps() -> int {
    var n = 0
    for i in 9223372036854775800..9223372036854775807 step 3 { n += 1 }
    for i in 10..-10 step -7 { n += i }
    for i in 0..1000 step 13 { n += i % 5 }
    return n
}

fn sends() -> int {
    var n = 0
    for i in 0..20 {
        if i % 5 == 0 { world.log("tick") }
        print(f"line {i}")
        n += i
    }
    return n
}

fn shapes(n: int) -> float {
    var t = 0.0
    for i in 0..n {
        var s = Shape.Dot
        if i % 3 == 1 { s = Shape.Circle(float(i)) }
        if i % 3 == 2 { s = Shape.Rect(float(i), 2.0) }
        t += area(s)
    }
    return t
}
"#;

/// What one call did, rendered for comparison.
#[derive(Clone, Debug, PartialEq)]
struct Outcome {
    result: String,
    instructions: u64,
    globals: String,
    log: Vec<String>,
    position: String,
    output: Vec<String>,
    messages: usize,
}

const MODES: [JitMode; 3] = [JitMode::Off, JitMode::Auto, JitMode::Eager];

fn program() -> String {
    format!("{PROGRAM}\n{JIT_PROGRAM}")
}

/// Runs `func` `calls` times on one VM and instance in `mode`; returns
/// the outcome of every call.
fn run(
    module: &Rc<Module<World>>,
    func: &str,
    args: &[Value],
    mode: JitMode,
    calls: usize,
    config: &dyn Fn(&mut VmConfig),
) -> Vec<Outcome> {
    let mut vm = Vm::new();
    vm.config_mut().jit = mode;
    let mut world = World::new();
    let mut inst = Instance::new(Rc::clone(module), SELF);
    inst.init_globals(&mut vm, &mut world).unwrap();
    config(vm.config_mut());
    let mut out = Vec::new();
    for _ in 0..calls {
        let result = match inst.call(&mut vm, func, args, &mut world) {
            Ok(v) => format!("ok: {v:?}"),
            Err(e) => format!("error: {e}"),
        };
        let globals = inst
            .module()
            .globals()
            .iter()
            .map(|g| format!("{} = {:?}", g.name, inst.get_global(&g.name)))
            .collect::<Vec<_>>()
            .join("; ");
        out.push(Outcome {
            result,
            instructions: vm.last_instruction_count(),
            globals,
            log: world.log.clone(),
            position: format!("{:?}", world.positions.get(&SELF)),
            output: vm.take_output(),
            messages: vm.take_messages().len(),
        });
    }
    // A function the JIT's analysis accepts must also translate: a
    // failure there is a bug that would otherwise only show as lost speed.
    assert_eq!(
        module.jit_stats().translation_failures,
        0,
        "`{func}` in {mode:?}: a function failed to translate: {:?}",
        module.jit_stats()
    );
    out
}

/// Runs `func` in every mode (each on a freshly compiled module, `calls`
/// times so that `Auto` gets hot) and returns the identical outcomes.
#[track_caller]
fn same(
    src: &str,
    func: &str,
    args: &[Value],
    calls: usize,
    config: &dyn Fn(&mut VmConfig),
) -> Vec<Outcome> {
    let reference = run(&compile_ok(src), func, args, JitMode::Off, calls, config);
    for mode in [JitMode::Auto, JitMode::Eager] {
        let got = run(&compile_ok(src), func, args, mode, calls, config);
        for (i, (a, b)) in reference.iter().zip(&got).enumerate() {
            assert_eq!(
                a, b,
                "{func}{args:?} call {i}: {mode:?} disagrees with the interpreter"
            );
        }
    }
    reference
}

fn unlimited(_: &mut VmConfig) {}

#[test]
fn the_jit_is_available_and_compiles() {
    // (Ahead-of-time code compiles everything up front, see `aot_mode`.)
    if !JitMode::available() || aot_mode() {
        eprintln!("JIT not available in this build; skipping");
        return;
    }
    let module = compile_ok(&program());
    run(&module, "math_mix", &[], JitMode::Eager, 1, &unlimited);
    assert!(
        module.jit_compiled_functions() >= 2,
        "{}",
        module.jit_compiled_functions()
    );
    let module = compile_ok(&program());
    run(&module, "math_mix", &[], JitMode::Off, 3, &unlimited);
    assert_eq!(module.jit_compiled_functions(), 0);
}

#[test]
fn auto_mode_compiles_only_where_machine_code_pays_off() {
    // (Ahead-of-time code compiles everything up front, see `aot_mode`.)
    if !JitMode::available() || aot_mode() {
        return;
    }
    // Arithmetic loops and the functions calling them are compiled ...
    let numeric = "fn sq(x: float) -> float { return x * x }
fn f(n: int) -> float { var s = 0.0
 for i in 0..n { s += sq(float(i)) * 0.5 - 1.0 }
 return s }";
    let module = compile_ok(numeric);
    run(
        &module,
        "f",
        &[Value::Int(10_000)],
        JitMode::Auto,
        3,
        &unlimited,
    );
    assert_eq!(module.jit_compiled_functions(), 2);
    // ... and so are loops over containers when machine code reads them
    // itself, and their callers (a native call beats an interpreted one
    // even with an argument copied through a helper). With every access a
    // helper call (the layout probe failed, or `SPARK_JIT_INLINE=0`) the
    // estimate for `g` is negative and both stay interpreted ...
    let heap = "fn g(xs: [int]) -> int { var s = 0
 for i in 0..xs.len() { s += xs[i]
 xs[i] = s }
 return s }
fn f(n: int) -> int { var xs: [int] = [1, 2, 3, 4, 5, 6, 7, 8]
 var t = 0
 for i in 0..n { t += g(xs) }
 return t }";
    let module = compile_ok(heap);
    run(
        &module,
        "f",
        &[Value::Int(40_000)],
        JitMode::Auto,
        3,
        &unlimited,
    );
    let expect = if JitMode::inline_containers() { 2 } else { 0 };
    assert_eq!(module.jit_compiled_functions(), expect);
    // ... and so are loops that allocate (lean helpers for new values
    // and `push`) ...
    let alloc = "struct Item { id: int, x: float }
fn f(n: int) -> int { var items: [Item] = []
 for i in 0..n { items.push(Item { id: i, x: float(i) * 0.5 }) }
 return items.len() }";
    let module = compile_ok(alloc);
    run(
        &module,
        "f",
        &[Value::Int(60_000)],
        JitMode::Auto,
        3,
        &unlimited,
    );
    assert_eq!(module.jit_compiled_functions(), 1);
    assert!(module.jit_stats().alloc_helpers >= 2);
    // ... while loops dominated by instructions machine code can only run
    // through the generic helper (strings) stay interpreted.
    let strings = "fn f(n: int) -> int { var s = \"\"
 for i in 0..n { s = s + str(i % 10) }
 return s.len() }";
    let module = compile_ok(strings);
    run(
        &module,
        "f",
        &[Value::Int(2_000)],
        JitMode::Auto,
        3,
        &unlimited,
    );
    assert_eq!(module.jit_compiled_functions(), 0);
    // ... unless every function is forced through the JIT.
    let module = compile_ok(heap);
    run(
        &module,
        "f",
        &[Value::Int(2_000)],
        JitMode::Eager,
        1,
        &unlimited,
    );
    assert_eq!(module.jit_compiled_functions(), 2);
    same(heap, "f", &[Value::Int(2_000)], 3, &unlimited);
}

/// Polls in a function that will never run as machine code are rare
/// (`TICKS_QUIET`), but a function that becomes current later is still
/// compiled by on-stack replacement within its single call.
#[test]
fn refused_functions_do_not_keep_other_loops_from_compiling() {
    // (Ahead-of-time code compiles everything up front, see `aot_mode`.)
    if aot_mode() {
        return;
    }
    let src = "fn grow(n: int) -> int { var s = \"\"
 for i in 0..n { s = s + str(i % 10) }
 return s.len() }
fn spin(n: int) -> int { var t = 0
 for i in 0..n { t = (t * 3 + i) % 1000003 }
 return t }
fn f(n: int) -> int { var k = 0
 for r in 0..n { k += grow(300) }
 return k + spin(200000) }";
    same(src, "f", &[Value::Int(40)], 1, &unlimited);
    if !JitMode::available() {
        return;
    }
    let module = compile_ok(src);
    run(
        &module,
        "f",
        &[Value::Int(40)],
        JitMode::Auto,
        1,
        &unlimited,
    );
    assert!(!module.jit_is_compiled("grow"), "{:?}", module.jit_stats());
    assert!(!module.jit_is_compiled("f"), "{:?}", module.jit_stats());
    assert!(module.jit_is_compiled("spin"), "{:?}", module.jit_stats());
    assert!(
        module.jit_stats().native_runs > 0,
        "{:?}",
        module.jit_stats()
    );
}

#[test]
fn ordinary_code_computes_the_same_in_every_mode() {
    let src = program();
    for func in [
        "math_mix",
        "heap_mix",
        "host_mix",
        "int_mix",
        "builtin_mix",
        "comps",
        "recursion",
        "globals_loop",
        "steps",
        "sends",
    ] {
        let out = same(&src, func, &[], 3, &unlimited);
        assert!(
            out[0].result.starts_with("ok: "),
            "{func}: {}",
            out[0].result
        );
    }
    for (a, b) in [
        (7, 3),
        (-7, 3),
        (7, -3),
        (0, 1),
        (i64::MAX, 2),
        (i64::MIN, 7),
        (3, 3),
    ] {
        same(&src, "ints", &[Value::Int(a), Value::Int(b)], 2, &unlimited);
    }
    for (x, y) in [
        (0.75, 0.5),
        (-1.5, 2.0),
        (1e300, 1e-300),
        (0.0, -0.0),
        (f64::NAN, 1.0),
    ] {
        same(
            &src,
            "floats",
            &[Value::Float(x), Value::Float(y)],
            2,
            &unlimited,
        );
    }
    for n in [0, 1, 99, 1000] {
        same(&src, "live_classes", &[Value::Int(n)], 2, &unlimited);
        same(&src, "shapes", &[Value::Int(n)], 2, &unlimited);
    }
}

#[test]
fn script_handles_are_the_same_in_every_mode() {
    let src = r#"
import "test.spark"
pub var hp = 3
signal hurt(by: entity, amount: int)
var seen: [test] = []
pub fn hit(n: int) -> int { return n * 2 }
fn on_hurt(by: entity, amount: int) { }
fn handles() -> int {
    var total = 0
    for i in 0..20 {
        let h = self.script(test)
        if h.valid() {
            h.hp += i
            total += h.hp + h.hit(i)
            seen.push(h)
        }
        hurt.emit(h.entity, i)
    }
    hurt.connect(on_hurt)
    return total + seen.len()
}
fn failing() -> int { return self.script(test).hit(1) + 1 }
"#;
    let out = same(src, "handles", &[], 3, &unlimited);
    assert!(out[0].result.starts_with("ok: Int("), "{}", out[0].result);
    assert!(
        out[0].log.iter().any(|l| l.contains("Emit")),
        "{:?}",
        out[0].log
    );
    // A host error inside native code reports the same as interpreted.
    let failing = |_: &mut VmConfig| {};
    let reference = {
        let module = compile_ok(src);
        let mut vm = Vm::new();
        let mut world = World::new();
        world.keys_down.push("fail".into());
        let mut inst = Instance::new(Rc::clone(&module), SELF);
        inst.init_globals(&mut vm, &mut world).unwrap();
        failing(vm.config_mut());
        inst.call(&mut vm, "failing", &[], &mut world)
            .unwrap_err()
            .to_string()
    };
    assert!(reference.contains("no such script"), "{reference}");
    for mode in [JitMode::Auto, JitMode::Eager] {
        let module = compile_ok(src);
        let mut vm = Vm::new();
        vm.config_mut().jit = mode;
        let mut world = World::new();
        world.keys_down.push("fail".into());
        let mut inst = Instance::new(Rc::clone(&module), SELF);
        inst.init_globals(&mut vm, &mut world).unwrap();
        for _ in 0..3 {
            let got = inst
                .call(&mut vm, "failing", &[], &mut world)
                .unwrap_err()
                .to_string();
            assert_eq!(got, reference, "{mode:?}");
        }
    }
}

#[test]
fn generics_are_the_same_in_every_mode() {
    // Generic functions and structs are instantiated per type before code
    // generation: every tier runs ordinary functions.
    let src = r#"
struct Stack<T> {
    items: [T]
    mut fn push(v: T) { this.items.push(v) }
    mut fn pop() -> T { return this.items.pop() }
    fn size() -> int { return this.items.len() }
}
struct Pair<A, B> { a: A, b: B }
fn max_of<T>(xs: [T]) -> T {
    var best = xs[0]
    for x in xs { if x > best { best = x } }
    return best
}
fn map<T, U>(xs: [T], f: fn(T) -> U) -> [U] {
    var out: [U] = []
    for x in xs { out.push(f(x)) }
    return out
}
fn fold<T, A>(xs: [T], init: A, f: fn(A, T) -> A) -> A {
    var acc = init
    for x in xs { acc = f(acc, x) }
    return acc
}
fn zip<A, B>(xs: [A], ys: [B]) -> [Pair<A, B>] {
    var out: [Pair<A, B>] = []
    for i in 0..math.min(xs.len(), ys.len()) { out.push(Pair<A, B> { a: xs[i], b: ys[i] }) }
    return out
}
fn generics() -> str {
    var xs: [int] = []
    for i in 0..60 { xs.push(i * 7 % 23) }
    var s = Stack<float> { items: [] }
    for x in xs { s.push(float(x) * 0.5) }
    var popped = 0.0
    for i in 0..10 { popped += s.pop() }
    let names = map(xs, fn(x) => f"n{x}")
    let total = fold(names, 0, fn(acc, n) => acc + n.len())
    let pairs = zip(xs, names)
    let last = pairs[pairs.len() - 1]
    return f"{max_of(xs)} {max_of([1.5, -2.0])} {popped} {s.size()} {total} {last.a} {last.b}"
}
fn empty() -> int { return max_of<int>([]) }
"#;
    let out = same(src, "generics", &[], 3, &unlimited);
    assert_eq!(
        out[0].result, r#"ok: Str("22 1.5 56.0 50 154 22 n22")"#,
        "{}",
        out[0].result
    );
    let out = same(src, "empty", &[], 2, &unlimited);
    assert!(out[0].result.contains("out of bounds"), "{}", out[0].result);
}

#[test]
fn callback_functions_are_the_same_in_every_mode() {
    // The array methods taking a function and a host's module functions
    // written in Spark are compiled into the script: every tier runs
    // them, and calls the callbacks, the same way.
    let src = r#"
struct Racer { name: str, time: int }
fn callbacks() -> str {
    var xs: [int] = []
    for i in 0..40 { xs.push(i * 7 % 23) }
    let evens = xs.filter(fn(x) => x % 2 == 0)
    let names = evens.map(fn(x) => f"n{x}")
    let total = xs.reduce(0, fn(acc, x) => acc + x)
    let at = xs.find(fn(x) => x > 20)
    var rs: [Racer] = []
    for i in 0..30 { rs.push(Racer { name: f"r{i}", time: i * 7 % 5 }) }
    rs.sort_by(fn(a, b) => a.time < b.time)
    let order = rs.map(fn(r) => r.name)
    world.log_each([1, 2], fn(x) => f"v{x}")
    let two = world.twice(3, fn(x) => x * 2)
    let three = world.twice(3, fn(x) => x + 1, fn(x) => x * 10)
    return f"{evens.len()} {names[0]} {total} {at} {xs.any(fn(x) => x == 22)} {xs.all(fn(x) => x < 23)} {xs.count(fn(x) => x > 10)} {order[0]} {order[1]} {order[29]} {two} {three}"
}
fn failing() -> [int] { return [1, 0].map(fn(x) => 10 / x) }
"#;
    let out = same(src, "callbacks", &[], 3, &unlimited);
    assert_eq!(
        out[0].result, r#"ok: Str("20 n0 446 3 true true 21 r0 r5 r27 12 50")"#,
        "{}",
        out[0].result
    );
    assert_eq!(out[0].log, ["v1", "v2"]);
    let out = same(src, "failing", &[], 2, &unlimited);
    assert!(
        out[0].result.contains("division by zero"),
        "{}",
        out[0].result
    );
}

#[test]
fn function_values_are_the_same_in_every_mode() {
    let src = r#"
struct Rule { name: str, score: fn(int) -> float }
var calls = 0
var unset: fn(int) -> int
fn square(x: int) -> int { calls += 1
 return x * x }
fn make_scale(k: float) -> fn(int) -> float { return fn(x) => float(x) * k }
fn fold(xs: [int], init: int, f: fn(int, int) -> int) -> int {
    var acc = init
    for x in xs { acc = f(acc, x) }
    return acc
}
fn values() -> str {
    var xs: [int] = []
    for i in 0..50 { xs.push(i * 7 % 13) }
    let base = 3
    let sum = fold(xs, 0, fn(a, b) => a + b + base)
    let maxed = fold(xs, -1, fn(a: int, b: int) -> int { if b > a { return b }
 return a })
    var rules: [Rule] = []
    for i in 0..4 { rules.push(Rule { name: f"r{i}", score: make_scale(float(i) + 0.5) }) }
    var total = 0.0
    for r in rules { for x in xs { total += r.score(x) } }
    var f: fn(int) -> int = square
    for i in 0..10 { let g = f
 f = fn(x: int) => g(x) + i }
    let v = vec3(1, 2, 3)
    let shift = fn(p: vec3) => p + v
    return f"{sum} {maxed} {total:.2} {f(3)} {calls} {shift(v)}"
}
fn bad() -> int { return unset(1) + 1 }
fn deep() -> int {
    var f = fn(x: int) => x
    for i in 0..60 { let g = f
 f = fn(x: int) => g(x) + 1 }
    return f(0)
}
"#;
    let out = same(src, "values", &[], 3, &unlimited);
    assert!(out[0].result.starts_with("ok: Str("), "{}", out[0].result);
    let out = same(src, "bad", &[], 2, &unlimited);
    assert!(
        out[0].result.contains("holds no function"),
        "{}",
        out[0].result
    );
    let out = same(src, "deep", &[], 2, &unlimited);
    assert!(
        out[0].result.contains("nest too deeply"),
        "{}",
        out[0].result
    );
}

#[test]
fn faults_are_the_same_in_every_mode() {
    let src = program();
    let cases: [(&str, Vec<Value>, &str); 7] = [
        (
            "nested_fail",
            vec![Value::Int(3)],
            "host function `world.fail` failed: boom",
        ),
        (
            "bad_host",
            vec![],
            "returned a value of type `str` but is declared to return `int`",
        ),
        (
            "out_of_bounds",
            vec![],
            "index 2 out of bounds for array of length 2",
        ),
        ("div_zero", vec![Value::Int(0)], "integer division by zero"),
        ("recurse", vec![Value::Int(0)], "stack overflow"),
        (
            "bad_shift",
            vec![Value::Int(64)],
            "shift count 64 out of range",
        ),
        // A side exit three native frames deep, after 7 good iterations.
        ("level1", vec![Value::Int(7)], "integer division by zero"),
    ];
    for (func, args, needle) in cases {
        let out = same(&src, func, &args, 2, &unlimited);
        assert!(out[0].result.contains(needle), "{func}: {}", out[0].result);
        assert!(
            out[0].result.contains("test.spark:"),
            "{func}: {}",
            out[0].result
        );
    }
    let out = same(&src, "level1", &[Value::Int(7)], 1, &unlimited);
    for frame in ["level3", "level2", "level1"] {
        assert!(out[0].result.contains(frame), "{}", out[0].result);
    }
}

#[test]
fn every_instruction_budget_ends_the_same_way() {
    let src = program();
    for func in [
        "math_mix",
        "int_mix",
        "comps",
        "recursion",
        "globals_loop",
        "host_mix",
    ] {
        let total = same(&src, func, &[], 1, &unlimited)[0].instructions;
        let step = (total / 400).max(1);
        let mut budget = 1;
        while budget <= total + 1 {
            let out = same(&src, func, &[], 1, &|c: &mut VmConfig| {
                c.instruction_budget = Some(budget)
            });
            if budget < total {
                assert!(
                    out[0].result.contains("instruction budget exceeded"),
                    "{func} with budget {budget}: {}",
                    out[0].result
                );
            }
            budget += if budget < 300 { 1 } else { step };
        }
    }
    let out = same(&src, "spin", &[], 1, &|c: &mut VmConfig| {
        c.instruction_budget = Some(1000)
    });
    assert!(out[0].result.contains("instruction budget exceeded"));
    assert_eq!(out[0].instructions, 1000);
}

#[test]
fn every_allocation_budget_ends_the_same_way() {
    let src = program();
    for func in ["heap_mix", "builtin_mix", "live_classes"] {
        for bytes in (0..6000).step_by(48) {
            let args: &[Value] = if func == "live_classes" {
                &[Value::Int(300)]
            } else {
                &[]
            };
            same(&src, func, args, 1, &|c: &mut VmConfig| {
                c.max_allocation_bytes = Some(bytes)
            });
        }
    }
    let out = same(&src, "grow", &[], 1, &|c: &mut VmConfig| {
        c.max_allocation_bytes = Some(200_000)
    });
    assert!(
        out[0].result.contains("memory limit exceeded"),
        "{}",
        out[0].result
    );
}

#[test]
fn limits_inside_native_code_are_the_same() {
    let src = "fn deep(n: int) -> int {\n    if n == 0 { return 0 }\n    let a = n * 2\n    let b = a + 1\n    return deep(n - 1) + b - a\n}";
    let out = same(src, "deep", &[Value::Int(1000)], 2, &unlimited);
    assert_eq!(out[0].result, "ok: Int(1000)");
    // Deeper than the native stack allows in one go: native frames hand
    // over to the interpreter and back.
    let out = same(
        src,
        "deep",
        &[Value::Int(20_000)],
        1,
        &|c: &mut VmConfig| c.max_call_depth = 50_000,
    );
    assert_eq!(out[0].result, "ok: Int(20000)");
    for depth in [1, 2, 3, 50, 100, 999] {
        let out = same(src, "deep", &[Value::Int(1000)], 1, &|c: &mut VmConfig| {
            c.max_call_depth = depth
        });
        assert!(
            out[0].result.contains("maximum call depth"),
            "{}",
            out[0].result
        );
    }
    for regs in [10, 64, 300, 4000] {
        let out = same(src, "deep", &[Value::Int(1000)], 1, &|c: &mut VmConfig| {
            c.max_registers = regs
        });
        assert!(
            out[0].result.contains("register stack exhausted"),
            "{}",
            out[0].result
        );
    }
}

#[test]
fn returns_release_heap_values_in_every_mode() {
    let src = "struct Box { items: [int] }
fn keep(a: [int]) -> int { let b = a
 let s = Box { items: b }
 return s.items.len() }
fn twice(a: [int]) -> int { return keep(a) + keep(a) }
fn outer(a: [int]) -> int {
    var n = 0
    for i in 0..500 { n += twice(a) }
    return n
}";
    for mode in MODES {
        let module = compile_ok(src);
        let arr = Value::array(vec![Value::Int(1), Value::Int(2)]);
        let Value::Array(rc) = &arr else {
            unreachable!()
        };
        let rc = Rc::clone(rc);
        let mut vm = Vm::new();
        vm.config_mut().jit = mode;
        let mut world = World::new();
        let mut inst = Instance::new(Rc::clone(&module), SELF);
        inst.init_globals(&mut vm, &mut world).unwrap();
        let out = inst.call(&mut vm, "outer", &[arr], &mut world).unwrap();
        assert_eq!(out, Value::Int(2000));
        assert_eq!(Rc::strong_count(&rc), 1, "{mode:?}");
    }
}

#[test]
fn instances_sharing_a_module_keep_their_own_globals() {
    let src = "var n = 0\nfn bump(k: int) -> int { for i in 0..k { n += 1 }\n return n }";
    for mode in MODES {
        let module = compile_ok(src);
        let mut vm = Vm::new();
        vm.config_mut().jit = mode;
        let mut world = World::new();
        let mut a = Instance::new(Rc::clone(&module), SELF);
        let mut b = Instance::new(Rc::clone(&module), OTHER);
        a.init_globals(&mut vm, &mut world).unwrap();
        b.init_globals(&mut vm, &mut world).unwrap();
        for round in 1..=5_i64 {
            assert_eq!(
                a.call(&mut vm, "bump", &[Value::Int(1000)], &mut world)
                    .unwrap(),
                Value::Int(1000 * round)
            );
            assert_eq!(
                b.call(&mut vm, "bump", &[Value::Int(10)], &mut world)
                    .unwrap(),
                Value::Int(10 * round)
            );
        }
    }
}

#[test]
fn many_modules_compile_and_release_their_code() {
    // Each module owns its code memory; dropping it frees the memory.
    for i in 0..300 {
        let src = format!(
            "fn f(n: int) -> int {{ var s = {i}\n for k in 0..n {{ s += k * {i} % 7 }}\n return s }}"
        );
        let module = compile_ok(&src);
        let out = run(
            &module,
            "f",
            &[Value::Int(100)],
            JitMode::Eager,
            1,
            &unlimited,
        );
        let expected: i64 = i64::from(i) + (0..100).map(|k| k * i64::from(i) % 7).sum::<i64>();
        assert_eq!(out[0].result, format!("ok: Int({expected})"));
    }
}

#[test]
fn host_panics_propagate_through_native_code() {
    use spark::{HostRegistry, Type};
    let mut reg: HostRegistry<u32> = HostRegistry::new();
    reg.function("t", "boom", &[Type::Int], Type::Int, |calls, a| {
        *calls += 1;
        if a[0].as_int() == Some(500) {
            panic!("host panic");
        }
        Ok(a[0].clone())
    })
    .unwrap();
    let src = "fn f() -> int { var s = 0\n for i in 0..1000 { s += t.boom(i) }\n return s }";
    for mode in MODES {
        let module = Rc::new(spark::compile(src, "p.spk", &reg).unwrap());
        let mut vm = Vm::new();
        vm.config_mut().jit = mode;
        let mut calls = 0u32;
        let mut inst = Instance::new(Rc::clone(&module), 1);
        inst.init_globals(&mut vm, &mut calls).unwrap();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            inst.call(&mut vm, "f", &[], &mut calls)
        }));
        assert!(r.is_err(), "{mode:?}");
        assert_eq!(calls, 501, "{mode:?}");
    }
}

// ---- Randomized differential testing ----

/// A small deterministic generator (xorshift).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len() as u64) as usize]
    }
}

fn int_expr(r: &mut Rng, depth: u32) -> String {
    let leaf = [
        "a",
        "b",
        "i",
        "k",
        "1",
        "3",
        "-2",
        "7",
        "acc",
        "xs[k % 4]",
        "len(xs)",
    ];
    if depth == 0 || r.below(3) == 0 {
        return r.pick(&leaf).replace("len(xs)", "xs.len()");
    }
    let x = int_expr(r, depth - 1);
    let y = int_expr(r, depth - 1);
    match r.below(12) {
        0 => format!("({x} + {y})"),
        1 => format!("({x} - {y})"),
        2 => format!("({x} * {y})"),
        3 => format!("({x} / {y})"),
        4 => format!("({x} % {y})"),
        5 => format!("({x} & {y})"),
        6 => format!("({x} ^ {y})"),
        7 => format!("({x} << ({y} & 7))"),
        8 => format!("math.min({x}, {y})"),
        9 => format!("int({})", float_expr(r, depth - 1)),
        10 => format!("helper({x}, {y})"),
        _ => format!("math.abs({x})"),
    }
}

fn float_expr(r: &mut Rng, depth: u32) -> String {
    let leaf = [
        "f",
        "g",
        "0.5",
        "1.25",
        "-3.0",
        "float(i)",
        "v.x",
        "v.y",
        "fs[i % 3]",
    ];
    if depth == 0 || r.below(3) == 0 {
        return r.pick(&leaf).to_string();
    }
    let x = float_expr(r, depth - 1);
    let y = float_expr(r, depth - 1);
    match r.below(9) {
        0 => format!("({x} + {y})"),
        1 => format!("({x} - {y})"),
        2 => format!("({x} * {y})"),
        3 => format!("({x} / {y})"),
        4 => format!("({x} % {y})"),
        5 => format!("math.sqrt(math.abs({x}))"),
        6 => format!("math.max({x}, {y})"),
        7 => format!("vec2({x}, {y}).length()"),
        _ => format!("float({})", int_expr(r, depth - 1)),
    }
}

fn statement(r: &mut Rng, depth: u32) -> String {
    match r.below(10) {
        0 | 1 => format!("acc = {}", int_expr(r, 3)),
        2 => format!("f = {}", float_expr(r, 3)),
        3 => format!("v = v + vec2({}, 0.5)", float_expr(r, 2)),
        4 => format!("xs[{} & 3] = {}", int_expr(r, 2), int_expr(r, 2)),
        5 => format!("fs[i % 3] = {}", float_expr(r, 2)),
        6 => format!(
            "if {} < {} {{ {} }} else {{ {} }}",
            int_expr(r, 2),
            int_expr(r, 2),
            statement(r, depth.saturating_sub(1)),
            statement(r, depth.saturating_sub(1))
        ),
        7 if depth > 0 => format!(
            "for k in 0..{} {{ {} }}",
            r.below(5),
            statement(r, depth - 1)
        ),
        8 => format!("s = s + str({} % 10)", int_expr(r, 1)),
        _ => format!("g = g * 0.5 + {}", float_expr(r, 2)),
    }
}

fn random_program(seed: u64) -> String {
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut body = String::new();
    for _ in 0..(3 + r.below(6)) {
        body.push_str("        ");
        body.push_str(&statement(&mut r, 2));
        body.push('\n');
    }
    format!(
        "var g = 0.25
var fs: [float] = [1.0, 2.0, 3.0]
fn helper(x: int, y: int) -> int {{ if x > y {{ return x - y }} return y % 5 }}
fn run(a: int, b: int, n: int) -> str {{
    var acc = 0
    var f = 0.5
    var k = 1
    var v = vec2(1.0, 2.0)
    var xs: [int] = [1, 2, 3, 4]
    var s = \"\"
    for i in 0..n {{
{body}        if s.len() > 40 {{ s = \"\" }}
    }}
    return f\"{{acc}} {{f}} {{v}} {{xs}} {{s}} {{g}} {{fs}}\"
}}"
    )
}

#[test]
fn random_programs_agree_in_every_mode() {
    let seeds = std::env::var("SPARK_JIT_FUZZ_SEEDS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(150);
    let mut compiled = 0;
    for seed in 0..seeds {
        let src = random_program(seed);
        let (reg, _) = registry();
        if let Err(d) = spark::compile(&src, "test.spark", &reg) {
            if seed < 3 {
                eprintln!("seed {seed} rejected: {d:?}\n{src}");
            }
            continue;
        }
        compiled += 1;
        for (a, b, n) in [(3, 5, 40), (-7, 2, 300)] {
            let args = [Value::Int(a), Value::Int(b), Value::Int(n)];
            same(&src, "run", &args, 2, &unlimited);
            same(&src, "run", &args, 1, &|c: &mut VmConfig| {
                c.instruction_budget = Some(1 + seed * 37 % 3000)
            });
        }
    }
    assert!(
        compiled * 10 >= seeds * 9,
        "only {compiled} of {seeds} random programs compiled"
    );
}

/// Statements over heap values for [`random_heap_program`]: maps,
/// allocation, `push`/`pop`, moves of strings, arrays and structs
/// (aliasing included), enum values, and calls between Spark functions.
fn heap_statement(r: &mut Rng, depth: u32) -> String {
    match r.below(16) {
        0 => format!("m[{} & 15] = {}", int_expr(r, 2), int_expr(r, 2)),
        1 => format!("acc = acc + m.get({} & 15, -1)", int_expr(r, 2)),
        2 => format!("if m.has({} & 15) {{ acc += 1 }}", int_expr(r, 1)),
        3 => format!("if m.remove({} & 15) {{ acc += 2 }}", int_expr(r, 1)),
        4 if depth > 0 => format!(
            "for kk, vv in m {{ acc = (acc + kk * vv) % 100003\n {} }}",
            heap_statement(r, depth - 1)
        ),
        5 => format!("ws.push(str({} % 10))", int_expr(r, 1)),
        6 => "if ws.len() > 0 { t = ws.pop() }".to_string(),
        7 => "u = t\n t = u + \"x\"".to_string(),
        8 => format!("ys = xs\n ys[{} & 3] = acc", int_expr(r, 1)),
        9 => format!("items.push(It {{ a: {}, s: t }})", int_expr(r, 1)),
        10 => "if items.len() > 0 { let q = items[items.len() - 1]\n acc += q.a + q.s.len()\n last = q }"
            .to_string(),
        11 => format!(
            "if {} > 0 {{ sh = Sh.C(f) }} else {{ sh = Sh.N(t, k) }}",
            int_expr(r, 1)
        ),
        12 => "match sh {\n Dot => acc += 1\n C(x) => f = f + x\n N(w, j) => acc += w.len() + j\n }"
            .to_string(),
        13 => format!("acc = bump(acc % 1000, {})", int_expr(r, 1)),
        14 => format!("acc = acc + leaf({})", int_expr(r, 1)),
        15 if depth > 0 => format!(
            "if {} < {} {{ {} }} else {{ {} }}",
            int_expr(r, 1),
            int_expr(r, 1),
            heap_statement(r, depth - 1),
            heap_statement(r, depth - 1)
        ),
        _ => format!("acc = {}", int_expr(r, 2)),
    }
}

/// A random program over heap values (see [`heap_statement`]).
fn random_heap_program(seed: u64) -> String {
    let mut r = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1);
    let mut body = String::new();
    for _ in 0..(3 + r.below(6)) {
        body.push_str("        ");
        body.push_str(&heap_statement(&mut r, 2));
        body.push('\n');
    }
    format!(
        "var g = 0.25
var fs: [float] = [1.0, 2.0, 3.0]
struct It {{
    a: int
    s: str
}}
enum Sh {{
    Dot
    C(float)
    N(str, int)
}}
fn helper(x: int, y: int) -> int {{ if x > y {{ return x - y }} return y % 5 }}
fn leaf(x: int) -> int {{ return (x * 3) & 255 }}
fn bump(x: int, y: int) -> int {{
    var t = x
    for j in 0..(y & 7) {{ t = (t * 5 + j) % 10007 }}
    return t
}}
fn run(a: int, b: int, n: int) -> str {{
    var acc = 0
    var f = 0.5
    var k = 1
    var v = vec2(1.0, 2.0)
    var xs: [int] = [1, 2, 3, 4]
    var ys: [int] = []
    var s = \"\"
    var t = \"t\"
    var u = \"\"
    var m: {{int: int}} = {{}}
    var ws: [str] = []
    var items: [It] = []
    var last = It {{ a: 0, s: \"\" }}
    var sh = Sh.Dot
    for i in 0..n {{
{body}        if ws.len() > 20 {{ ws = [] }}
        if items.len() > 20 {{ items = [] }}
        if t.len() > 30 {{ t = \"t\" }}
    }}
    return f\"{{acc}} {{f}} {{xs}} {{ys}} {{t}} {{u}} {{m.len()}} {{ws}} {{items.len()}} {{last.a}} {{last.s}}\"
}}"
    )
}

/// [`random_programs_agree_in_every_mode`] over heap values: maps,
/// allocation, `push`/`pop`, moves and calls, with instruction and
/// allocation budgets. `SPARK_JIT_FUZZ_SEEDS` sets the number of seeds.
#[test]
fn random_heap_programs_agree_in_every_mode() {
    let seeds = std::env::var("SPARK_JIT_FUZZ_SEEDS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(100);
    let mut compiled = 0;
    for seed in 0..seeds {
        let src = random_heap_program(seed);
        let (reg, _) = registry();
        if let Err(d) = spark::compile(&src, "test.spark", &reg) {
            if seed < 3 {
                eprintln!("seed {seed} rejected: {d:?}\n{src}");
            }
            continue;
        }
        compiled += 1;
        for (a, b, n) in [(3, 5, 40), (-7, 2, 200)] {
            let args = [Value::Int(a), Value::Int(b), Value::Int(n)];
            same(&src, "run", &args, 2, &unlimited);
            same(&src, "run", &args, 1, &|c: &mut VmConfig| {
                c.instruction_budget = Some(1 + seed * 37 % 3000)
            });
            same(&src, "run", &args, 1, &|c: &mut VmConfig| {
                c.max_allocation_bytes = Some(200 + seed * 53 % 4000)
            });
        }
    }
    assert!(
        compiled * 10 >= seeds * 9,
        "only {compiled} of {seeds} random heap programs compiled"
    );
}

/// Facts survive inline field stores, including their slow paths: after
/// `ps[i].x = ..` the next accesses to `ps[i]` reuse the array and
/// element guards, whether the store ran in place or through its helper
/// (copy on write of a shared element or register struct, then the facts
/// proven again in the slow path), and results match the interpreter.
#[test]
fn facts_survive_field_stores_and_their_slow_paths() {
    if !JitMode::available() {
        return;
    }
    let src = "struct P {
    x: float
    y: float
    z: float
}
fn g(ps: [P], i: int) -> float {
    ps[i].x = 1.0 + float(i)
    ps[i].y = ps[i].x + 2.0
    ps[i].z = ps[i].y * 3.0
    return ps[i].x + ps[i].y + ps[i].z
}
fn r(p: P, d: float) -> P {
    var q = p
    q.x = q.x + d
    q.y = q.x + 1.0
    q.z = q.y + q.x
    return q
}
fn main(shared: bool) -> float {
    var ps: [P] = [P { x: 0.0, y: 0.0, z: 0.0 }, P { x: 0.5, y: 0.0, z: 0.0 }]
    var keep = ps[1]
    var s = 0.0
    for k in 0..60 {
        s += g(ps, k % 2)
        if shared { keep = ps[1] }
        let q = r(ps[0], float(k))
        s += q.x + q.y + q.z + ps[0].x + keep.y
    }
    return s + keep.x
}";
    for shared in [false, true] {
        same(src, "main", &[Value::Bool(shared)], 2, &unlimited);
        let module = compile_ok(src);
        let out = run(
            &module,
            "main",
            &[Value::Bool(shared)],
            JitMode::Eager,
            2,
            &unlimited,
        );
        assert!(out[0].result.starts_with("ok: "), "{}", out[0].result);
        let st = module.jit_stats();
        for f in ["g", "r", "main"] {
            assert!(module.jit_is_compiled(f), "{f}: {st:?}");
        }
        if JitMode::inline_containers() {
            // `g`: the array and element guards of the second and third
            // store and of the reads after them; `r`: the struct guards
            // after the first store (a copy on write every call). Without
            // the element facts proven again after a slow path: 17.
            assert!(st.fact_hits >= 20 || aot_mode(), "{st:?}");
            assert_eq!(st.side_exits, 0, "{st:?}");
        }
    }
}

// ---- Compile budgets and tiering robustness ----

/// `n` int locals updated by `m` lines that each divide (a guard) while
/// all locals stay live: the shape that made code size grow with guards ×
/// live registers.
fn guard_heavy(n: usize, m: usize, containers: bool) -> String {
    let mut out = vec!["var gs: [int] = [1, 2, 3, 4]".to_string()];
    out.push("fn big(d: int) -> int {".to_string());
    out.push("    var xs: [int] = [3, 1, 4, 1, 5]".to_string());
    for i in 0..n {
        out.push(format!("    var a{i} = d + {i}"));
    }
    for j in 0..m {
        let (x, y, z) = (j % n, (j * 7 + 1) % n, (j * 13 + 2) % n);
        if containers {
            out.push(format!("    a{x} = xs[a{y} & 3] + gs[a{z} & 3]"));
            out.push(format!("    xs[{}] = a{x}", j % 5));
        } else {
            out.push(format!("    a{x} = a{y} / (a{z} + 1)"));
        }
    }
    out.push("    var s = 0".to_string());
    for i in 0..n {
        out.push(format!("    s += a{i}"));
    }
    out.push("    return s\n}".to_string());
    out.push(
        "fn main() -> int {\n    var t = 0\n    for i in 0..3 { t += big(i + 1) }\n    return t\n}"
            .to_string(),
    );
    out.join("\n")
}

#[test]
fn code_size_stays_linear_and_bounded() {
    // (Ahead-of-time code compiles everything up front, see `aot_mode`.)
    if !JitMode::available() || aot_mode() {
        return;
    }
    let size = |src: &str| {
        let module = compile_ok(src);
        let out = run(&module, "main", &[], JitMode::Eager, 1, &unlimited);
        assert!(out[0].result.starts_with("ok: "), "{}", out[0].result);
        (module.jit_compiled_functions(), module.jit_code_size())
    };
    for containers in [false, true] {
        // Code per guarded line does not depend on how many registers are
        // live: with 10x the locals, `m` more lines cost well under 2x the
        // code. (Three functions: `big`, `main` and the globals'
        // initializer.)
        let m = if containers { 10 } else { 40 };
        let slope = |n: usize| {
            let (n1, (b1, ir1)) = size(&guard_heavy(n, m, containers));
            let (n2, (b2, ir2)) = size(&guard_heavy(n, 2 * m, containers));
            assert_eq!((n1, n2), (3, 3), "containers: {containers}");
            (b2 - b1, ir2 - ir1)
        };
        let (b_small, ir_small) = slope(12);
        let (b_big, ir_big) = slope(120);
        assert!(
            b_big < 2 * b_small && ir_big < 2 * ir_small,
            "containers: {containers}: per {m} lines: {b_small} -> {b_big} bytes, {ir_small} -> {ir_big} IR"
        );
        // Past the per-function budget, the function stays interpreted
        // and costs (almost) nothing.
        let (n, (bytes, ir)) = size(&guard_heavy(400, 3000, containers));
        assert_eq!(n, 2, "containers: {containers}");
        assert!(bytes < 20_000 && ir < 2_000, "{bytes} bytes, {ir} IR");
        same(&guard_heavy(30, 60, containers), "main", &[], 1, &unlimited);
    }
}

/// A function of `n` straight-line lines of one `shape`, each with a
/// guard (or a helper call, or a fuel check point) while long dependence
/// chains stay live and dirty: the shapes whose code (and compile time)
/// used to grow quadratically, each side exit recomputing the chains.
fn guard_lines(shape: &str, n: usize) -> String {
    let mut out = vec![
        "struct P {\n    x: float\n    y: float\n}".to_string(),
        "fn f(k: int, d: int) -> int {".to_string(),
        "    var acc = 0\n    var acc2 = 1\n    var fa = 0.5\n    var w = 0".to_string(),
        "    var xs: [int] = [3, 1, 4, 1]\n    var p = P { x: 1.5, y: 2.5 }".to_string(),
        "    var m: {int: int} = {1: 2}\n    var ys: [int] = []\n    var sv = \"s\"".to_string(),
        "    var t = 0\n    while t < k {".to_string(),
    ];
    for i in 0..n {
        let line = match shape {
            // A shift guard per line; `acc2` and `fa` are chains with no
            // guard of their own.
            "arith" => format!(
                "        acc += {i} << d\n        acc2 = acc2 * 3 + d\n        fa = fa * 0.5 + 1.0"
            ),
            "field" => format!("        fa += p.x * {i}.0 + p.y\n        acc2 = acc2 * 3 + d"),
            "element" => format!("        acc += xs[(d + {i}) & 3]\n        acc2 = acc2 * 3 + d"),
            "helper" => format!("        acc2 = acc2 * 3 + d\n        w += str({i} + d).len()"),
            // Lean helpers: maps, allocation and `push`/`pop`, moves.
            "map" => format!(
                "        acc += m.get((d + {i}) & 7, 0)\n        m[{i} & 7] = acc2 & 255\n        acc2 = acc2 * 3 + d"
            ),
            "alloc" => format!(
                "        ys.push({i} + d)\n        acc += ys.pop()\n        let q{i} = P {{ x: fa, y: {i}.0 }}\n        fa += q{i}.y\n        acc2 = acc2 * 3 + d"
            ),
            "move" => {
                format!("        let s{i} = sv\n        sv = s{i}\n        acc2 = acc2 * 3 + d")
            }
            // A loop (fuel check point at its header) per line.
            "fuel" => {
                format!("        acc2 = acc2 * 3 + d\n        for q in 0..2 {{ acc += q + {i} }}")
            }
            _ => unreachable!("{shape}"),
        };
        out.push(line);
    }
    out.push("        t += 1\n    }".to_string());
    out.push("    return acc + acc2 + w + int(fa)\n}".to_string());
    out.push(
        "fn main() -> int {\n    var s = 0\n    for q in 0..3 { s += f(2, 3) }\n    return s\n}"
            .to_string(),
    );
    out.join("\n")
}

#[test]
fn guarded_lines_cost_linear_code() {
    if !JitMode::available() {
        return;
    }
    let size = |shape: &str, n: usize| {
        let module = compile_ok(&guard_lines(shape, n));
        let out = run(&module, "main", &[], JitMode::Eager, 1, &unlimited);
        assert!(out[0].result.starts_with("ok: "), "{}", out[0].result);
        assert!(
            module.jit_is_compiled("f"),
            "{shape} {n}: {:?}",
            module.jit_stats()
        );
        let st = module.jit_stats();
        (module.jit_code_size(), st.analysis_work, st.versioned_loops)
    };
    for shape in [
        "arith", "field", "element", "helper", "fuel", "map", "alloc", "move",
    ] {
        // (Lines with a helper call or a loop take more IR: fewer, to stay
        // within the per-function limit; so do container accesses without
        // inline container code.)
        let inline = JitMode::inline_containers();
        let n = match shape {
            "helper" | "map" | "move" => 20,
            "alloc" => 10,
            "fuel" => 15,
            "field" | "element" if !inline => 10,
            _ => 40,
        };
        let ((b1, ir1), w1, v1) = size(shape, n);
        let ((b2, ir2), w2, v2) = size(shape, 2 * n);
        let ((b4, ir4), w4, v4) = size(shape, 4 * n);
        // So does the analysis' work.
        assert!(
            w4 - w2 <= (w2 - w1) * 5 / 2 + 4096,
            "{shape}: analysis work {w1} -> {w2} -> {w4}"
        );
        // The IR per added line does not grow with the lines before it
        // (with the same number of loops compiled twice, see below).
        assert!(
            v1 != v2 || v2 != v4 || ir4.saturating_sub(ir2) <= (ir2 - ir1) * 5 / 2 + 64,
            "{shape}: {ir1} -> {ir2} -> {ir4} IR"
        );
        // Distinct struct locals (`let q{i} = P { .. }`) make Cranelift's
        // optimized output grow faster than the IR (unoptimized code stays
        // linear); the code cap (40 bytes per IR instruction plus 16 KiB,
        // then unoptimized code generation) is all that bounds it.
        if shape == "alloc" {
            for (b, ir) in [(b1, ir1), (b2, ir2), (b4, ir4)] {
                assert!(b <= 40 * ir + (16 << 10), "{shape}: {b} bytes for {ir} IR");
            }
            same(&guard_lines(shape, 20), "main", &[], 1, &unlimited);
            continue;
        }
        // Machine code per IR instruction stays in the optimized range.
        for (b, ir) in [(b1, ir1), (b2, ir2), (b4, ir4)] {
            assert!(
                b <= 24 * ir,
                "{shape}: {b} bytes for {ir} IR instructions ({b1} -> {b2} -> {b4} bytes, {ir1} -> {ir2} -> {ir4} IR)"
            );
        }
        // Code per added line does not grow with the lines before it:
        // `2n` more lines cost about twice what `n` more did (quadratic
        // growth would make it four times).
        let what = format!(
            "{shape}: {b1} -> {b2} -> {b4} bytes ({ir1} -> {ir2} -> {ir4} IR, \
             {v1} -> {v2} -> {v4} versioned loops)"
        );
        // A loop compiled in two copies doubles its code once, within
        // per-loop and per-function bounds, so the number of versioned
        // loops changes with the size. With the same number, `2n` more
        // lines cost about twice what `n` more did (quadratic growth
        // would make it four times); otherwise four times the lines cost
        // at most six times as much (quadratic: sixteen, or eight after a
        // doubling).
        if v1 == v2 && v2 == v4 {
            let (d1, d2) = (b2 - b1, b4 - b2);
            assert!(d2 <= d1 * 5 / 2 + 2048, "{what}");
        } else {
            assert!(b4 <= b1 * 6 + 2048 && b4 <= b2 * 3 + 2048, "{what}");
        }
        same(&guard_lines(shape, 20), "main", &[], 1, &unlimited);
    }
}

/// `vars` locals updated inside `depth` nested `while` loops: many
/// registers live across many loop headers (entry points), the shape whose
/// refusal used to cost a second and a gigabyte (entry stubs, SSA maps).
fn nested_wide(vars: usize, depth: usize, calls: usize) -> String {
    let mut f = vec!["fn f0(n: int) -> int {".to_string()];
    for i in 0..vars {
        f.push(format!("var v{i} = {i}"));
    }
    for d in 0..depth {
        f.push(format!("var i{d} = 0\nwhile i{d} < n {{\ni{d} += 1"));
    }
    for i in 0..vars {
        f.push(format!("v{i} += v{}", (i * 7 + 1) % vars));
    }
    f.push("}".repeat(depth));
    let sum: Vec<String> = (0..vars)
        .step_by((vars / 50).max(1))
        .map(|i| format!("v{i}"))
        .collect();
    f.push(format!("return {}\n}}", sum.join(" + ")));
    f.push(format!(
        "fn main() -> int {{\nvar s = 0\nfor k in 0..{calls} {{ s += f0(1) }}\nreturn s\n}}"
    ));
    f.join("\n")
}

/// `analysis::FN_WORK` and `translate::MAX_IR` (not public).
const FN_WORK: u64 = 2_000_000;
const MAX_IR: usize = 8_000;

#[test]
fn refusing_large_functions_costs_bounded_work() {
    if !JitMode::available() {
        return;
    }
    // (locals, loop depth): refused by the analysis' estimates before any
    // expensive work, or by a translation limit; or compiled.
    for (vars, depth) in [
        (1200, 125),
        (500, 1),
        (60, 20),
        (1000, 3),
        (250, 60),
        (60, 8),
    ] {
        let src = nested_wide(vars, depth, 450);
        let want = run(&compile_ok(&src), "main", &[], JitMode::Off, 1, &unlimited);
        for mode in [JitMode::Auto, JitMode::Eager] {
            let module = compile_ok(&src);
            let got = run(&module, "main", &[], mode, 1, &unlimited);
            assert_eq!(want, got, "({vars}, {depth}) {mode:?}");
            let st = module.jit_stats();
            let attempts = (st.compiled + st.refused + st.deferred) as u64;
            assert!(
                st.analysis_work <= attempts * FN_WORK,
                "({vars}, {depth}) {mode:?}: {st:?}"
            );
            // Refused builds stop just past the IR limit.
            assert!(
                st.ir_instructions <= (st.compiled + st.refused) * (MAX_IR + 500),
                "({vars}, {depth}) {mode:?}: {st:?}"
            );
            if vars * depth >= 100_000 {
                // Refused from the estimates: a small fraction of a
                // function's analysis budget, and no IR at all for it.
                assert!(!module.jit_is_compiled("f0"), "{st:?}");
                assert!(st.analysis_work < FN_WORK / 4, "({vars}, {depth}): {st:?}");
            }
            // A refusal is final: once every function was decided (after
            // a second run in `Auto`), running again costs no compile work.
            run(&module, "main", &[], mode, 1, &unlimited);
            let st = module.jit_stats();
            run(&module, "main", &[], mode, 1, &unlimited);
            let again = module.jit_stats();
            assert_eq!(
                (again.analysis_work, again.ir_instructions, again.refused),
                (st.analysis_work, st.ir_instructions, st.refused),
                "({vars}, {depth}) {mode:?}"
            );
        }
    }
}

#[test]
fn many_hot_functions_are_analysed_once() {
    // (Ahead-of-time code compiles everything up front, see `aot_mode`.)
    if !JitMode::available() || aot_mode() {
        return;
    }
    // 600 hot functions, half of them too wide to compile cheaply.
    let mut src = String::new();
    for i in 0..600 {
        let wide = i % 2 == 0;
        src.push_str(&format!(
            "fn f{i}(n: int) -> int {{\nvar a = n\nvar b = {i}\n"
        ));
        if wide {
            for k in 0..400 {
                src.push_str(&format!("var w{k} = a + {k}\n"));
            }
        }
        src.push_str("for k in 0..n {\n");
        for k in 0..6 {
            src.push_str(&format!("a = (a * 3 + b + {k}) % 10007\n"));
            if wide {
                for w in (k * 60)..(k * 60 + 60) {
                    src.push_str(&format!("w{w} += a\n"));
                }
            }
        }
        src.push_str("b = b ^ a\n}\nreturn a + b\n}\n");
    }
    src.push_str("fn main(n: int) -> int {\nvar s = 0\nfor r in 0..n {\n");
    for i in 0..600 {
        src.push_str(&format!("s += f{i}(4)\n"));
    }
    src.push_str("}\nreturn s\n}\n");
    let module = compile_ok(&src);
    let want = run(
        &compile_ok(&src),
        "main",
        &[Value::Int(3)],
        JitMode::Off,
        1,
        &unlimited,
    );
    let got = run(
        &module,
        "main",
        &[Value::Int(3)],
        JitMode::Eager,
        1,
        &unlimited,
    );
    assert_eq!(want, got);
    let st = module.jit_stats();
    assert_eq!(st.compiled + st.refused, 601, "{st:?}");
    assert!(st.refused >= 300, "{st:?}");
    assert!(st.analysis_work <= 601 * FN_WORK, "{st:?}");
    run(
        &module,
        "main",
        &[Value::Int(3)],
        JitMode::Eager,
        1,
        &unlimited,
    );
    assert_eq!(module.jit_stats().analysis_work, st.analysis_work);
}

#[test]
fn native_calls_compile_only_hot_callees() {
    if !JitMode::available() {
        return;
    }
    // `small` is hot and native; it calls `rare` once. `rare` must not be
    // compiled on that native call (it is cold).
    let src = "fn rare(d: int) -> int {
    var s = 0
    for i in 0..d { s += i * 3 % 7 }
    return s
}
fn small(i: int) -> int {
    if i == 500 { return rare(9) }
    return i * 2 + 1
}
fn main() -> int {
    var t = 0
    for i in 0..100001 { t += small(i) }
    return t
}";
    let module = compile_ok(src);
    let out = run(&module, "main", &[], JitMode::Auto, 1, &unlimited);
    assert!(out[0].result.starts_with("ok: "), "{}", out[0].result);
    if !aot_mode() {
        assert_eq!(module.jit_compiled_functions(), 2);
    }
    same(src, "main", &[], 2, &unlimited);
}

#[test]
fn deep_recursion_and_rare_exits_do_not_abandon_functions() {
    if !JitMode::available() {
        return;
    }
    // Every call recurses past the native stack allowance several times
    // (soft exits, well over the side-exit limit in total): the function
    // stays compiled however often that happens.
    let mut locals = String::new();
    let mut sum = String::from("a");
    for i in 0..40 {
        locals.push_str(&format!("    let v{i} = a + {i}.25\n"));
        sum.push_str(&format!(" + v{i}"));
    }
    let src = format!(
        "fn deep(n: int, a: float) -> float {{
    if n == 0 {{ return a }}
{locals}    return deep(n - 1, ({sum}) * 0.0001)
}}
fn main() -> float {{
    var t = 0.0
    for i in 0..100 {{ t += deep(4000, float(i)) }}
    return t
}}"
    );
    let module = compile_ok(&src);
    let cfg = |c: &mut VmConfig| {
        c.max_call_depth = 10_000;
        c.instruction_budget = Some(1 << 30);
    };
    let out = run(&module, "main", &[], JitMode::Auto, 1, &cfg);
    assert!(out[0].result.starts_with("ok: "), "{}", out[0].result);
    // `deep` (`main` runs once and its loop is short: not hot).
    if !aot_mode() {
        assert_eq!(module.jit_compiled_functions(), 1);
    }
    same(&src, "main", &[], 1, &cfg);
    // A native function calling a function that cannot be compiled (too
    // large): the interpreter runs the callee nested, without leaving
    // machine code, so the caller stays compiled however often it calls
    // it, and nothing side-exits at those calls.
    let callers = |every: usize| {
        format!(
            "{}
fn f(i: int) -> int {{
    var s = 0
    for k in 0..20 {{ s += k * i % 7 }}
    if i % {every} == 0 {{ return s + big(1) }}
    return s
}}
fn run(n: int) -> int {{
    var t = 0
    for i in 1..n {{ t = (t + f(i)) % 1000003 }}
    return t
}}",
            guard_heavy(400, 3000, false).replace("fn main()", "fn unused()")
        )
    };
    let cfg = |c: &mut VmConfig| c.instruction_budget = Some(1 << 32);
    for every in [2000, 1] {
        let src = callers(every);
        let module = compile_ok(&src);
        let out = run(
            &module,
            "run",
            &[Value::Int(20_000)],
            JitMode::Eager,
            1,
            &cfg,
        );
        assert!(out[0].result.starts_with("ok: "), "{}", out[0].result);
        // `run`, `f` and the globals' initializer.
        if !aot_mode() {
            assert_eq!(module.jit_compiled_functions(), 3, "every {every}");
        }
        let st = module.jit_stats();
        assert_eq!(st.call_exits, 0, "every {every}: {st:?}");
        assert_eq!(st.abandoned, 0, "every {every}: {st:?}");
        assert!(st.side_exits <= 2, "every {every}: {st:?}");
        // (The JIT also counts the nested run that compiles `f`.)
        let calls = (20_000 / every) as u64 - u64::from(aot_mode());
        assert_eq!(st.interpreted_calls, calls, "{st:?}");
        same(&src, "run", &[Value::Int(20_000)], 1, &cfg);
    }
}

// ---- Maps ----

const MAPS: &str = r#"
var gm: {int: int} = {1: 10, 2: 20}
fn ints(n: int) -> str {
    var m: {int: int} = {}
    var acc = 0
    for i in 0..n {
        m[(i * 37) % 101] = i
        acc += m.get((i * 13) % 101, -1)
        if m.has(i % 50) { acc += 1 }
        if i % 7 == 0 {
            if m.remove((i * 3) % 101) { acc += 100 }
        }
    }
    for k, v in m {
        acc += k * v
        if k % 5 == 0 { m.remove(k + 1) }
        if k % 11 == 0 { m[k + 1000] = 1 }
    }
    return f"{acc} {m.len()}"
}
fn strs(n: int) -> str {
    var m: {str: int} = {}
    for i in 0..n { m["k" + str(i % 17)] = i }
    var acc = 0
    for k, v in m { acc += v + k.len() }
    let k = "k3"
    acc += m.get(k, 0) + m[k]
    if m.has("k99") { acc += 1 }
    return f"{acc}"
}
fn missing(n: int) -> int {
    var m: {int: int} = {}
    var acc = 0
    for i in 0..n { m[i] = i }
    for i in 0..n + 5 { acc += m[i] }
    return acc
}
fn aliased(n: int) -> int {
    var m: {int: int} = {}
    for i in 0..10 { m[i] = (i * 3 + 1) % 10 }
    var k = 1
    for i in 0..n {
        k = m[k]
        k = m.get(k, 0)
    }
    return k
}
fn heap_values(n: int) -> str {
    var m: {int: str} = {}
    var s = ""
    for i in 0..n {
        m[i % 5] = "v" + str(i)
        s = m[i % 5]
        let t = m.get(i % 7, "none")
        if t.len() > 3 { s = t }
    }
    return s
}
fn global_map(n: int) -> int {
    var acc = 0
    for i in 0..n {
        gm[i % 4] = i
        acc += gm.get(i % 6, 0)
        if gm.has(i % 3) { acc += gm[i % 3] }
    }
    for k, v in gm { acc += v }
    return acc
}
fn int_loop(n: int) -> int {
    var m: {int: int} = {}
    for i in 0..n { m[(i * 7919) % 100003] = i }
    var acc = 0
    for i in 0..2 * n { acc += m.get((i * 7919) % 100003, 0) }
    for i in 0..n step 2 { m.remove((i * 7919) % 100003) }
    for k, v in m { acc += v }
    return acc
}
"#;

const MAP_CALLS: [(&str, i64); 7] = [
    ("ints", 300),
    ("strs", 60),
    ("missing", 40),
    ("aliased", 50),
    ("heap_values", 40),
    ("global_map", 50),
    ("int_loop", 300),
];

#[test]
fn map_instructions_agree_and_use_their_helpers() {
    for (func, n) in MAP_CALLS {
        let out = same(MAPS, func, &[Value::Int(n)], 3, &unlimited);
        if func == "missing" {
            assert!(out[0].result.contains("not found"), "{}", out[0].result);
        } else {
            assert!(
                out[0].result.starts_with("ok: "),
                "{func}: {}",
                out[0].result
            );
        }
    }
    if !JitMode::available() {
        return;
    }
    let module = compile_ok(MAPS);
    for (func, n) in MAP_CALLS {
        run(
            &module,
            func,
            &[Value::Int(n)],
            JitMode::Eager,
            1,
            &unlimited,
        );
        assert!(
            module.jit_is_compiled(func),
            "{func}: {:?}",
            module.jit_stats()
        );
    }
    let st = module.jit_stats();
    // Every map instruction of the module, through a lean helper.
    let listing = module.disassemble();
    let map_instrs = [
        "GetMap {",
        "MapGetOr {",
        "MapHas {",
        "MapRemove {",
        "SetMap {",
        "ForMap {",
    ]
    .iter()
    .map(|i| listing.matches(i).count())
    .sum::<usize>();
    assert!(map_instrs >= 25, "{listing}");
    if !aot_mode() {
        assert_eq!(st.map_helpers, map_instrs, "{st:?}");
    }
    // Only the missing key leaves machine code (a fault).
    assert_eq!(st.side_exits, 1, "{st:?}");
    // Integer-keyed map loops pay off without forcing.
    let module = compile_ok(MAPS);
    run(
        &module,
        "int_loop",
        &[Value::Int(30_000)],
        JitMode::Auto,
        1,
        &unlimited,
    );
    assert!(
        module.jit_is_compiled("int_loop"),
        "{:?}",
        module.jit_stats()
    );
}

#[test]
fn map_budgets_end_the_same_way() {
    for (func, n) in [("ints", 60), ("strs", 20), ("heap_values", 12)] {
        let total = same(MAPS, func, &[Value::Int(n)], 1, &unlimited)[0].instructions;
        let step = (total / 300).max(1);
        let mut budget = 1;
        while budget <= total + 1 {
            same(MAPS, func, &[Value::Int(n)], 1, &|c: &mut VmConfig| {
                c.instruction_budget = Some(budget)
            });
            budget += if budget < 200 { 1 } else { step };
        }
        for bytes in (0..8000).step_by(40) {
            same(MAPS, func, &[Value::Int(n)], 1, &|c: &mut VmConfig| {
                c.max_allocation_bytes = Some(bytes)
            });
        }
    }
}

#[test]
fn maps_borrowed_by_the_host_fail_the_same_way() {
    let mut seen = Vec::new();
    for mode in MODES {
        let module = compile_ok(MAPS);
        let mut vm = Vm::new();
        vm.config_mut().jit = mode;
        let mut world = World::new();
        let mut inst = Instance::new(Rc::clone(&module), SELF);
        inst.init_globals(&mut vm, &mut world).unwrap();
        let mut out = Vec::new();
        let call = |inst: &mut Instance<World>, vm: &mut Vm, world: &mut World| match inst.call(
            vm,
            "global_map",
            &[Value::Int(20)],
            world,
        ) {
            Ok(v) => format!("ok: {v:?} {}", vm.last_instruction_count()),
            Err(e) => format!("error: {e} {}", vm.last_instruction_count()),
        };
        for _ in 0..3 {
            out.push(call(&mut inst, &mut vm, &mut world));
        }
        let Some(Value::Map(m)) = inst.get_global("gm").cloned() else {
            panic!("gm is not a map");
        };
        {
            let _shared = m.borrow();
            out.push(call(&mut inst, &mut vm, &mut world));
        }
        {
            let _exclusive = m.borrow_mut();
            out.push(call(&mut inst, &mut vm, &mut world));
        }
        out.push(call(&mut inst, &mut vm, &mut world));
        assert!(out[3].contains("borrowed by the host"), "{}", out[3]);
        assert!(out[4].contains("borrowed by the host"), "{}", out[4]);
        seen.push(out);
    }
    assert_eq!(seen[0], seen[1]);
    assert_eq!(seen[0], seen[2]);
}

// ---- Allocation ----

const ALLOCS: &str = r#"
struct Item {
    id: int
    x: float
    name: str
    tags: [str]
}
enum Shape {
    Dot
    Circle(float)
    Named(str, int)
}
var gxs: [int] = [1, 2, 3]
fn structs(n: int) -> str {
    var items: [Item] = []
    var t = 0.0
    for i in 0..n {
        items.push(Item { id: i, x: float(i) * 0.5, name: "i" + str(i % 3), tags: [] })
        let it = items[items.len() - 1]
        t += it.x + float(it.name.len())
        if i % 4 == 0 { let p = items.pop()
            t += p.x }
    }
    return f"{t} {items.len()}"
}
fn variants(n: int) -> str {
    var shapes: [Shape] = []
    var t = 0.0
    for i in 0..n {
        if i % 3 == 0 { shapes.push(Shape.Dot) }
        if i % 3 == 1 { shapes.push(Shape.Circle(float(i))) }
        if i % 3 == 2 { shapes.push(Shape.Named("s", i)) }
        match shapes[i] {
            Dot => t += 1.0
            Circle(r) => t += r
            Named(s, k) => t += float(k + s.len())
        }
    }
    return f"{t}"
}
fn arrays(n: int) -> str {
    var acc = 0
    var keep: [[int]] = []
    for i in 0..n {
        let a = [i, i + 1, i * 2]
        acc += a[1] + a.len()
        var b: [int] = []
        b.push(i)
        b.push(a[2])
        acc += b.pop() + b.len()
        if i % 5 == 0 { keep.push(a) }
    }
    return f"{acc} {keep.len()}"
}
fn pops(n: int) -> int {
    var xs: [int] = []
    for i in 0..n { xs.push(i) }
    var acc = 0
    for i in 0..n + 3 { acc += xs.pop() }
    return acc
}
fn globals_push(n: int) -> int {
    var acc = 0
    for i in 0..n {
        gxs.push(i)
        acc += gxs.pop() + gxs.len()
    }
    return acc
}
"#;

const ALLOC_CALLS: [(&str, i64); 5] = [
    ("structs", 80),
    ("variants", 60),
    ("arrays", 80),
    ("pops", 30),
    ("globals_push", 40),
];

#[test]
fn allocation_agrees_and_uses_its_helpers() {
    for (func, n) in ALLOC_CALLS {
        let out = same(ALLOCS, func, &[Value::Int(n)], 3, &unlimited);
        if func == "pops" {
            assert!(
                out[0].result.contains("pop from an empty array"),
                "{}",
                out[0].result
            );
        } else {
            assert!(
                out[0].result.starts_with("ok: "),
                "{func}: {}",
                out[0].result
            );
        }
    }
    if !JitMode::available() {
        return;
    }
    let module = compile_ok(ALLOCS);
    for (func, n) in ALLOC_CALLS {
        run(
            &module,
            func,
            &[Value::Int(n)],
            JitMode::Eager,
            1,
            &unlimited,
        );
        assert!(
            module.jit_is_compiled(func),
            "{func}: {:?}",
            module.jit_stats()
        );
    }
    let st = module.jit_stats();
    let listing = module.disassemble();
    let allocs = [
        "NewStruct {",
        "NewVariant {",
        "NewArray {",
        "ArrayPush {",
        "ArrayPop",
    ]
    .iter()
    .map(|i| listing.matches(i).count())
    .sum::<usize>();
    // (The globals' initializer builds `gxs`: one more array.)
    assert!(allocs >= 15, "{listing}");
    if !aot_mode() {
        assert_eq!(st.alloc_helpers, allocs, "{st:?}");
    }
    // Only the empty pop leaves machine code (a fault).
    assert_eq!(st.side_exits, 1, "{st:?}");
}

#[test]
fn allocation_budgets_end_the_same_way() {
    for (func, n) in [("structs", 12), ("variants", 12), ("arrays", 12)] {
        let total = same(ALLOCS, func, &[Value::Int(n)], 1, &unlimited)[0].instructions;
        let step = (total / 300).max(1);
        let mut budget = 1;
        while budget <= total + 1 {
            same(ALLOCS, func, &[Value::Int(n)], 1, &|c: &mut VmConfig| {
                c.instruction_budget = Some(budget)
            });
            budget += if budget < 200 { 1 } else { step };
        }
        let mut hit = false;
        for bytes in (0..6000).step_by(24) {
            let out = same(ALLOCS, func, &[Value::Int(n)], 1, &|c: &mut VmConfig| {
                c.max_allocation_bytes = Some(bytes)
            });
            hit |= out[0].result.contains("memory limit exceeded");
        }
        assert!(hit, "{func}: no allocation budget was hit");
    }
}

#[test]
fn arrays_borrowed_by_the_host_push_and_pop_the_same_way() {
    let mut seen = Vec::new();
    for mode in MODES {
        let module = compile_ok(ALLOCS);
        let mut vm = Vm::new();
        vm.config_mut().jit = mode;
        let mut world = World::new();
        let mut inst = Instance::new(Rc::clone(&module), SELF);
        inst.init_globals(&mut vm, &mut world).unwrap();
        let mut out = Vec::new();
        let call = |inst: &mut Instance<World>, vm: &mut Vm, world: &mut World| match inst.call(
            vm,
            "globals_push",
            &[Value::Int(20)],
            world,
        ) {
            Ok(v) => format!("ok: {v:?} {}", vm.last_instruction_count()),
            Err(e) => format!("error: {e} {}", vm.last_instruction_count()),
        };
        for _ in 0..3 {
            out.push(call(&mut inst, &mut vm, &mut world));
        }
        let Some(Value::Array(a)) = inst.get_global("gxs").cloned() else {
            panic!("gxs is not an array");
        };
        {
            let _shared = a.borrow();
            out.push(call(&mut inst, &mut vm, &mut world));
        }
        out.push(call(&mut inst, &mut vm, &mut world));
        assert!(out[3].contains("borrowed by the host"), "{}", out[3]);
        seen.push(out);
    }
    assert_eq!(seen[0], seen[1]);
    assert_eq!(seen[0], seen[2]);
}

/// Mutual recursion, self recursion with several arguments, and calls in
/// loops: the native call path (merged fuel check after a call, depth
/// check only at the call, results in registers).
const CALLS: &str = "fn even(n: int) -> bool { if n == 0 { return true } return odd(n - 1) }
fn odd(n: int) -> bool { if n == 0 { return false } return even(n - 1) }
fn tri(n: int, acc: int) -> int {
    if n == 0 { return acc }
    let a = n * 3
    return tri(n - 1, acc + a - n - n)
}
fn half(x: float, n: int) -> float { if n == 0 { return x } return half(x * 0.5, n - 1) + 1.0 }
fn main(n: int) -> int {
    var t = 0
    for i in 0..n {
        if even(i) { t += tri(i, 1) } else { t -= 1 }
        t += int(half(float(i), i % 7))
    }
    return t
}";

#[test]
fn calls_agree_with_every_depth_register_and_instruction_limit() {
    let args = [Value::Int(60)];
    let out = same(CALLS, "main", &args, 3, &unlimited);
    let total = out[0].instructions;
    assert!(out[0].result.starts_with("ok: Int("), "{}", out[0].result);
    if JitMode::available() {
        let module = compile_ok(CALLS);
        run(&module, "main", &args, JitMode::Eager, 1, &unlimited);
        let st = module.jit_stats();
        // `main`, `even`, `odd`, `tri`, `half` and the globals' initializer.
        assert!(st.compiled >= 5, "{st:?}");
        assert_eq!(st.side_exits, 0, "{st:?}");
    }
    // Every depth limit, up to deeper than the program goes.
    for depth in 1..=64 {
        let out = same(CALLS, "main", &args, 1, &|c: &mut VmConfig| {
            c.max_call_depth = depth
        });
        if depth < 61 {
            assert!(
                out[0].result.contains("maximum call depth"),
                "depth {depth}: {}",
                out[0].result
            );
        }
    }
    for regs in (1..400).step_by(3) {
        same(CALLS, "main", &args, 1, &|c: &mut VmConfig| {
            c.max_registers = regs
        });
    }
    // Every instruction budget near the start, then a sweep: budgets end
    // inside callees, right after returns and at loop back edges.
    let step = (total / 500).max(1);
    let mut budget = 1;
    while budget <= total + 1 {
        let out = same(CALLS, "main", &args, 1, &|c: &mut VmConfig| {
            c.instruction_budget = Some(budget)
        });
        if budget < total {
            assert!(
                out[0].result.contains("instruction budget exceeded"),
                "budget {budget}: {}",
                out[0].result
            );
            assert_eq!(out[0].instructions, budget);
        }
        budget += if budget < 400 { 1 } else { step };
    }
}

/// `f` (compiled) and `big` (too large to compile, so run by a nested
/// interpreter run from machine code) recurse through each other.
fn alternating() -> String {
    guard_heavy(400, 3000, false)
        .replace("fn main()", "fn unused()")
        .replace(
            "    return s\n}",
            "    if d <= 0 { return s % 1000 }\n    return s % 1000 + f(d - 1)\n}",
        )
        + "
fn f(d: int) -> int {
    if d <= 0 { return 1 }
    let a = d * 2
    return big(d - 1) % 1000 + a - d - d + 1
}"
}

#[test]
fn recursion_through_interpreted_callees_agrees_and_keeps_its_code() {
    if !JitMode::available() {
        return;
    }
    let src = alternating();
    // Deep enough that native → interpreted → native nesting runs out of
    // room for nested runs long before the call depth limit: the calls
    // past that point leave machine code (soft exits) without the caller
    // being abandoned for it.
    let cfg = |c: &mut VmConfig| {
        c.max_call_depth = 20_000;
        c.instruction_budget = Some(1 << 34);
    };
    let module = compile_ok(&src);
    for _ in 0..3 {
        let out = run(&module, "f", &[Value::Int(3000)], JitMode::Eager, 1, &cfg);
        assert!(out[0].result.starts_with("ok: "), "{}", out[0].result);
    }
    let st = module.jit_stats();
    assert!(module.jit_is_compiled("f"), "{st:?}");
    assert!(!module.jit_is_compiled("big"), "{st:?}");
    assert_eq!(st.abandoned, 0, "{st:?}");
    assert!(st.interpreted_calls > 0, "{st:?}");
    same(&src, "f", &[Value::Int(3000)], 2, &cfg);
    // Limits at every depth of the alternation.
    for depth in 1..=24 {
        same(&src, "f", &[Value::Int(20)], 1, &|c: &mut VmConfig| {
            c.max_call_depth = depth
        });
    }
    let total = same(&src, "f", &[Value::Int(6)], 1, &unlimited)[0].instructions;
    for budget in (1..total + 2).step_by((total as usize / 300).max(1)) {
        same(&src, "f", &[Value::Int(6)], 1, &|c: &mut VmConfig| {
            c.instruction_budget = Some(budget)
        });
    }
    for regs in [5, 50, 500, 1500, 3000, 5000] {
        same(&src, "f", &[Value::Int(20)], 1, &|c: &mut VmConfig| {
            c.max_registers = regs
        });
    }
}

/// Deep native recursion ending in a call to a function with a large
/// frame (the shape that overflowed a 256 KiB stack).
fn stack_hungry() -> String {
    let mut big = String::from("fn big(d: int) -> int {\n");
    for i in 0..100 {
        big.push_str(&format!("    var a{i} = d + {i}\n"));
    }
    for j in 0..100 {
        big.push_str(&format!(
            "    a{} = a{} * 3 + a{}\n",
            j % 100,
            (j * 7 + 1) % 100,
            (j * 13 + 2) % 100
        ));
    }
    big.push_str("    var s = 0\n");
    for i in 0..100 {
        big.push_str(&format!("    s += a{i}\n"));
    }
    big.push_str("    return s\n}\n");
    big + "fn rec(n: int, a: float, b: float, c: float, d: float) -> int {
    if n == 0 { return big(1) }
    let x = a * 1.5
    let y = b + x
    return rec(n - 1, y, x, c + 1.0, d - y) + int(x + y + c + d) % 3
}
fn main() -> int {
    return rec(1000, 1.0, 2.0, 3.0, 4.0)
}"
}

/// Uses about `bytes` of the native stack, then runs `f`.
#[inline(never)]
fn with_stack_used(bytes: usize, f: &dyn Fn()) {
    if bytes < 4096 {
        f();
        return;
    }
    let pad = std::hint::black_box([0u8; 4096]);
    with_stack_used(bytes - 4096, f);
    std::hint::black_box(&pad);
}

#[test]
fn small_or_nearly_full_stacks_are_safe() {
    if !JitMode::available() {
        return;
    }
    let src = stack_hungry();
    let reference = run(&compile_ok(&src), "main", &[], JitMode::Off, 1, &unlimited);
    // A thread with little stack: the interpreter alone gets by with it,
    // so must the JIT (which then does not enter machine code at all).
    for kib in [192, 320, 640] {
        let src = src.clone();
        let reference = reference.clone();
        std::thread::Builder::new()
            .stack_size(kib << 10)
            .spawn(move || {
                for mode in [JitMode::Auto, JitMode::Eager] {
                    let got = run(&compile_ok(&src), "main", &[], mode, 1, &unlimited);
                    assert_eq!(got, reference, "{kib} KiB, {mode:?}");
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
    // Entered from deep in the host's own recursion, with little of a
    // larger stack left.
    let src2 = src.clone();
    std::thread::Builder::new()
        .stack_size(4 << 20)
        .spawn(move || {
            for used in [1 << 20, (3 << 20) + (512 << 10), (4 << 20) - (200 << 10)] {
                with_stack_used(used, &|| {
                    let got = run(
                        &compile_ok(&src2),
                        "main",
                        &[],
                        JitMode::Eager,
                        1,
                        &unlimited,
                    );
                    assert_eq!(got, reference, "{used} bytes used");
                });
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

thread_local! {
    /// The module the `nested` host function runs a second VM on.
    static NESTED: std::cell::RefCell<Option<Rc<Module<World>>>> =
        const { std::cell::RefCell::new(None) };
}

#[test]
fn a_second_vm_can_enter_the_jit_during_a_host_call() {
    if !JitMode::available() {
        return;
    }
    // `outer`, running as machine code, calls the host, which runs
    // `inner` of the same module on a second VM (compiling it and
    // entering its machine code) before returning.
    let src = "fn inner(n: int) -> int {
    var s = 0
    for i in 0..n { s = (s * 31 + i) % 10007 }
    return s
}
fn outer(n: int) -> int {
    var t = 0
    for i in 0..n { t = t + nested(i) + i * 2 }
    return t
}";
    let (mut reg, _) = registry();
    reg.global_function("nested", &[Type::Int], Type::Int, |w, args| {
        let module = NESTED.with(|m| m.borrow().clone()).ok_or("no module")?;
        let mut vm = Vm::new();
        vm.config_mut().jit = JitMode::Eager;
        let mut inst = Instance::new(module, SELF);
        inst.init_globals(&mut vm, w).map_err(|e| e.to_string())?;
        let n = args[0].as_int().unwrap_or(0) % 50;
        inst.call(&mut vm, "inner", &[Value::Int(n)], w)
            .map_err(|e| e.to_string())
    })
    .unwrap();
    let mut results = Vec::new();
    for mode in [JitMode::Off, JitMode::Auto, JitMode::Eager] {
        let module = Rc::new(spark::compile(src, "test.spark", &reg).unwrap());
        NESTED.with(|m| *m.borrow_mut() = Some(Rc::clone(&module)));
        let mut vm = Vm::new();
        vm.config_mut().jit = mode;
        let mut world = World::new();
        let mut inst = Instance::new(Rc::clone(&module), SELF);
        inst.init_globals(&mut vm, &mut world).unwrap();
        let mut got = Vec::new();
        for _ in 0..3 {
            let r = inst.call(&mut vm, "outer", &[Value::Int(600)], &mut world);
            got.push((format!("{r:?}"), vm.last_instruction_count()));
        }
        if mode == JitMode::Eager {
            assert_eq!(module.jit_compiled_functions(), 2);
        }
        results.push(got);
        NESTED.with(|m| *m.borrow_mut() = None);
    }
    assert_eq!(results[0], results[1]);
    assert_eq!(results[0], results[2]);
}

// ---- Container access in machine code ----
//
// Machine code reads and writes array elements, struct fields and enum
// tags and payloads itself, behind guards (value tag, array storage kind,
// borrow state, bounds, element and field tags, copy on write). These
// programs make every guard fail in the middle of a hot loop — in Eager
// mode the loop is already native code when it happens — and require the
// same outcome as the interpreter.

const CONTAINERS: &str = r#"
struct Item {
    x: float
    n: int
    name: str
    tags: [str]
    v: vec3
}
enum Cell { Empty, Wall(int), Gate(float, str) }
var xs: [int] = [1, 2, 3, 4, 5, 6, 7, 8]
var fs: [float] = [0.5, -0.0, 2.5]
var items: [Item] = [Item { x: 1.0, n: 1, name: "a" }, Item { x: 2.0, n: 2, name: "b" }]
var cells: [Cell] = [Cell.Empty, Cell.Wall(3), Cell.Gate(1.5, "g")]
var log: [str] = []

fn read_at(i: int) -> int {
    var s = 0
    for k in 0..40 {
        s += xs[k % 8]
        if k == 25 { s += xs[i] }
    }
    return s
}
fn write_at(i: int) -> int {
    var s = 0
    for k in 0..40 {
        xs[k % 8] = xs[(k + 1) % 8] + k
        if k == 25 { xs[i] = 99 }
        s += xs[k % 8]
    }
    return s
}
fn field_at(i: int) -> float {
    var s = 0.0
    for k in 0..40 {
        s += items[k % 2].x
        items[k % 2].n += 1
        if k == 25 { s += items[i].x
 items[i].x = 7.0 }
    }
    return s
}
fn local_at(i: int) -> float {
    var a: [float] = [1.0, 2.0, 3.0]
    var s = 0.0
    for k in 0..40 {
        a[k % 3] = a[(k + 2) % 3] * 0.5 + float(k)
        s += a[k % 3]
        if k == 30 { s += a[i] }
    }
    return s
}
fn shared() -> str {
    var a: [int] = [0, 0, 0, 0]
    let b = a
    var s = 0
    for k in 0..100 {
        a[k % 4] = k
        s += b[(k + 3) % 4]
        var c = b
        c[k % 4] += 1
        s += a[k % 4]
    }
    return f"{s} {a} {b}"
}
fn shrink(xs2: [int]) -> int { xs2.pop()
 return 0 }
fn changes(mode: int) -> str {
    var a: [int] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]
    var s = 0
    var k = 0
    while k < 60 {
        s += a[k % a.len()]
        if k % 7 == 6 {
            if mode == 0 { shrink(a) }
            if mode == 1 { a.push(k) }
            if mode == 2 { a.clear()
 a.push(k)
 a.push(k + 1) }
            if mode == 3 { a.insert(0, -k) }
            if mode == 4 { a.remove(0) }
        }
        a[k % a.len()] = s % 100
        k += 1
    }
    return f"{s} {a}"
}
fn shrink_then_read(n: int) -> int {
    var a: [int] = [1, 2, 3, 4, 5, 6]
    var s = 0
    for k in 0..6 {
        s += a[k]
        if k == n { a.clear() }
    }
    return s
}
fn adopt() -> str {
    var a: [int] = []
    var f: [float] = []
    var t: [str] = []
    var s = 0
    for k in 0..50 {
        if k % 10 == 0 { a = []
 f = []
 t = [] }
        a.push(k)
        f.push(float(k) * 0.5)
        t.push(str(k))
        s += a[a.len() - 1] + int(f[f.len() - 1]) + t[t.len() - 1].len()
    }
    return f"{s} {a} {f} {t}"
}
fn cow() -> str {
    var p = items[0]
    var q = p
    var s = 0.0
    for k in 0..50 {
        p.x += 1.0
        p.n = k
        s += q.x + p.x
        if k == 20 { q = p }
        if k == 30 { items[1] = p }
        items[0].x += 0.5
        s += items[1].x
    }
    return f"{s} {p.x} {p.n} {q.x} {q.n} {items[0].x} {items[1].x} {items[1].n}"
}
fn heap_fields() -> str {
    var p = Item { x: 0.0, n: 0, name: "p" }
    var s = 0
    for k in 0..40 {
        p.name = p.name + "x"
        p.tags = ["t", str(k)]
        p.tags.push("u")
        s += p.name.len() + p.tags.len() + p.tags[1].len()
        items[k % 2].name = str(k)
        items[k % 2].tags = p.tags
        s += items[k % 2].tags.len()
    }
    return f"{s} {p.name.len()} {p.tags} {items[0].name} {items[1].tags}"
}
fn kinds() -> str {
    var b: [bool] = [true, false]
    var i: [int] = [1, -2]
    var f: [float] = [0.5, -0.0]
    var v2: [vec2] = [vec2(1.0, 2.0)]
    var v3: [vec3] = [vec3(1.0, 2.0, 3.0), vec3(-1.0, 0.0, 1.0)]
    var q: [quat] = [quat(0.0, 0.0, 0.0, 1.0)]
    var e: [entity] = [self, self]
    var st: [str] = ["a", "bb"]
    var nest: [[int]] = [[1], [2, 3]]
    var none: [int] = []
    var nonef: [vec3] = []
    var acc = 0.0
    var n = 0
    for k in 0..60 {
        b[k % 2] = not b[(k + 1) % 2]
        i[k % 2] = i[(k + 1) % 2] * 3 % 1000
        f[k % 2] = f[(k + 1) % 2] * -1.0
        v2[0] = v2[0] * 0.5 + vec2(1.0, 0.0)
        v3[k % 2] = v3[(k + 1) % 2] + vec3(0.25, 0.0, -0.25)
        v3[0].y = v3[1].x
        q[0] = quat(0.0, 0.0, float(k) * 0.01, 1.0)
        e[k % 2] = e[(k + 1) % 2]
        st[k % 2] = st[(k + 1) % 2] + "c"
        nest[k % 2].push(k)
        if b[0] { n += 1 }
        acc += float(i[0]) + f[1] + v2[0].x + v3[1].y + q[0].z
        if e[0] == self { n += 1 }
        n += st[0].len() % 7 + nest[1][0] + none.len() + nonef.len()
        for x in none { n += x }
        for x in nonef { acc += x.x }
    }
    return f"{acc} {n} {b} {i} {f} {v2} {v3} {q[0].z} {st[0].len()} {nest[0].len()}"
}
fn floats_edge() -> str {
    var a: [float] = [0.0 / 0.0, -0.0, 1.0 / 0.0]
    var s = 0.0
    var hits = 0
    for k in 0..30 {
        let x = a[k % 3]
        if x == x { hits += 1 }
        if x == 0.0 { hits += 10 }
        a[k % 3] = x * -1.0
        s += math.min(x, 1.0)
    }
    return f"{s} {hits} {a} {fs[1]} {1.0 / fs[1]}"
}
fn osr(n: int) -> str {
    var a: [vec3] = [vec3(0.0, 0.0, 0.0), vec3(1.0, 1.0, 1.0)]
    var p = Item { x: 0.0, n: 0, name: "o" }
    var t = 0.0
    var i = 0
    while i < n {
        a[i % 2] = a[(i + 1) % 2] * 0.999 + vec3(0.001, 0.0, 0.0)
        p.x += a[0].x
        p.n += 1
        t += p.x * 0.001
        i += 1
    }
    return f"{t} {a} {p.x} {p.n}"
}
fn deep3(a: [int], i: int) -> int { return a[i] * 2 }
fn deep2(a: [int], i: int) -> int { let v = vec3(1.0, 2.0, 3.0)
 return deep3(a, i) + int(v.y) }
fn deep1(n: int) -> int {
    var a: [int] = [5, 6, 7, 8, 9]
    var t = 0
    for i in 0..20 { t += deep2(a, n + i)
 if i % 2 == 0 { a.push(i) } }
    return t
}
fn each() -> str {
    var a: [int] = [1, 2, 3]
    var ps: [Item] = [Item { x: 1.0, n: 1, name: "a" }, Item { x: 2.0, n: 2, name: "b" }]
    var s = 0
    var f = 0.0
    for k in 0..20 {
        for x in a {
            s += x
            if x == 2 and k % 5 == 0 { a.push(k) }
            if a.len() > 12 { a.clear()
 a.push(1) }
        }
        for p in ps {
            f += p.x
            s += p.n + p.name.len()
        }
        ps[k % 2].x += 0.5
    }
    return f"{s} {f} {a}"
}
fn tags() -> str {
    var cs: [Cell] = [Cell.Empty, Cell.Wall(2), Cell.Gate(0.5, "x"), Cell.Wall(-1)]
    var s = 0
    var f = 0.0
    for k in 0..60 {
        match cs[k % 4] {
            Empty => s += 1
            Wall(n) => s += n
            Gate(x, name) => { f += x
 s += name.len() }
        }
        if k % 9 == 0 { cs[k % 4] = Cell.Gate(float(k), "k") }
        if k % 13 == 0 { cs[(k + 1) % 4] = Cell.Wall(k) }
        match cells[k % 3] {
            Wall(n) => s += n
            _ => s -= 1
        }
    }
    return f"{s} {f}"
}
fn host_borrowed() -> int {
    var s = 0
    for k in 0..30 { s += xs[k % 8] }
    xs[0] = s
    return s
}
fn alloc_loop(n: int) -> str {
    var ps: [Item] = []
    var t = 0.0
    for k in 0..n {
        ps.push(Item { x: float(k), n: k, name: "i" })
        var p = ps[k]
        p.x += 1.0
        ps[k] = p
        t += ps[k].x + float(ps[k % 3].n)
        p.tags = ["a"]
    }
    return f"{t} {ps.len()}"
}
"#;

fn containers() -> String {
    format!("{CONTAINERS}\nvar gpad = 0")
}

#[test]
fn container_guards_failing_mid_loop_match_the_interpreter() {
    let src = containers();
    for i in [0, 3, 7, -1, -9, 8, 9, i64::MAX, i64::MIN] {
        for func in ["read_at", "write_at"] {
            same(&src, func, &[Value::Int(i)], 3, &unlimited);
        }
    }
    for i in [0, 1, 2, -1, i64::MAX] {
        same(&src, "field_at", &[Value::Int(i)], 3, &unlimited);
        same(&src, "local_at", &[Value::Int(i)], 3, &unlimited);
    }
    let out = same(&src, "read_at", &[Value::Int(8)], 1, &unlimited);
    assert!(
        out[0]
            .result
            .contains("index 8 out of bounds for array of length 8"),
        "{}",
        out[0].result
    );
    let out = same(&src, "write_at", &[Value::Int(-1)], 1, &unlimited);
    assert!(out[0].result.contains("out of bounds"), "{}", out[0].result);
    for mode in 0..5 {
        same(&src, "changes", &[Value::Int(mode)], 3, &unlimited);
    }
    for n in 0..6 {
        same(&src, "shrink_then_read", &[Value::Int(n)], 3, &unlimited);
    }
    for func in [
        "shared",
        "adopt",
        "cow",
        "heap_fields",
        "kinds",
        "floats_edge",
        "each",
        "tags",
    ] {
        let out = same(&src, func, &[], 3, &unlimited);
        assert!(
            out[0].result.starts_with("ok: "),
            "{func}: {}",
            out[0].result
        );
    }
    for n in [0, 1, 50, 5000] {
        same(&src, "osr", &[Value::Int(n)], 2, &unlimited);
    }
    for n in [0, 4, 30] {
        same(&src, "alloc_loop", &[Value::Int(n)], 2, &unlimited);
    }
}

#[test]
fn container_side_exit_three_frames_deep_matches() {
    let src = containers();
    // `a` grows every other iteration, so `deep3` reads out of bounds once
    // `n + i` overtakes it: after several good native iterations for small
    // `n` (ten for 0), at once for negative or large ones.
    for n in [-1, 0, 3, 4, 5, 30] {
        let out = same(&src, "deep1", &[Value::Int(n)], 2, &unlimited);
        assert!(
            out[0].result.contains("out of bounds"),
            "{n}: {}",
            out[0].result
        );
        for frame in ["deep3", "deep2", "deep1"] {
            assert!(out[0].result.contains(frame), "{n}: {}", out[0].result);
        }
    }
}

#[test]
fn arrays_borrowed_by_the_host_fail_the_same_way() {
    let src = containers();
    let mut seen = Vec::new();
    for mode in MODES {
        let module = compile_ok(&src);
        let mut vm = Vm::new();
        vm.config_mut().jit = mode;
        let mut world = World::new();
        let mut inst = Instance::new(Rc::clone(&module), SELF);
        inst.init_globals(&mut vm, &mut world).unwrap();
        let mut out = Vec::new();
        let call = |inst: &mut Instance<World>, vm: &mut Vm, world: &mut World| match inst.call(
            vm,
            "host_borrowed",
            &[],
            world,
        ) {
            Ok(v) => format!("ok: {v:?} {}", vm.last_instruction_count()),
            Err(e) => format!("error: {e} {}", vm.last_instruction_count()),
        };
        for _ in 0..3 {
            out.push(call(&mut inst, &mut vm, &mut world));
        }
        let Some(Value::Array(a)) = inst.get_global("xs").cloned() else {
            panic!("xs is not an array");
        };
        {
            let _shared = a.borrow();
            out.push(call(&mut inst, &mut vm, &mut world));
        }
        {
            let _exclusive = a.borrow_mut();
            out.push(call(&mut inst, &mut vm, &mut world));
        }
        out.push(call(&mut inst, &mut vm, &mut world));
        seen.push(out);
    }
    assert!(seen[0][3].contains("borrowed by the host"), "{:?}", seen[0]);
    assert!(seen[0][4].contains("borrowed by the host"), "{:?}", seen[0]);
    assert!(seen[0][5].starts_with("ok: "), "{:?}", seen[0]);
    assert_eq!(seen[0], seen[1], "Auto disagrees with the interpreter");
    assert_eq!(seen[0], seen[2], "Eager disagrees with the interpreter");
}

#[test]
fn container_budgets_end_the_same_way() {
    let src = containers();
    for (func, args) in [
        ("kinds", vec![]),
        ("cow", vec![]),
        ("each", vec![]),
        ("tags", vec![]),
        ("changes", vec![Value::Int(2)]),
    ] {
        let total = same(&src, func, &args, 1, &unlimited)[0].instructions;
        let step = (total / 300).max(1);
        let mut budget = 1;
        while budget <= total + 1 {
            same(&src, func, &args, 1, &|c: &mut VmConfig| {
                c.instruction_budget = Some(budget)
            });
            budget += if budget < 200 { 1 } else { step };
        }
    }
    for (func, args) in [
        ("heap_fields", vec![]),
        ("alloc_loop", vec![Value::Int(30)]),
        ("adopt", vec![]),
        ("kinds", vec![]),
    ] {
        for bytes in (0..8000).step_by(40) {
            same(&src, func, &args, 1, &|c: &mut VmConfig| {
                c.max_allocation_bytes = Some(bytes)
            });
        }
    }
}

#[test]
fn container_programs_compile_in_eager_mode() {
    if !JitMode::available() {
        return;
    }
    let src = containers();
    for func in ["kinds", "cow", "each", "tags", "heap_fields", "shared"] {
        let module = compile_ok(&src);
        run(&module, func, &[], JitMode::Eager, 1, &unlimited);
        assert!(module.jit_compiled_functions() >= 1, "{func}");
    }
}

/// The whole suite again with every container access through the Rust
/// helpers (`SPARK_JIT_INLINE=0`, as when the layout probe fails), in a
/// child process because the setting is read once per process.
#[test]
fn the_whole_suite_agrees_with_container_helpers_only() {
    if !JitMode::available() || std::env::var_os("SPARK_JIT_INLINE").is_some() {
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let out = std::process::Command::new(exe)
        .env("SPARK_JIT_INLINE", "0")
        .args([
            "--skip",
            "the_whole_suite_agrees_with_container_helpers_only",
            "--test-threads=2",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "suite failed with SPARK_JIT_INLINE=0:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("test result: ok"), "{stdout}");
}

// ---- `for x in <array>` over plain elements (inline loops) ----

const FOR_EACH: &str = r#"
struct S {
    x: float
    n: int
}
var gxs: [int] = [4, 5, 6, 7]
var gsum = 0
fn grow(a: [int]) { a.push(a.len() * 10) }
fn shrink(a: [int]) { if a.len() > 0 { a.pop() } }
fn wipe(a: [int]) { a.clear() }
fn touch_global() { gxs.push(gsum % 7) }
fn ints(mode: int, n: int) -> str {
    var xs: [int] = []
    for k in 0..n { xs.push(k * 3 - 4) }
    var s = 0
    var cnt = 0
    var last = -1
    for x in xs {
        s += x
        cnt += 1
        last = x
        if mode == 1 and cnt == 3 { xs.push(x * 10) }
        if mode == 2 and cnt == 2 { xs.pop() }
        if mode == 3 and cnt == 4 { xs.clear() }
        if mode == 4 and cnt == 2 { xs = [100, 200, 300] }
        if mode == 5 and cnt == 3 { grow(xs) }
        if mode == 6 and cnt == 1 { shrink(xs) }
        if mode == 7 and cnt == 5 { wipe(xs) }
        if mode == 8 and x > 10 { break }
        if mode == 9 and x % 2 == 0 { continue }
        if mode == 10 { xs[cnt % xs.len()] = x + 1 }
        if mode == 11 and cnt == 2 { arrays.generalize(xs) }
        if mode == 12 and cnt == 3 { arrays.clear(xs) }
        if mode == 13 and cnt < 4 { arrays.grow(xs, x * 2) }
        if mode == 14 { for y in xs { s += y % 3 } }
        if mode == 15 and cnt == 2 { xs.remove(0) }
        if cnt > 60 { break }
        s += 1
    }
    return f"{s} {cnt} {last} {xs}"
}
fn kinds(n: int) -> str {
    var fs: [float] = []
    var bs: [bool] = []
    var v2: [vec2] = []
    var v3: [vec3] = []
    var qs: [quat] = []
    var es: [entity] = []
    for k in 0..n {
        fs.push(float(k) * 0.5 - 1.0)
        bs.push(k % 3 == 0)
        v2.push(vec2(float(k), -1.0))
        v3.push(vec3(1.0, float(k), 2.0))
        qs.push(quat.from_euler(float(k) * 0.1, 0.2, 0.3))
        es.push(self)
    }
    var f = 0.0
    var c = 0
    var a2 = vec2(0.0, 0.0)
    var a3 = vec3(0.0, 0.0, 0.0)
    var q = quat.from_euler(0.0, 0.0, 0.0)
    var e = self
    for x in fs { f += x * 1.5 }
    for b in bs { if b { c += 1 } }
    for v in v2 { a2 = a2 + v * 0.5 }
    for v in v3 { a3 = a3 + v }
    for r in qs { q = q * r }
    for x in es { if x == self { c += 2 } }
    return f"{f} {c} {a2} {a3} {q} {e}"
}
fn devalued(n: int) -> str {
    var fs: [float] = [0.5, 1.5, 2.5, 3.5, 4.5]
    var f = 0.0
    var cnt = 0
    for x in fs {
        f += x
        cnt += 1
        if cnt == n { arrays.devalue(fs) }
    }
    return f"{f} {cnt}"
}
fn structs(n: int) -> str {
    var ps: [S] = []
    for k in 0..n { ps.push(S { x: float(k), n: k }) }
    var t = 0.0
    for p in ps {
        t += p.x + float(p.n)
        if p.n == 2 { ps.push(S { x: 0.5, n: 99 }) }
        if p.n > 50 { break }
    }
    return f"{t} {ps.len()}"
}
fn globals(n: int) -> str {
    var s = 0
    for r in 0..n {
        for x in gxs {
            s += x
            gsum += x
            if r == 3 and x == 5 { touch_global() }
        }
        if gxs.len() > 12 { gxs = [1, 2] }
    }
    return f"{s} {gsum} {gxs}"
}
fn long_loop(n: int) -> int {
    var xs: [int] = []
    for k in 0..n { xs.push(k % 17) }
    var s = 0
    for x in xs { s = (s * 3 + x) % 1000003 }
    return s
}
fn empty(n: int) -> str {
    var xs: [int] = []
    var fs: [float] = []
    var s = 0
    var f = 0.0
    for r in 0..n {
        for x in xs { s += x }
        for x in fs { f += x }
        if r % 3 == 2 { xs.push(r) }
    }
    return f"{s} {f}"
}
"#;

#[test]
fn for_each_over_plain_arrays_matches_the_interpreter() {
    let ok = |func: &str, args: &[Value], calls: usize| {
        let out = same(FOR_EACH, func, args, calls, &unlimited);
        for o in &out {
            assert!(o.result.starts_with("ok: "), "{func}{args:?}: {}", o.result);
        }
        out[0].result.clone()
    };
    let mut results = std::collections::BTreeSet::new();
    for mode in 0..16 {
        for n in [0, 1, 2, 5, 9] {
            results.insert(ok("ints", &[Value::Int(mode), Value::Int(n)], 3));
        }
    }
    // The modes really change what the loop sees.
    assert!(results.len() > 30, "{results:?}");
    for n in [0, 1, 4, 30] {
        ok("kinds", &[Value::Int(n)], 3);
        ok("structs", &[Value::Int(n)], 3);
        ok("empty", &[Value::Int(n)], 3);
        ok("globals", &[Value::Int(n)], 3);
    }
    for n in 0..7 {
        ok("devalued", &[Value::Int(n)], 3);
    }
    // Long enough for on-stack replacement into the loop in `Auto`.
    for n in [0, 1, 100, 20_000] {
        ok("long_loop", &[Value::Int(n)], 2);
    }
    // The inline loops compile, and only the host's storage changes and
    // the struct loop (helper elements) are expected to leave them.
    if JitMode::available() && JitMode::inline_containers() {
        for (func, args) in [
            ("ints", vec![Value::Int(0), Value::Int(9)]),
            ("ints", vec![Value::Int(14), Value::Int(9)]),
            ("kinds", vec![Value::Int(30)]),
            ("long_loop", vec![Value::Int(2000)]),
            ("empty", vec![Value::Int(30)]),
        ] {
            let module = compile_ok(FOR_EACH);
            run(&module, func, &args, JitMode::Eager, 2, &unlimited);
            let st = module.jit_stats();
            assert!(module.jit_is_compiled(func), "{func}: {st:?}");
            assert_eq!(st.side_exits, 0, "{func}{args:?}: {st:?}");
        }
    }
}

#[test]
fn for_each_budgets_end_the_same_way() {
    for (func, args) in [
        ("ints", vec![Value::Int(1), Value::Int(9)]),
        ("ints", vec![Value::Int(13), Value::Int(9)]),
        ("kinds", vec![Value::Int(6)]),
        ("structs", vec![Value::Int(5)]),
        ("devalued", vec![Value::Int(3)]),
        ("globals", vec![Value::Int(5)]),
    ] {
        let total = same(FOR_EACH, func, &args, 1, &unlimited)[0].instructions;
        for budget in 1..=total + 1 {
            same(FOR_EACH, func, &args, 1, &|c: &mut VmConfig| {
                c.instruction_budget = Some(budget)
            });
        }
        for bytes in (0..3000).step_by(64) {
            same(FOR_EACH, func, &args, 1, &|c: &mut VmConfig| {
                c.max_allocation_bytes = Some(bytes)
            });
        }
    }
}

#[test]
fn arrays_borrowed_by_the_host_end_for_each_loops_the_same_way() {
    let src = format!(
        "{FOR_EACH}\nfn each_global() -> int {{ var s = 0\n for x in gxs {{ s += x }}\n return s }}"
    );
    let mut seen = Vec::new();
    for mode in MODES {
        let module = compile_ok(&src);
        let mut vm = Vm::new();
        vm.config_mut().jit = mode;
        let mut world = World::new();
        let mut inst = Instance::new(Rc::clone(&module), SELF);
        inst.init_globals(&mut vm, &mut world).unwrap();
        let call = |inst: &mut Instance<World>, vm: &mut Vm, world: &mut World| match inst.call(
            vm,
            "each_global",
            &[],
            world,
        ) {
            Ok(v) => format!("ok: {v:?} {}", vm.last_instruction_count()),
            Err(e) => format!("error: {e} {}", vm.last_instruction_count()),
        };
        let mut out = Vec::new();
        for _ in 0..3 {
            out.push(call(&mut inst, &mut vm, &mut world));
        }
        let Some(Value::Array(a)) = inst.get_global("gxs").cloned() else {
            panic!("gxs is not an array");
        };
        {
            let _exclusive = a.borrow_mut();
            out.push(call(&mut inst, &mut vm, &mut world));
        }
        out.push(call(&mut inst, &mut vm, &mut world));
        seen.push(out);
    }
    assert!(seen[0][3].contains("borrowed by the host"), "{:?}", seen[0]);
    assert_eq!(seen[0], seen[1], "Auto disagrees with the interpreter");
    assert_eq!(seen[0], seen[2], "Eager disagrees with the interpreter");
}

/// Every inline container path, each in a hot loop that must compile and
/// run without a single side exit (a function that silently failed to
/// compile, or kept leaving machine code, would pass the differential
/// tests while losing all the speed).
#[test]
fn every_inline_path_compiles_and_stays_native() {
    if !JitMode::available() || !JitMode::inline_containers() {
        return;
    }
    let src = r#"
struct P {
    x: float
    v: vec3
    n: int
}
enum E { A, B(int) }
var gi: [int] = [1, 2, 3, 4]
var gp: [P] = [P { x: 1.0, v: vec3(1.0, 2.0, 3.0), n: 1 }, P { x: 2.0, v: vec3(0.0, 1.0, 0.0), n: 2 }]
fn get_index(n: int) -> int { var xs: [int] = [1, 2, 3, 4]
 var s = 0
 for i in 0..n { s += xs[i & 3] }
 return s }
fn set_index(n: int) -> int { var xs: [float] = [1.0, 2.0, 3.0, 4.0]
 for i in 0..n { xs[i & 3] = float(i) }
 return int(xs[1]) }
fn get_index_field(n: int) -> float { var ps: [P] = [P { x: 1.0, v: vec3(1.0, 1.0, 1.0), n: 3 }]
 var s = 0.0
 for i in 0..n { s += ps[0].x + ps[0].v.y }
 return s }
fn set_index_field(n: int) -> float { var ps: [P] = [P { x: 1.0, v: vec3(1.0, 1.0, 1.0), n: 3 }]
 for i in 0..n { ps[0].x = float(i) }
 return ps[0].x }
fn get_global_index(n: int) -> int { var s = 0
 for i in 0..n { s += gi[i & 3] }
 return s }
fn global_fields(n: int) -> float { var s = 0.0
 for i in 0..n { s += gp[i & 1].x
 gp[i & 1].x = float(i) * 0.5 }
 return s }
fn get_field(n: int) -> float { var p = P { x: 2.0, v: vec3(1.0, 2.0, 3.0), n: 1 }
 var s = 0.0
 for i in 0..n { s += p.x * p.v.z }
 return s }
fn set_field(n: int) -> float { var p = P { x: 2.0, v: vec3(1.0, 2.0, 3.0), n: 1 }
 for i in 0..n { p.x = float(i) }
 return p.x }
fn array_len(n: int) -> int { var xs: [int] = [1, 2, 3]
 var s = 0
 for i in 0..n { s += xs.len() }
 return s }
fn get_tag(n: int) -> int { var e = E.B(3)
 var s = 0
 for i in 0..n { match e {
 A => s += 1
 B(k) => s += 2 } }
 return s }
fn for_each(n: int) -> float { var fs: [float] = [0.5, 1.5, 2.5]
 var s = 0.0
 for i in 0..n { for x in fs { s += x } }
 return s }
"#;
    for func in [
        "get_index",
        "set_index",
        "get_index_field",
        "set_index_field",
        "get_global_index",
        "global_fields",
        "get_field",
        "set_field",
        "array_len",
        "get_tag",
        "for_each",
    ] {
        let module = compile_ok(src);
        let want = run(
            &compile_ok(src),
            func,
            &[Value::Int(500)],
            JitMode::Off,
            1,
            &unlimited,
        );
        let got = run(
            &module,
            func,
            &[Value::Int(500)],
            JitMode::Eager,
            2,
            &unlimited,
        );
        assert_eq!(want[0], got[0], "{func}");
        let st = module.jit_stats();
        assert!(module.jit_is_compiled(func), "{func} not compiled: {st:?}");
        assert!(st.native_runs >= 2, "{func}: {st:?}");
        assert_eq!(st.side_exits, 0, "{func} left machine code: {st:?}");
        assert_eq!(st.translation_failures, 0, "{func}: {st:?}");
    }
}

// ---- Guard facts: guards passed once are not checked again ----

/// Shapes that try to make a reused guard fact wrong: two registers or a
/// global and a register naming one array, `a[i]`/`b[j]` with `i == j`,
/// callees and host functions changing the container between two
/// accesses, structs shared mid-loop (copy on write), index registers
/// redefined between accesses, whole-element stores followed by field
/// writes.
const FACTS: &str = r#"
struct P {
    x: float
    y: float
    n: int
}
var gp: [P] = []
fn mk(n: int) -> [P] {
    var a: [P] = []
    for k in 0..n { a.push(P { x: float(k), y: float(k) * 0.5, n: k }) }
    return a
}
fn bump_all(a: [P]) { for k in 0..a.len() { a[k].x += 1.0 } }
fn swap_ends(a: [P]) {
    if a.len() > 1 {
        let t = a[0]
        a[0] = a[a.len() - 1]
        a[a.len() - 1] = t
    }
}
fn shrink_p(a: [P]) { if a.len() > 0 { a.pop() } }
fn grow_p(a: [P]) { a.push(P { x: 9.0, y: 9.0, n: 9 }) }
fn alias(mode: int, n: int) -> str {
    var a = mk(n)
    var b = a
    var s = 0.0
    for i in 0..n {
        let j = (i * mode + mode) % n
        s += a[i].x + a[i].y
        b[j].x = s
        s += a[i].x * 2.0
        a[j].n = a[i].n + 1
        s += float(a[i].n) + b[i].y
        if mode == 3 and i == 2 { b = mk(n + 1) }
        if mode == 4 and i == 1 { bump_all(b) }
        if mode == 5 and i == 1 { shrink_p(b) }
        if mode == 6 { grow_p(a) }
        if mode == 7 and i % 2 == 1 { swap_ends(b) }
        s += a[i].x + b[i].x
    }
    return f"{s} {a.len()} {b.len()}"
}
fn global_alias(mode: int, n: int) -> str {
    gp = mk(n)
    var a = gp
    var s = 0.0
    for i in 0..n {
        s += gp[i].x
        a[i].x = float(i) * 3.0 + s
        s += gp[i].x
        gp[i].y = gp[i].x - a[i].y
        if mode == 1 and i == 2 { gp = mk(3) }
        if mode == 2 and i == 1 { grow_p(gp) }
        if mode == 3 and i == 1 { shrink_p(a) }
        s += a[i].y + gp[i].y
    }
    return f"{s} {gp.len()} {a.len()}"
}
fn cow(mode: int, n: int) -> str {
    var a = mk(n)
    var keep: [P] = []
    var s = 0.0
    for i in 0..n {
        a[i].x = float(i) + 0.25
        if mode == 1 or i % 3 == mode {
            let c = a[i]
            keep.push(c)
        }
        a[i].y = a[i].x * 2.0
        a[i].x += 1.0
        s += a[i].x + a[i].y
    }
    var t = 0.0
    for p in keep { t += p.x + p.y }
    return f"{s} {t} {keep.len()}"
}
fn regs(n: int) -> str {
    var s = 0.0
    var p = P { x: 1.0, y: 2.0, n: 3 }
    var hist: [P] = []
    for i in 0..n {
        p.x = p.x + 1.0
        p.y = p.x * 0.5
        if i % 2 == 0 {
            var q = p
            hist.push(q)
        }
        p.x = p.y + 3.0
        p.n += i
        s += p.x + p.y + float(p.n)
    }
    var t = 0.0
    for h in hist { t += h.x + h.y + float(h.n) }
    return f"{s} {t}"
}
fn index_moves(n: int) -> str {
    var a = mk(n)
    var s = 0.0
    var i = 0
    while i < n {
        s += a[i].x
        i += 1
        if i < n { s += a[i].x * 10.0 }
        a[i - 1].y = s
        s += a[i - 1].y * 0.001
    }
    return f"{s}"
}
fn whole(n: int) -> str {
    var a = mk(n)
    var s = 0.0
    for i in 0..n {
        let j = (i + 1) % n
        s += a[i].x + a[j].x
        a[j] = a[i]
        a[j].x += 0.5
        s += a[i].x + a[j].x + a[j].y
    }
    return f"{s}"
}
fn host_between(mode: int, n: int) -> str {
    var xs: [int] = []
    for k in 0..n { xs.push(k) }
    var ys = xs
    var s = 0
    for i in 0..n {
        s += xs[i]
        if mode == 1 and i == 2 { arrays.generalize(ys) }
        if mode == 2 and i == 3 { arrays.clear(ys) }
        if mode == 3 and i % 2 == 0 { arrays.grow(ys, i) }
        if mode == 4 and i == 1 { ys.pop() }
        s += xs[i] * 3
        ys[i] = s % 1000
        s += xs[i]
    }
    return f"{s} {xs}"
}
fn floats_between(n: int) -> str {
    var fs: [float] = []
    for k in 0..n { fs.push(float(k) * 0.5) }
    var s = 0.0
    for i in 0..n {
        s += fs[i]
        if i == 2 { arrays.devalue(fs) }
        s += fs[i] * 2.0
        fs[i] = s
    }
    return f"{s} {fs}"
}
fn bounds(i: int, n: int) -> str {
    var xs: [int] = []
    for k in 0..n { xs.push(k * 2) }
    var s = 0
    for r in 0..3 {
        s += xs[i] + xs[i]
        xs[i] = s + r
        s += xs[i]
    }
    return f"{s} {xs}"
}
"#;

#[test]
fn reused_guard_facts_match_the_interpreter() {
    let ok = |func: &str, args: &[Value]| same(FACTS, func, args, 3, &unlimited)[0].result.clone();
    let mut results = std::collections::BTreeSet::new();
    for mode in 0..8 {
        for n in [1, 2, 3, 5, 8] {
            results.insert(ok("alias", &[Value::Int(mode), Value::Int(n)]));
            results.insert(ok("global_alias", &[Value::Int(mode), Value::Int(n)]));
            results.insert(ok("cow", &[Value::Int(mode), Value::Int(n)]));
            results.insert(ok("host_between", &[Value::Int(mode), Value::Int(n)]));
        }
    }
    // Faults (out of bounds after a shrink) are among the outcomes too.
    assert!(
        results.iter().any(|r| r.starts_with("error")),
        "{results:?}"
    );
    assert!(results.len() > 60, "{results:?}");
    for n in [0, 1, 2, 7] {
        ok("regs", &[Value::Int(n)]);
        ok("index_moves", &[Value::Int(n)]);
        ok("whole", &[Value::Int(n)]);
        ok("floats_between", &[Value::Int(n)]);
    }
    for n in [0, 1, 4] {
        for i in [i64::MIN, -1, 0, 1, 3, 4, 5, i64::MAX] {
            ok("bounds", &[Value::Int(i), Value::Int(n)]);
        }
    }
    // Long enough for on-stack replacement into the loops in `Auto`.
    for (func, args) in [
        ("alias", vec![Value::Int(1), Value::Int(3000)]),
        ("cow", vec![Value::Int(2), Value::Int(3000)]),
        ("host_between", vec![Value::Int(3), Value::Int(3000)]),
    ] {
        same(FACTS, func, &args, 2, &unlimited);
    }
    if JitMode::available() {
        for func in [
            "alias",
            "global_alias",
            "cow",
            "regs",
            "whole",
            "host_between",
        ] {
            let module = compile_ok(FACTS);
            let args: &[Value] = if matches!(func, "regs" | "whole") {
                &[Value::Int(4)]
            } else {
                &[Value::Int(1), Value::Int(4)]
            };
            run(&module, func, args, JitMode::Eager, 2, &unlimited);
            assert!(
                module.jit_is_compiled(func),
                "{func}: {:?}",
                module.jit_stats()
            );
        }
    }
}

#[test]
fn reused_guard_facts_end_budgets_the_same_way() {
    for (func, args) in [
        ("alias", vec![Value::Int(1), Value::Int(4)]),
        ("alias", vec![Value::Int(5), Value::Int(4)]),
        ("global_alias", vec![Value::Int(1), Value::Int(4)]),
        ("cow", vec![Value::Int(1), Value::Int(4)]),
        ("whole", vec![Value::Int(3)]),
        ("host_between", vec![Value::Int(3), Value::Int(4)]),
    ] {
        let total = same(FACTS, func, &args, 1, &unlimited)[0].instructions;
        for budget in 1..=total + 1 {
            same(FACTS, func, &args, 1, &|c: &mut VmConfig| {
                c.instruction_budget = Some(budget);
            });
        }
        for bytes in (0..3000).step_by(97) {
            same(FACTS, func, &args, 1, &|c: &mut VmConfig| {
                c.max_allocation_bytes = Some(bytes);
            });
        }
    }
}

// ---- Facts across blocks, loop versions and hoisted guards ----

/// Loops the JIT compiles in two copies with their array guards (and,
/// for counted loops, their bounds checks) hoisted into a pre-header
/// (see "Loop versions" in `docs/spark/jit.md`), and the ways their
/// assumptions break: arrays mutated, replaced, re-kinded or borrowed by a
/// callee, the host or a store through an alias at the first, a middle
/// or the last iteration; bounds at and past the ends, negative and
/// `i64` extremes; stepped loops; `break`, `continue` and `return`;
/// nested `i + 1..n` loops; `while` loops entered at their test (often
/// running no iteration); a stale temporary array left in a register an
/// inner loop writes plain values to.
const HOIST: &str = r#"
struct Q {
    x: float
    n: int
}
var gxs: [int] = [1, 2, 3, 4, 5, 6, 7, 8]
var gfs: [float] = [0.5, 1.5, 2.5, 3.5]
var gqs: [Q] = [Q { x: 1.0, n: 1 }, Q { x: 2.0, n: 2 }, Q { x: 3.0, n: 3 }]
var ge: [float] = [0.0, 0.5, 1.0, 0.25]
fn mk(n: int) -> [int] {
    var xs: [int] = []
    for k in 0..n { xs.push(k * 3 + 1) }
    return xs
}
fn mutate(a: [int], how: int) {
    if how == 1 { a.push(9) }
    else if how == 2 { if a.len() > 0 { a.pop() } }
    else if how == 3 { a.clear() }
    else if how == 4 { arrays.generalize(a) }
    else if how == 5 { arrays.clear(a) }
    else if how == 6 { arrays.grow(a, 4) }
    else if how == 7 { gxs = [10, 20] }
    else if how == 8 { a[0] = a[0] + 100 }
}
fn read_sum(lo: int, hi: int, len: int) -> int {
    let xs = mk(len)
    var s = 0
    for i in lo..hi { s += xs[i] }
    return s
}
fn stepped(lo: int, hi: int, st: int, len: int) -> int {
    let xs = mk(len)
    var s = 0
    for i in lo..hi step st { s += xs[i] * i }
    return s
}
fn write_ranged(n: int, len: int) -> str {
    let xs = mk(len)
    for i in 0..n { xs[i] = xs[i] * 2 + i }
    return f"{xs}"
}
fn aliased(n: int) -> str {
    let xs = mk(n + 1)
    let ys = xs
    for i in 0..n { ys[i + 1] = xs[i] + ys[i] }
    for i in 0..n { ys[i] = xs[i] * 2 }
    var zs = xs
    zs = mk(3)
    for i in 0..3 { zs[i] = xs[i] + zs[i] }
    return f"{xs} {zs}"
}
fn floats(n: int) -> float {
    var fs: [float] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]
    var t = 0.0
    for i in 0..n { fs[i] = fs[i] * 0.5 + 1.0
 t += fs[i] }
    return t
}
fn fields(n: int) -> str {
    var qs: [Q] = [Q { x: 1.0, n: 1 }, Q { x: 2.0, n: 2 }, Q { x: 3.0, n: 3 }]
    let rs = qs
    var t = 0.0
    for i in 0..n { qs[i].x += 0.5
 rs[i].n += 1
 t += qs[i].x + float(rs[i].n) }
    var c = qs[0]
    for i in 0..n { qs[i].x = qs[i].x * 2.0 }
    return f"{t} {c.x} {qs[0].x} {qs[2].n}"
}
fn globals(n: int) -> str {
    var s = 0
    for i in 0..n { s += gxs[i] }
    var t = 0.0
    for i in 0..n { gfs[i] = gfs[i] + 1.0
 t += gqs[i % 3].x }
    return f"{s} {t} {gfs}"
}
fn ctrl(n: int, mode: int) -> int {
    let xs = mk(10)
    var s = 0
    for i in 0..n {
        if mode == 1 and i == 3 { break }
        if i % 2 == 0 { continue }
        if mode == 2 and i == 5 { return s * 1000 }
        s += xs[i]
    }
    return s
}
fn nested(n: int, len: int) -> int {
    let xs = mk(len)
    var s = 0
    for i in 0..n { for j in (i + 1)..n { s += xs[i] * xs[j] } }
    return s
}
fn chains(cells: int, n: int) -> int {
    var head: [int] = []
    var nxt: [int] = []
    var vals: [int] = []
    for c in 0..cells { head.push(-1) }
    for k in 0..n {
        let c = (k * 7) % (cells * 2 + 1)
        vals.push(k * k)
        if c < cells { nxt.push(head[c])
 head[c] = k } else { nxt.push(-1) }
    }
    var s = 0
    for c in 0..cells { var j = head[c]
 while j >= 0 { s += vals[j]
 j = nxt[j] } }
    return s
}
fn stale(n: int) -> float {
    let vals: [float] = [0.5, 1.5, 2.5, 3.5]
    let nx: [int] = [1, 2, 3, -1]
    var acc = 0.0
    for i in 0..n {
        if ge[i % 4] < 1.0 { ge[i % 4] = math.min(1.0, ge[i % 4] + 0.25) }
        for c in 0..2 {
            var j = c
            while j >= 0 { let d = vals[j] * 0.5
 let e = d * d + float(c)
 acc += e
 j = nx[j] }
        }
    }
    return acc
}
fn callee(how: int, at: int, n: int, len: int) -> str {
    let xs = mk(len)
    var s = 0
    for i in 0..n {
        if i == at { mutate(xs, how) }
        s += xs[i]
    }
    return f"{s} {xs.len()} {gxs.len()}"
}
fn store_then_read(at: int, n: int) -> str {
    let xs = mk(n)
    let ys = xs
    var s = 0
    for i in 0..n {
        if i == at { ys[i] = -50 }
        s += xs[i]
    }
    return f"{s}"
}
fn carried(n: int) -> int {
    let xs = mk(8)
    var s = 0
    for i in 0..n {
        s += xs[i & 7]
        if s > 50 { s -= xs[(i + 1) & 7] } else { s += xs[i & 3] }
        for k in 0..2 { s += k }
    }
    return s
}
fn host_borrowed(n: int) -> int {
    var s = 0
    for i in 0..n { s += gxs[i % 8] }
    for i in 0..n { gxs[i] = gxs[i] + 1 }
    return s
}
"#;

#[test]
fn hoisted_loops_match_the_interpreter() {
    let ok = |func: &str, args: &[i64]| {
        let args: Vec<Value> = args.iter().map(|&a| Value::Int(a)).collect();
        same(HOIST, func, &args, 3, &unlimited)[0].result.clone()
    };
    let mut results = std::collections::BTreeSet::new();
    let ends = [
        i64::MIN,
        i64::MIN + 1,
        -1,
        0,
        1,
        4,
        5,
        6,
        i64::MAX - 1,
        i64::MAX,
    ];
    for lo in ends {
        for hi in ends {
            for len in [0, 5] {
                results.insert(ok("read_sum", &[lo, hi, len]));
            }
        }
    }
    for (lo, hi) in [
        (0, 5),
        (1, 6),
        (-2, 5),
        (0, 4),
        (4, 0),
        (i64::MAX - 3, i64::MAX),
    ] {
        for st in [1, 2, 3, -1, -2, i64::MAX] {
            results.insert(ok("stepped", &[lo, hi, st, 5]));
            results.insert(ok("stepped", &[hi, lo, st, 5]));
        }
    }
    for n in [0, 1, 3, 5, 6] {
        results.insert(ok("write_ranged", &[n, 5]));
        results.insert(ok("aliased", &[n]));
        results.insert(ok("floats", &[n]));
        results.insert(ok("fields", &[n.min(4)]));
        results.insert(ok("globals", &[n]));
        results.insert(ok("nested", &[n, 5]));
        results.insert(ok("chains", &[n, 2 * n + 1]));
        results.insert(ok("stale", &[n]));
        results.insert(ok("carried", &[n * 3]));
        for mode in 0..3 {
            results.insert(ok("ctrl", &[n * 2, mode]));
        }
    }
    for how in 0..9 {
        for at in [0, 2, 4, 9] {
            results.insert(ok("callee", &[how, at, 5, 5]));
        }
    }
    for at in [-1, 0, 2, 4] {
        results.insert(ok("store_then_read", &[at, 5]));
    }
    // Faults (out of bounds, storage changed by the host) are among the
    // outcomes too.
    assert!(
        results.iter().any(|r| r.contains("out of bounds")),
        "{results:?}"
    );
    assert!(results.len() > 60, "{} results: {results:?}", results.len());
    // Long enough for on-stack replacement into the loops in `Auto`, at
    // the iteration its thresholds pick.
    for (func, args) in [
        ("read_sum", vec![0, 3000, 3000]),
        ("read_sum", vec![0, 3001, 3000]),
        ("write_ranged", vec![3000, 3000]),
        ("nested", vec![120, 120]),
        ("chains", vec![300, 3000]),
        ("stale", vec![1500]),
        ("callee", vec![2, 2500, 3000, 3000]),
    ] {
        let args: Vec<Value> = args.into_iter().map(Value::Int).collect();
        same(HOIST, func, &args, 2, &unlimited);
    }
}

/// The hoisted copy runs where its guards hold, the plain copy where one
/// fails, and neither leaves machine code early: entries, fallbacks and
/// side exits are counted.
#[test]
fn hoisted_loops_run_hoisted_and_fall_back_without_exits() {
    // (Hoisting is about inline container code.)
    if !JitMode::available() || !JitMode::inline_containers() {
        return;
    }
    let stats = |func: &str, args: &[i64], calls: usize| {
        let module = compile_ok(HOIST);
        let args: Vec<Value> = args.iter().map(|&a| Value::Int(a)).collect();
        let out = run(&module, func, &args, JitMode::Eager, calls, &unlimited);
        assert!(
            module.jit_is_compiled(func),
            "{func}: {:?}",
            module.jit_stats()
        );
        (out[0].result.clone(), module.jit_stats())
    };
    for (func, args) in [
        ("read_sum", vec![0, 5, 5]),
        ("stepped", vec![0, 5, 2, 5]),
        ("write_ranged", vec![5, 5]),
        ("aliased", vec![5]),
        ("floats", vec![6]),
        ("fields", vec![3]),
        ("globals", vec![4]),
        ("nested", vec![5, 5]),
        ("chains", vec![4, 9]),
        ("stale", vec![8]),
    ] {
        let (r, st) = stats(func, &args, 2);
        assert!(r.starts_with("ok: "), "{func}: {r}");
        if !aot_mode() {
            assert!(st.hoisted_loops > 0, "{func}: {st:?}");
            assert!(st.hoisted_entries > 0, "{func}: {st:?}");
        }
        assert_eq!(st.loop_fallbacks, 0, "{func}: {st:?}");
        assert_eq!(st.side_exits, 0, "{func}: {st:?}");
    }
    if aot_mode() {
        // (Loop versions and facts are the JIT's own: the rest checks
        // them, but a stale temporary must not cost side exits here
        // either.)
        let (_, st) = stats("stale", &[40], 3);
        assert_eq!(st.side_exits, 0, "{st:?}");
        return;
    }
    // Facts flow across blocks (the reads of `xs` after the first, in a
    // loop that is not versioned).
    let (r, st) = stats("carried", &[20], 1);
    assert!(r.starts_with("ok: ") && st.facts_carried > 0, "{r} {st:?}");
    // A range check that fails selects the plain copy, which faults at
    // the same iteration as the interpreter (a side exit, not a soft one).
    let (r, st) = stats("read_sum", &[0, 6, 5], 1);
    assert!(r.contains("out of bounds"), "{r}");
    assert!(st.loop_fallbacks > 0 && st.hoisted_entries == 0, "{st:?}");
    let (r, st) = stats("read_sum", &[-1, 3, 5], 1);
    assert!(r.contains("out of bounds"), "{r}");
    assert!(st.loop_fallbacks > 0, "{st:?}");
    // The stale temporary array is dropped on the way into the inner
    // loop (no side exit), and the plain copy is not needed.
    let (_, st) = stats("stale", &[40], 3);
    assert_eq!(st.side_exits, 0, "{st:?}");
}

/// An array the host holds borrowed fails the pre-header's check: the
/// plain copy runs and fails exactly where the interpreter does.
#[test]
fn hoisted_loops_over_arrays_borrowed_by_the_host_fail_the_same_way() {
    let mut seen = Vec::new();
    for mode in MODES {
        let module = compile_ok(HOIST);
        let mut vm = Vm::new();
        vm.config_mut().jit = mode;
        let mut world = World::new();
        let mut inst = Instance::new(Rc::clone(&module), SELF);
        inst.init_globals(&mut vm, &mut world).unwrap();
        let mut out = Vec::new();
        let call = |inst: &mut Instance<World>, vm: &mut Vm, world: &mut World| match inst.call(
            vm,
            "host_borrowed",
            &[Value::Int(8)],
            world,
        ) {
            Ok(v) => format!("ok: {v:?} {}", vm.last_instruction_count()),
            Err(e) => format!("error: {e} {}", vm.last_instruction_count()),
        };
        for _ in 0..3 {
            out.push(call(&mut inst, &mut vm, &mut world));
        }
        let Some(Value::Array(a)) = inst.get_global("gxs").cloned() else {
            panic!("gxs is not an array");
        };
        {
            let _shared = a.borrow();
            out.push(call(&mut inst, &mut vm, &mut world));
        }
        {
            let _exclusive = a.borrow_mut();
            out.push(call(&mut inst, &mut vm, &mut world));
        }
        out.push(call(&mut inst, &mut vm, &mut world));
        if mode == JitMode::Eager
            && JitMode::available()
            && JitMode::inline_containers()
            && !aot_mode()
        {
            let st = module.jit_stats();
            assert!(st.loop_fallbacks > 0 && st.hoisted_entries > 0, "{st:?}");
        }
        seen.push(out);
    }
    assert!(seen[0][3].contains("borrowed by the host"), "{:?}", seen[0]);
    assert!(seen[0][4].contains("borrowed by the host"), "{:?}", seen[0]);
    assert!(seen[0][5].starts_with("ok: "), "{:?}", seen[0]);
    assert_eq!(seen[0], seen[1], "Auto disagrees with the interpreter");
    assert_eq!(seen[0], seen[2], "Eager disagrees with the interpreter");
}

#[test]
fn hoisted_loops_end_budgets_the_same_way() {
    for (func, args) in [
        ("read_sum", vec![0, 5, 5]),
        ("write_ranged", vec![5, 5]),
        ("fields", vec![3]),
        ("chains", vec![3, 7]),
        ("stale", vec![4]),
        ("callee", vec![2, 2, 5, 5]),
    ] {
        let args: Vec<Value> = args.into_iter().map(Value::Int).collect();
        let total = same(HOIST, func, &args, 1, &unlimited)[0].instructions;
        for budget in 1..=total + 1 {
            same(HOIST, func, &args, 1, &|c: &mut VmConfig| {
                c.instruction_budget = Some(budget);
            });
        }
        for bytes in (0..2000).step_by(61) {
            same(HOIST, func, &args, 1, &|c: &mut VmConfig| {
                c.max_allocation_bytes = Some(bytes);
            });
        }
    }
}

/// `n` innermost loops, each with hoisted guards: code grows linearly
/// with the number of versioned loops, and the per-function bound stops
/// versioning (each copy doubles a loop's code once) at a fixed total.
fn many_loops(n: usize, body: usize) -> String {
    let mut f = vec![
        "fn f(m: int) -> int {".to_string(),
        "    var xs: [int] = [1, 2, 3, 4, 5, 6, 7, 8]".to_string(),
        "    var s = 0".to_string(),
    ];
    for l in 0..n {
        let line = (0..body)
            .map(|b| format!("s += xs[i] * {}", l * body + b + 1))
            .collect::<Vec<_>>()
            .join("\n ");
        f.push(format!("    for i in 0..m {{ {line} }}"));
    }
    f.push("    return s\n}".to_string());
    f.push("fn main() -> int { return f(8) }".to_string());
    f.join("\n")
}

#[test]
fn versioned_loops_cost_linear_code() {
    // (Ahead-of-time code compiles everything up front, see `aot_mode`.)
    if !JitMode::available() || !JitMode::inline_containers() || aot_mode() {
        return;
    }
    let size = |n: usize, body: usize| {
        let src = many_loops(n, body);
        let module = compile_ok(&src);
        let out = run(&module, "main", &[], JitMode::Eager, 1, &unlimited);
        assert!(out[0].result.starts_with("ok: "), "{}", out[0].result);
        assert!(module.jit_is_compiled("f"), "{n}: {:?}", module.jit_stats());
        let st = module.jit_stats();
        (st.code_bytes, st.ir_instructions, st.versioned_loops)
    };
    same(&many_loops(3, 2), "main", &[], 1, &unlimited);
    // Up to the IR limit every loop is versioned, at a constant cost per
    // loop: doubling the loops doubles the code.
    let (b4, i4, v4) = size(4, 8);
    let (b8, i8, v8) = size(8, 8);
    let (b16, i16, v16) = size(16, 8);
    let what = format!(
        "{b4} -> {b8} -> {b16} bytes, {i4} -> {i8} -> {i16} IR, {v4} -> {v8} -> {v16} versioned"
    );
    assert_eq!((v4, v8, v16), (4, 8, 16), "{what}");
    assert!(b16 - b8 <= (b8 - b4) * 5 / 2 + 1024, "{what}");
    // Past it, the function is compiled once more without versioning
    // (the first attempt stopped at the limit): not refused, and its code
    // stays within the same linear bound.
    let (b32, i32, v32) = size(32, 8);
    assert_eq!(v32, 0, "{what}; 32 loops: {b32} bytes, {i32} IR");
    assert!(b32 <= b16 * 5 / 2 + 2048, "{what}; 32 loops: {b32} bytes");
}

/// Facts the JIT relies on (`docs/spark/jit.md`, "What the JIT relies
/// on"), checked in the sources so that a change that breaks one fails
/// here and points at the reasoning to redo: no weak references (a
/// struct's weak count is always the one of `Rc::new`, and `make_mut`
/// leaves the stored-to struct unique); no `Value` variant whose drop
/// could run code (drops of stale values happen early, see "Dropping
/// dead values early"); reference counts read only to decide a copy on
/// write, at the sites listed.
#[test]
fn the_sources_keep_what_the_jit_relies_on() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    let mut dirs = vec![root.clone()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "rs") {
                files.push(p);
            }
        }
    }
    files.sort();
    let mut counts: Vec<(String, &str)> = Vec::new();
    for p in &files {
        let rel = p
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(p).unwrap();
        for line in text.lines() {
            let code = line.split("//").next().unwrap_or("");
            for pat in [
                "Rc::downgrade",
                "Weak<",
                "Weak::",
                "strong_count",
                "weak_count",
                "Rc::get_mut",
                "Rc::make_mut",
                "Rc::try_unwrap",
                "Rc::into_inner",
                "Drop for",
            ] {
                if code.contains(pat) {
                    counts.push((rel.clone(), pat));
                }
            }
        }
    }
    let allowed = |file: &str, pat: &str| match pat {
        // The layout probe checks the reference-count words it reads.
        "Rc::downgrade" | "Weak<" | "Weak::" => file == "jit/layout.rs",
        // Copy on write of structs (and tests of it).
        "strong_count" => matches!(file, "vm.rs" | "jit/step.rs" | "jit/layout.rs"),
        "Rc::get_mut" => matches!(file, "value.rs" | "vm/fast.rs" | "jit/layout.rs"),
        // The JIT's own state, not a script value.
        "Drop for" => file == "jit/mod.rs",
        _ => false,
    };
    let bad: Vec<_> = counts.iter().filter(|(f, p)| !allowed(f, p)).collect();
    assert!(
        bad.is_empty(),
        "new uses that the JIT's invariants do not cover (see docs/spark/jit.md, \
         \"What the JIT relies on\"): {bad:?}"
    );
    // The `Value` variants: a new one must be checked against the same
    // invariants (its drop runs no code, its tag, its layout).
    let value = std::fs::read_to_string(root.join("value.rs")).unwrap();
    let start = value.find("pub enum Value {").unwrap();
    let body = &value[start..start + value[start..].find("\n}").unwrap()];
    let variants: Vec<&str> = body
        .lines()
        .skip(1)
        .map(str::trim)
        .filter(|l| !l.starts_with("//") && !l.starts_with('#') && !l.is_empty())
        .map(|l| l.split(['(', ',', ' ']).next().unwrap_or(""))
        .collect();
    assert_eq!(
        variants,
        [
            "Unit", "Bool", "Int", "Float", "Vec2", "Vec3", "Quat", "Entity", "Str", "Array",
            "Map", "Struct", "Enum"
        ],
        "a new Value variant: check it against docs/spark/jit.md (\"What the JIT relies on\")"
    );
}

// ---- Randomized differential testing, containers and control flow ----

/// Expression and statement generator for [`rich_program`]: structs with
/// `mut fn`s, arrays of every plain kind and of structs, enums with
/// `match`, maps, `while` with `break`/`continue`, vectors and
/// quaternions, globals changed by callees, recursion.
struct Rich<'a>(&'a mut Rng);

impl Rich<'_> {
    fn int(&mut self, d: u32) -> String {
        let leaves = [
            "a",
            "b",
            "i",
            "n",
            "gi",
            "acc",
            "3",
            "-1",
            "7",
            "0",
            "xs[i & 3]",
            "p.k",
            "sum2(a, i)",
            "ps[i & 1].k",
            "ys.len()",
            "cnt[\"k\"]",
            "us[i % 5]",
            "items.len()",
        ];
        if d == 0 || self.0.below(10) < 3 {
            return self.0.pick(&leaves).to_string();
        }
        let (x, y) = (self.int(d - 1), self.int(d - 1));
        match self.0.below(14) {
            0 => format!("({x} + {y})"),
            1 => format!("({x} - {y})"),
            2 => format!("({x} * {y})"),
            3 => format!("({x} / ({y} | 1))"),
            4 => format!("({x} % ({y} | 1))"),
            5 => format!("({x} >> ({y} & 63))"),
            6 => format!("({x} << ({y} & 15))"),
            7 => format!("math.max({x}, {y})"),
            8 => format!("math.clamp({x}, -5, {y})"),
            9 => format!("int({})", self.float(d - 1)),
            10 => format!("rec({x} & 7, {y})"),
            11 => format!("({x} ^ {y})"),
            12 => format!("ys[math.abs({x}) % math.max(ys.len(), 1)]"),
            _ => format!("math.abs({x})"),
        }
    }

    fn float(&mut self, d: u32) -> String {
        let leaves = [
            "f",
            "gf",
            "0.5",
            "-0.0",
            "1e300",
            "float(i)",
            "v.x",
            "v.z",
            "q.w",
            "p.x",
            "(gf / 0.0)",
            "ps[i & 1].x",
            "fs[i % 3]",
            "vs[i & 1].y",
            "items[0].x",
        ];
        if d == 0 || self.0.below(10) < 3 {
            return self.0.pick(&leaves).to_string();
        }
        let (x, y) = (self.float(d - 1), self.float(d - 1));
        match self.0.below(12) {
            0 => format!("({x} + {y})"),
            1 => format!("({x} - {y})"),
            2 => format!("({x} * {y})"),
            3 => format!("({x} / {y})"),
            4 => format!("({x} % {y})"),
            5 => format!("math.clamp({x}, {y}, 2.0)"),
            6 => format!("math.floor({x})"),
            7 => format!("math.sqrt({x})"),
            8 => format!("vec3({x}, {y}, 1.0).length()"),
            9 => format!("vec2({x}, 1.0).dot(vec2({y}, 2.0))"),
            10 => format!("math.min({x}, {y})"),
            _ => format!("fget({x})"),
        }
    }

    fn cond(&mut self) -> String {
        let (x, y) = (self.float(1), self.float(1));
        match self.0.below(9) {
            0 => format!("{x} < {y}"),
            1 => format!("not ({x} <= {y})"),
            2 => format!("{x} == {y}"),
            3 => format!("{} < {}", self.int(1), self.int(1)),
            4 => format!("{} == {}", self.int(1), self.int(1)),
            5 => "gb".to_string(),
            6 => format!("(gb and {x} > 0.5)"),
            7 => "bs[i & 1]".to_string(),
            _ => format!("{x} >= 1.0"),
        }
    }

    fn stmt(&mut self, d: u32) -> String {
        let r = self.0.below(51);
        match r {
            0 | 1 => format!("acc = {}", self.int(3)),
            2 => format!("f = {}", self.float(3)),
            3 => format!("v = v * {} + vec3({}, 0.5, -1.0)", self.float(1), self.float(1)),
            4 => format!("v.y = {}", self.float(2)),
            5 => format!("xs[{} & 3] = {}", self.int(1), self.int(2)),
            6 => format!("gi = gi + {}", self.int(2)),
            7 => format!("gb = {}", self.cond()),
            8 if d > 0 => format!(
                "if {} {{ {} }} else {{ {} }}",
                self.cond(),
                self.stmt(d - 1),
                self.stmt(d - 1)
            ),
            9 if d > 0 => format!(
                "for k in {}..{} step {} {{ {}\n if k > 40 or k < -40 {{ break }} }}",
                self.int(1),
                self.int(1),
                self.0.pick(&["1", "2", "-1", "-3"]),
                self.stmt(d - 1)
            ),
            10 => format!("p.bump({})", self.int(1)),
            11 => format!("ps[i & 1].x += {}", self.float(1)),
            12 => format!("q = q * quat.from_euler({}, 0.1, 0.2)", self.float(1)),
            13 if d > 0 => "match sh(i) {\n Dot => acc += 1\n Circle(rr) => f += rr\n Rect(w, h) => acc += int(w * h) }".to_string(),
            14 if d > 0 => format!(
                "var w = 0\n while w < 3 {{ w += 1\n if {} {{ continue }}\n {} }}",
                self.cond(),
                self.stmt(d - 1)
            ),
            15 => format!("ys.push({})", self.int(1)),
            16 => "if ys.len() > 6 { ys.pop() }".to_string(),
            17 => "if ys.len() > 9 { ys.clear() }".to_string(),
            18 => format!("fs[{} & 1] = {}", self.int(1), self.float(1)),
            19 => format!("vs[i & 1] = vs[(i + 1) & 1] + vec3({}, 0.0, 1.0)", self.float(1)),
            20 => format!("cnt[\"k\"] = cnt[\"k\"] + {}", self.int(1)),
            21 => format!("items.push(It {{ x: {}, name: str(i) }})", self.float(1)),
            22 => "if items.len() > 5 { items.remove(0) }".to_string(),
            23 => format!("items[i % items.len()].x = {}", self.float(1)),
            24 if d > 0 => format!(
                "for it in items {{ f += it.x\n acc += it.name.len()\n if {} {{ break }} }}",
                self.cond()
            ),
            25 => "var c = ps[i & 1]\n c.k += 1\n p = P { x: c.x, k: c.k }".to_string(),
            26 => format!("bs[i & 1] = {}", self.cond()),
            27 => format!("us[i % 5] = {}", self.int(1)),
            // Inline `for` loops over arrays the body or a callee mutates.
            28 if d > 0 => format!(
                "for y in ys {{ acc += y\n if {} {{ ys.push(y & 7) }}\n if ys.len() > 12 {{ break }} }}",
                self.cond()
            ),
            29 if d > 0 => format!(
                "for y in fs {{ f += y\n fs[i & 1] = y * {}\n if {} {{ continue }}\n {} }}",
                self.float(1),
                self.cond(),
                self.stmt(d - 1)
            ),
            30 if d > 0 => format!(
                "for y in us {{ acc += y\n if {} {{ acc += sum2(y, i) }} }}",
                self.cond()
            ),
            31 if d > 0 => format!(
                "for y in vs {{ v = v + y\n if {} {{ vs = [y, v] }} }}",
                self.cond()
            ),
            // Aliases: `pw` is `pz`, `al` is the global `ps` (until a
            // statement rebinds one of them), indices may be equal.
            32 => format!(
                "pz[i & 1].x = pw[{} & 1].x + {}",
                self.int(1),
                self.float(1)
            ),
            33 => format!(
                "f += pz[{} & 1].x + pw[i & 1].x\n pw[{} & 1].k += 1\n acc += pz[i & 1].k",
                self.int(1),
                self.int(1)
            ),
            34 => format!("al[i & 1].x = {}\n f += ps[i & 1].x", self.float(1)),
            35 => "var c2 = pz[i & 1]\n pz[i & 1].k += 1\n acc += c2.k + pw[i & 1].k".to_string(),
            36 => format!(
                "if {} {{ pw = [P {{ x: 2.0, k: 5 }}, P {{ x: f, k: acc & 7 }}] }}",
                self.cond()
            ),
            37 => format!(
                "if {} {{ ps = [P {{ x: 0.25, k: 1 }}, P {{ x: f, k: 3 }}] }}",
                self.cond()
            ),
            38 => format!(
                "pz[i & 1] = pw[(i + 1) & 1]\n pz[i & 1].x += {}",
                self.float(1)
            ),
            39 => format!("ps[i & 1].bump({})\n f += al[i & 1].x", self.int(1)),
            // Field stores in a row whose first may copy on write (the
            // element or register struct is shared), then reads: the
            // stored-to struct's facts survive the slow path.
            40 => format!(
                "if i >= 0 {{ var c3 = pz[i & 1]\n pz[i & 1].x = {}\n pz[i & 1].k = pz[i & 1].k + 1\n f += pz[i & 1].x + c3.x + pw[i & 1].x }}",
                self.float(1)
            ),
            41 => format!(
                "if i >= 0 {{ var r3 = p\n r3.x = {}\n r3.k = r3.k + 1\n f += r3.x + p.x\n acc += r3.k }}",
                self.float(1)
            ),
            42 => format!(
                "ps[i & 1].x = {}\n al[(i + 1) & 1].k += 1\n ps[i & 1].k += 1\n f += ps[i & 1].x + al[i & 1].x",
                self.float(1)
            ),
            // Innermost loops without calls, which the JIT versions and
            // hoists guards out of (see "Loop versions" in
            // `docs/spark/jit.md`): counted loops indexed by their
            // counter (one range check), with bounds that may be out of
            // range (a fault at the same iteration), stores, aliases
            // (`pw` is `pz`, `al` is `ps`), nested `k + 1..`, `while`
            // loops over chains (entered at their test, often running no
            // iteration).
            43 => format!(
                "for k in {}..{} {{ acc += us[k] }}",
                self.0.pick(&["0", "1", "-1", "2"]),
                self.0.pick(&["us.len()", "3", "5", "6", "(i & 7)"])
            ),
            44 => format!(
                "for k in 0..fs.len() {{ fs[k] = fs[k] * 0.5 + {} }}",
                self.float(1)
            ),
            45 => format!(
                "for k in 0..pz.len() {{ pz[k].x += {}\n acc += pw[k].k }}",
                self.float(1)
            ),
            46 => "for k in 0..us.len() { for m in (k + 1)..us.len() { acc += us[k] * us[m] } }"
                .to_string(),
            47 => format!(
                "var j = ({}) % 5\n while j >= 0 {{ acc += us[j]\n j = j - 2 }}",
                self.int(1)
            ),
            48 => format!(
                "for k in 0..us.len() step {} {{ us[k] = us[k] + {} }}",
                self.0.pick(&["1", "2", "3"]),
                self.int(1)
            ),
            49 => "for k in 0..al.len() { al[k].k += 1\n f += ps[k].x }".to_string(),
            50 => format!(
                "for k in 0..xs.len() {{ if {} {{ break }}\n if xs[k] < 0 {{ continue }}\n acc += xs[k] }}",
                self.cond()
            ),
            _ => format!("acc += {}", self.int(2)),
        }
    }
}

fn rich_program(seed: u64) -> String {
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut g = Rich(&mut r);
    let n = 3 + g.0.below(7);
    let body = (0..n)
        .map(|_| format!("        {}\n", g.stmt(2)))
        .collect::<String>();
    format!(
        r#"
enum Shape {{ Dot, Circle(float), Rect(float, float) }}
struct P {{
    x: float
    k: int
    mut fn bump(d: int) {{ this.k += d
 this.x = this.x * 0.5 + float(d) }}
}}
struct It {{
    x: float
    name: str
}}
var gi = 1
var gf = 0.25
var gb = false
var ps: [P] = [P {{ x: 1.0, k: 2 }}, P {{ x: 3.0, k: 4 }}]
var fs: [float] = [1.0, -0.0, 3.0]
var cnt: {{str: int}} = {{"k": 1}}
var us: [int] = [5, 4, 3, 2, 1]
fn sh(i: int) -> Shape {{
    if i % 3 == 0 {{ return Shape.Dot }}
    if i % 3 == 1 {{ return Shape.Circle(float(i)) }}
    return Shape.Rect(1.5, float(i))
}}
fn fget(x: float) -> float {{ gf = gf + 1.0
 return x * 0.5 }}
fn sum2(a: int, b: int) -> int {{ gi += 1
 us[b % 5] = a
 return a + b }}
fn rec(d: int, x: int) -> int {{
    if d <= 0 {{ return x }}
    return rec(d - 1, x * 3 + d) % 1000003
}}
fn run(a: int, b: int, n: int) -> str {{
    var acc = 0
    var f = 0.5
    var v = vec3(1.0, 2.0, 3.0)
    var q = quat.from_euler(0.1, 0.2, 0.3)
    var xs: [int] = [1, 2, 3, 4]
    var ys: [int] = []
    var bs: [bool] = [true, false]
    var vs: [vec3] = [vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0)]
    var items: [It] = [It {{ x: 0.5, name: "a" }}]
    var p = P {{ x: 0.5, k: 1 }}
    var pz: [P] = [P {{ x: 1.5, k: 6 }}, P {{ x: -2.0, k: 7 }}]
    var pw = pz
    var al = ps
    for i in 0..n {{
{body}    }}
    return f"{{pz[0].x}} {{pz[1].k}} {{pw[0].x}} {{pw[1].k}} {{al[1].x}} {{acc}} {{f}} {{v}} {{q}} {{xs}} {{ys}} {{bs}} {{vs}} {{items.len()}} {{p.x}} {{p.k}} {{gi}} {{gf}} {{gb}} {{ps[0].x}} {{ps[1].k}} {{fs}} {{us}} {{cnt}}"
}}"#
    )
}

#[test]
fn random_container_programs_agree_in_every_mode() {
    let seeds = std::env::var("SPARK_JIT_FUZZ_SEEDS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(120);
    let mut compiled = 0;
    for seed in 0..seeds {
        let src = rich_program(seed);
        let (reg, _) = registry();
        if let Err(d) = spark::compile(&src, "test.spark", &reg) {
            if seed < 3 {
                eprintln!("seed {seed} rejected: {d:?}\n{src}");
            }
            continue;
        }
        compiled += 1;
        for (a, b, n) in [(3, 5, 30), (-7, 2, 300)] {
            let args = [Value::Int(a), Value::Int(b), Value::Int(n)];
            same(&src, "run", &args, 2, &unlimited);
            same(&src, "run", &args, 1, &|c: &mut VmConfig| {
                c.instruction_budget = Some(1 + seed * 53 % 4000)
            });
            same(&src, "run", &args, 1, &|c: &mut VmConfig| {
                c.max_allocation_bytes = Some(seed * 97 % 6000)
            });
        }
    }
    assert!(
        compiled * 10 >= seeds * 9,
        "only {compiled} of {seeds} random programs compiled"
    );
}

#[test]
fn math_builtins_called_from_machine_code_give_the_same_bits() {
    let src = r#"
fn math_all(a: float, b: float) -> str {
    var out = ""
    var s = 0.0
    var x = a
    for i in 0..20 {
        let r = [math.sin(x), math.cos(x), math.tan(x), math.asin(x), math.acos(x),
            math.atan(x), math.round(x), math.exp(x), math.ln(x), math.log10(x),
            math.sign(x), math.radians(x), math.degrees(x), math.atan2(x, b),
            math.pow(x, b), math.min(x, b), math.max(x, b), math.min(b, x), math.max(b, x)]
        for v in r { s += v
 if i == 0 { out = out + " " + str(v) + " " + str(1.0 / v) } }
        x = x * -1.5 + b
    }
    return out + " " + str(s)
}"#;
    let specials = [
        0.0,
        -0.0,
        0.5,
        -0.5,
        2.5,
        -3.5,
        1e308,
        -1e-308,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ];
    for a in specials {
        for b in [0.0, -0.0, 1.5, f64::NAN, -2.0] {
            same(
                src,
                "math_all",
                &[Value::Float(a), Value::Float(b)],
                2,
                &unlimited,
            );
        }
    }
}

// ---- calls from machine code to functions without machine code ----

/// A dead branch of more than the JIT's per-function instruction limit:
/// a function starting with it is never compiled, so machine code calling
/// it runs it in the interpreter, nested.
fn uncompilable(cond: &str) -> String {
    let mut s = format!("    if {cond} {{\n        var zz = 0\n");
    for _ in 0..4100 {
        s.push_str("        zz += 1\n");
    }
    s.push_str("        calls += zz\n    }\n");
    s
}

fn nested_program() -> String {
    let pad = |v: &str| uncompilable(&format!("{v} == -987654321"));
    format!(
        r#"
struct S {{
    x: float
    tags: [str]
    mut fn bump(d: float) {{
{bump_pad}        this.x += d
        this.tags.push("b")
    }}
}}
var gs: [S] = [S {{ x: 1.0 }}, S {{ x: 2.0 }}]
var calls = 0
fn fast(a: int) -> float {{
    var t = 0.0
    for i in 0..a % 7 {{ t += float(i) }}
    return t
}}
fn slow_add(a: int, b: float, s: S, xs: [int]) -> float {{
{pa}    calls += 1
    var ys = xs
    ys.push(a)
    gs[0].x += b
    var t = s
    t.x += 1.0
    return t.x + b + float(ys.len()) + fast(a)
}}
fn slow_rec(n: int, w: float) -> int {{
{pn}    if n <= 0 {{ return 0 }}
    let a = w + 1.0
    let b = a * 2.0
    let c = b - w
    return slow_rec(n - 1, c * 0.5) + 1
}}
fn slow_str(n: int) -> str {{
{pn}    return "s" + str(n)
}}
fn slow_unit(n: int) {{
{pn}    calls += n
}}
fn back(n: int) -> int {{
    var t = 0
    for i in 0..n {{ t += i }}
    if n == 9 {{ world.fail("deep boom") }}
    return t + slow_leaf(n)
}}
fn slow_leaf(n: int) -> int {{
{pn}    if n == 7 {{ return 1 / (n - 7) }}
    return n * 2
}}
fn slow_mid(n: int) -> int {{
{pn}    return back(n) + 1
}}
fn main(n: int) -> str {{
    var acc = 0.0
    var xs: [int] = [1, 2]
    var p = S {{ x: 0.5 }}
    var k = 0
    var s = ""
    for i in 0..n {{
        acc += slow_add(i, 0.5, p, xs)
        p.bump(1.0)
        gs[1].bump(0.25)
        k += slow_rec(i % 40, acc)
        if i % 10 == 0 {{ s = slow_str(i) }}
        slow_unit(i)
        k += slow_mid(i % 6)
    }}
    return f"{{acc}} {{k}} {{s}} {{p.x}} {{p.tags.len()}} {{xs}} {{gs[0].x}} {{gs[1].x}} {{gs[1].tags.len()}} {{calls}}"
}}
fn hot(n: int) -> float {{
    var acc = 0.0
    var xs: [int] = [1, 2]
    let p = S {{ x: 0.5 }}
    for i in 0..n {{
        for k in 0..30 {{
            acc += float(k * i % 7) * 0.5
            acc = acc * 0.999 + float(k) * 0.25
            acc -= float(k * 3 % 5) * 0.125
            acc = acc * 1.0001 - 0.5
        }}
        acc += slow_add(i, 0.5, p, xs)
    }}
    return acc
}}
fn deep_rec(n: int) -> int {{
    var t = 0
    for i in 0..3 {{ t += i }}
    return t + slow_rec(n, 0.5)
}}
fn faults(n: int) -> int {{
    var t = 0
    for i in 0..n {{ t += slow_mid(i) }}
    return t
}}
fn recurse_slow(n: int) -> int {{
    var t = 0
    for i in 0..2 {{ t += i }}
    return slow_rec(n, 1.0) + t
}}
"#,
        bump_pad = uncompilable("d == -987654321.0"),
        pa = pad("a"),
        pn = pad("n"),
    )
}

#[test]
fn native_calls_to_interpreted_functions_stay_in_machine_code() {
    if !JitMode::available() {
        return;
    }
    let src = nested_program();
    // (In `Auto`, `main` is judged not worth compiling: seven calls to
    // interpreted functions per iteration and little else; `hot` is.)
    for (mode, func) in [(JitMode::Auto, "hot"), (JitMode::Eager, "main")] {
        let module = compile_ok(&src);
        let out = run(&module, func, &[Value::Int(300)], mode, 2, &unlimited);
        assert!(out[1].result.starts_with("ok: "), "{}", out[1].result);
        assert!(module.jit_is_compiled(func), "{mode:?}");
        assert!(!module.jit_is_compiled("slow_add"), "{mode:?}");
        let st = module.jit_stats();
        assert_eq!(st.call_exits, 0, "{mode:?}: {st:?}");
        assert_eq!(st.abandoned, 0, "{mode:?}: {st:?}");
        assert_eq!(st.translation_failures, 0, "{mode:?}: {st:?}");
        assert!(st.interpreted_calls >= 400, "{mode:?}: {st:?}");
        assert!(st.side_exits <= 4, "{mode:?}: {st:?}");
    }
    same(&src, "main", &[Value::Int(300)], 2, &unlimited);
    same(&src, "hot", &[Value::Int(300)], 2, &unlimited);
    // Faults inside nested runs, under native frames, under nested runs:
    // the interpreter's message and full stack trace.
    let out = same(&src, "faults", &[Value::Int(12)], 1, &unlimited);
    assert!(
        out[0].result.contains("division by zero"),
        "{}",
        out[0].result
    );
    for frame in ["slow_leaf", "back", "slow_mid", "faults"] {
        assert!(out[0].result.contains(frame), "{}", out[0].result);
    }
    // Interpreted recursion deep enough to grow the register stack while
    // machine code holds pointers into it, and past the call depth limit.
    for n in [10, 3000, 5000] {
        same(
            &src,
            "deep_rec",
            &[Value::Int(n)],
            1,
            &|c: &mut VmConfig| {
                c.max_call_depth = 4500;
            },
        );
    }
    let out = same(&src, "recurse_slow", &[Value::Int(100_000)], 1, &unlimited);
    assert!(
        out[0].result.contains("stack overflow"),
        "{}",
        out[0].result
    );
    // Register limit hit inside a nested run.
    let out = same(
        &src,
        "deep_rec",
        &[Value::Int(3000)],
        1,
        &|c: &mut VmConfig| {
            c.max_registers = 20_000;
            c.max_call_depth = 100_000;
        },
    );
    assert!(
        out[0].result.contains("stack overflow"),
        "{}",
        out[0].result
    );
    // A register limit too large to reserve: such calls leave machine code
    // (and still agree).
    let module = compile_ok(&src);
    let big = |c: &mut VmConfig| c.max_registers = 1 << 30;
    let out = run(&module, "main", &[Value::Int(50)], JitMode::Eager, 1, &big);
    assert!(out[0].result.starts_with("ok: "), "{}", out[0].result);
    assert!(module.jit_stats().call_exits > 0);
    same(&src, "main", &[Value::Int(50)], 1, &big);
}

#[test]
fn budgets_inside_nested_interpreted_calls_end_the_same_way() {
    if !JitMode::available() {
        return;
    }
    let src = nested_program();
    let total = same(&src, "main", &[Value::Int(12)], 1, &unlimited)[0].instructions;
    let step = (total / 300).max(1);
    let mut budget = 1;
    while budget <= total + 1 {
        let out = same(&src, "main", &[Value::Int(12)], 1, &|c: &mut VmConfig| {
            c.instruction_budget = Some(budget)
        });
        if budget < total {
            assert!(
                out[0].result.contains("instruction budget exceeded"),
                "budget {budget}: {}",
                out[0].result
            );
        }
        budget += if budget < 200 { 1 } else { step };
    }
    for bytes in (0..8000).step_by(64) {
        same(&src, "main", &[Value::Int(12)], 1, &|c: &mut VmConfig| {
            c.max_allocation_bytes = Some(bytes)
        });
    }
}

const MOVES: &str = r#"
struct P {
    x: int
    name: str
}
enum E {
    A(int)
    B(str)
}
fn moves(n: int) -> str {
    var s = "a"
    var xs: [int] = [1, 2]
    var m: {int: str} = {1: "one"}
    var p = P { x: 1, name: "p" }
    var e = E.A(1)
    var acc = 0
    for i in 0..n {
        let t = s
        s = t + str(i % 3)
        if s.len() > 12 { s = "a" }
        var ys = xs
        ys[0] = i
        acc += xs[0]
        let mm = m
        mm[i % 4] = s
        var q = p
        q.x = i
        acc += p.x + q.x
        let f = e
        if i % 2 == 0 { e = E.B(s) } else { e = E.A(i) }
        match f {
            A(k) => acc += k
            B(w) => acc += w.len()
        }
    }
    return f"{acc} {s} {xs} {m.len()} {p.x}"
}
"#;

/// `Move`s of heap values (strings, arrays, maps, structs, enums; the
/// destination holding the same or another variant) go through
/// `jit_move` and keep the interpreter's sharing: an array or map moved
/// into another variable is the same object, a struct is copied on write.
#[test]
fn moves_of_heap_values_agree_and_use_their_helper() {
    for n in [0, 1, 7, 300] {
        let out = same(MOVES, "moves", &[Value::Int(n)], 3, &unlimited);
        assert!(out[0].result.starts_with("ok: "), "{}", out[0].result);
    }
    let total = same(MOVES, "moves", &[Value::Int(20)], 1, &unlimited)[0].instructions;
    for budget in (1..=total + 1).step_by(7) {
        same(MOVES, "moves", &[Value::Int(20)], 1, &|c: &mut VmConfig| {
            c.instruction_budget = Some(budget)
        });
    }
    if !JitMode::available() {
        return;
    }
    let module = compile_ok(MOVES);
    run(
        &module,
        "moves",
        &[Value::Int(5)],
        JitMode::Eager,
        1,
        &unlimited,
    );
    assert!(module.jit_is_compiled("moves"));
    let st = module.jit_stats();
    assert!(st.move_helpers >= 4 || aot_mode(), "{st:?}");
}

/// Compiling costs a fixed ~250 µs: a small function or short loop body
/// gaining a little per call or iteration is compiled only once those
/// would have paid for that, far later than `HOT`, and sooner when machine
/// code calls it.
#[test]
fn small_functions_wait_until_compiling_pays_off() {
    // (Ahead-of-time code compiles everything up front, see `aot_mode`.)
    if !JitMode::available() || aot_mode() {
        return;
    }
    let src = "fn leaf(x: int) -> int { return (x * 3 + 1) & 1023 }
fn hot(n: int) -> int { var s = 0
 for i in 0..n { s = (s * 7 + i) & 65535 }
 return s }
fn calls(n: int) -> int { var s = 0
 for i in 0..n { s = leaf(s + i) }
 return s }";
    let module = compile_ok(src);
    let mut vm = Vm::new();
    vm.config_mut().jit = JitMode::Auto;
    let mut world = World::new();
    let mut inst = Instance::new(Rc::clone(&module), SELF);
    inst.init_globals(&mut vm, &mut world).unwrap();
    let mut calls = 0;
    while !module.jit_is_compiled("leaf") && calls < 1_000_000 {
        inst.call(&mut vm, "leaf", &[Value::Int(calls)], &mut world)
            .unwrap();
        calls += 1;
    }
    // About 250 µs of compiling against a few ns saved per call.
    assert!(
        (10_000..1_000_000).contains(&calls),
        "`leaf` compiled after {calls} calls"
    );
    // A short loop body likewise: not in 5000 iterations, but within one
    // long call (on-stack replacement).
    inst.call(&mut vm, "hot", &[Value::Int(5_000)], &mut world)
        .unwrap();
    assert!(!module.jit_is_compiled("hot"));
    inst.call(&mut vm, "hot", &[Value::Int(1_000_000)], &mut world)
        .unwrap();
    assert!(module.jit_is_compiled("hot"));
    // A leaf that machine code calls (through nested interpreter runs
    // until it has code) breaks even sooner.
    let module = compile_ok(src);
    run(
        &module,
        "calls",
        &[Value::Int(calls)],
        JitMode::Auto,
        1,
        &unlimited,
    );
    assert!(module.jit_is_compiled("calls"));
    assert!(module.jit_is_compiled("leaf"), "{:?}", module.jit_stats());
    same(src, "calls", &[Value::Int(calls)], 2, &unlimited);
}

/// A call without arguments whose window starts just past the caller's
/// last register (`args == num_regs`) compiles and agrees.
#[test]
fn calls_with_the_window_at_the_frame_end_compile() {
    let src = "var g = 1.0
fn bump() -> float { g = g + 10.0
 return 5.0 }
fn f() -> float { return math.max(g, bump()) * 100.0 + g }";
    same(src, "f", &[], 3, &unlimited);
    if !JitMode::available() {
        return;
    }
    let module = compile_ok(src);
    run(&module, "f", &[], JitMode::Eager, 1, &unlimited);
    assert!(module.jit_is_compiled("f"), "{:?}", module.jit_stats());
}

const SORTS: &str = r#"
var gs: [float] = []
fn sorts(n: int) -> str {
    var xs: [int] = []
    var fs: [float] = []
    var ws: [str] = []
    for i in 0..n {
        xs.push((i * 7919) % 101 - 50)
        fs.push(float((i * 31) % 17) * 0.5 - 2.0)
        ws.push(str((i * 13) % 29))
    }
    let order = fs.sorted_indices()
    xs.sort()
    fs.sort()
    ws.sort()
    ws.reverse()
    var acc = 0
    for i in 0..xs.len() {
        acc += xs[i] * i + order[i]
        if i % 4 == 0 {
            gs.push(fs[i] - float(i))
            gs.sort()
            acc += int(gs[0])
        }
    }
    return f"{acc} {fs[0]} {fs[fs.len() - 1]} {ws.join(",")} {gs.len()}"
}
fn nan_sort(n: int) -> int {
    var fs: [float] = []
    for i in 0..n { fs.push(float(n - i)) }
    fs.sort()
    fs.push(math.sqrt(-1.0))
    fs.sort()
    return int(fs[0])
}
"#;

#[test]
fn sorting_agrees_with_the_interpreter() {
    for n in [1, 7, 40] {
        let out = same(SORTS, "sorts", &[Value::Int(n)], 3, &unlimited);
        assert!(out[0].result.starts_with("ok: "), "{}", out[0].result);
    }
    let out = same(SORTS, "nan_sort", &[Value::Int(5)], 2, &unlimited);
    assert!(
        out[0].result.contains("sort: element 5 is NaN"),
        "{}",
        out[0].result
    );
    let args = [Value::Int(12)];
    let total = same(SORTS, "sorts", &args, 1, &unlimited)[0].instructions;
    for budget in (1..=total + 1).step_by(7) {
        same(SORTS, "sorts", &args, 1, &|c: &mut VmConfig| {
            c.instruction_budget = Some(budget);
        });
    }
    for bytes in (0..3000).step_by(97) {
        same(SORTS, "sorts", &args, 1, &|c: &mut VmConfig| {
            c.max_allocation_bytes = Some(bytes);
        });
    }
    if JitMode::available() {
        let module = compile_ok(SORTS);
        run(
            &module,
            "sorts",
            &[Value::Int(9)],
            JitMode::Eager,
            1,
            &unlimited,
        );
        assert!(module.jit_is_compiled("sorts"), "{:?}", module.jit_stats());
    }
}

/// Pushes of plain values (ahead-of-time code appends them in place when
/// the array has room, see "Appending in place" in `docs/spark/aot.md`):
/// every unboxed kind, an empty array adopting the first element's kind,
/// an alias pushed through, growth past the capacity, and allocation and
/// instruction budgets that run out between pushes all end as in the
/// interpreter.
#[test]
fn plain_pushes_match_the_interpreter() {
    let src = "fn pushes(n: int) -> float {
    var bs: [bool] = []
    var xs: [int] = []
    var fs: [float] = []
    var v2s: [vec2] = []
    var v3s: [vec3] = []
    var es: [int] = []
    let alias = xs
    for i in 0..n {
        bs.push(i % 3 == 0)
        xs.push(i * 7 - 3)
        alias.push(i)
        fs.push(float(i) * 0.5)
        v2s.push(vec2(float(i), 1.0))
        v3s.push(vec3(1.0, float(i), 2.0))
        if i % 5 == 0 { es.push(i) }
    }
    var s = 0.0
    for i in 0..n {
        if bs[i] { s += 1.0 }
        s += fs[i] + v2s[i].x + v3s[i].y
    }
    for x in xs { s += float(x) }
    return s + float(bs.len() + xs.len() + es.len() + v2s.len() + v3s.len())
}";
    for n in [0, 1, 7, 100, 3000] {
        same(src, "pushes", &[Value::Int(n)], 2, &unlimited);
    }
    for bytes in (0..20000).step_by(613) {
        same(src, "pushes", &[Value::Int(400)], 1, &|c: &mut VmConfig| {
            c.max_allocation_bytes = Some(bytes)
        });
    }
    for fuel in (1..6000).step_by(397) {
        same(src, "pushes", &[Value::Int(400)], 1, &|c: &mut VmConfig| {
            c.instruction_budget = Some(fuel)
        });
    }
}

/// Calls of straight functions (no loop, calls only of straight
/// functions): the caller's fuel check covers the callee and what follows
/// it, and ahead-of-time code inlines them. Every budget, and a fault
/// inside an inlined callee, ends as in the interpreter (see "Calls of
/// straight functions" in `docs/spark/aot.md`).
#[test]
fn straight_calls_spend_fuel_like_the_interpreter() {
    let src = "fn clampf(x: float, lo: float, hi: float) -> float {
    if x < lo { return lo }
    if x > hi { return hi }
    return x
}
fn lerp(a: float, b: float, t: float) -> float { return a + (b - a) * t }
fn seek(x: float, tx: float, speed: float) -> float {
    return clampf(lerp(x, tx, 0.1), x - speed, x + speed)
}
fn pick(i: int, d: int) -> int { if i == 50 { return 10 / d } return i % 9 }
fn run(n: int, d: int) -> float {
    var x = 0.0
    var k = 0
    for i in 0..n {
        x = seek(x, float(i % 50), 2.0)
        k += pick(i, d)
    }
    return x + float(k)
}";
    for (n, d) in [(0, 1), (1, 1), (49, 0), (200, 1), (200, 0)] {
        same(src, "run", &[Value::Int(n), Value::Int(d)], 2, &unlimited);
    }
    let total = same(src, "run", &[Value::Int(120), Value::Int(1)], 1, &unlimited)[0].instructions;
    let mut fuel = 1;
    while fuel <= total + 1 {
        same(
            src,
            "run",
            &[Value::Int(120), Value::Int(1)],
            1,
            &|c: &mut VmConfig| c.instruction_budget = Some(fuel),
        );
        fuel += if fuel < 200 { 1 } else { 97 };
    }
}

/// A plain store into a hoisted array whose index is not the loop counter
/// has no slow path in the loop's hoisted copy: out of bounds leaves
/// machine code, and the interpreter raises the fault.
#[test]
fn stores_into_hoisted_arrays_fault_like_the_interpreter() {
    let src = "fn grid(n: int, bad: int) -> float {
    var c: [float] = []
    var b: [float] = []
    for i in 0..n * n {
        c.push(0.0)
        b.push(float(i % 5))
    }
    for i in 0..n {
        for j in 0..n {
            c[i * n + j + bad * (i / (n - 1))] += b[j * n + i] * 2.0
        }
    }
    for j in 0..n { c[j - bad] = float(j) }
    var s = 0.0
    for v in c { s += v }
    return s
}";
    for (n, bad) in [(2, 0), (2, 1), (9, 0), (9, 1), (40, 0), (40, 1)] {
        same(
            src,
            "grid",
            &[Value::Int(n), Value::Int(bad)],
            2,
            &unlimited,
        );
    }
    for fuel in (1..4000).step_by(173) {
        same(
            src,
            "grid",
            &[Value::Int(12), Value::Int(0)],
            1,
            &|c: &mut VmConfig| c.instruction_budget = Some(fuel),
        );
    }
}

/// A `while` loop whose test has two blocks (`j >= gap and a[...] > v`)
/// and whose plain stores no longer kill its facts: the edges from
/// outside run a copy of the test's first block only, so such a loop is
/// not versioned (it was, with a branch to a block never translated).
#[test]
fn while_loops_with_two_block_tests_compile() {
    let src = "fn sorted(values: [float]) -> [float] {
    var a = values.copy()
    var gap = a.len() / 2
    while gap > 0 {
        for i in gap..a.len() {
            let v = a[i]
            var j = i
            while j >= gap and a[j - gap] > v {
                a[j] = a[j - gap]
                j -= gap
            }
            a[j] = v
        }
        gap = gap / 2
    }
    return a
}
fn run(n: int) -> float {
    var xs: [float] = []
    for i in 0..n { xs.push(float((i * 37) % n)) }
    let r = sorted(xs)
    var s = 0.0
    for i in 0..r.len() { s += r[i] * float(i + 1) }
    return s
}";
    for n in [1, 2, 7, 50] {
        same(src, "run", &[Value::Int(n)], 3, &unlimited);
    }
}

/// `for x in values` over arrays of structs, arrays, strings and enums,
/// and `push` of boxed values (inline in ahead-of-time code: the element
/// copied with its strong count raised, the loop variable's old value
/// released when shared, a moved value pushed in place). Replacing the
/// element the loop variable holds leaves it the last reference, which
/// the next step must drop through the helper; replacing the next one
/// changes what the loop loads. Every allocation budget ends the same.
#[test]
fn loops_over_boxed_values_and_pushes_match_the_interpreter() {
    let src = "struct P {
    a: int
    b: float
}
enum E { One(int), Two }
fn structs(n: int) -> float {
    var items: [P] = []
    for i in 0..n { items.push(P { a: i, b: float(i) * 0.5 }) }
    var s = 0.0
    var k = 0
    for it in items {
        s += it.b + float(it.a % 3)
        if k + 1 < items.len() and k % 3 == 0 { items[k + 1] = P { a: -k, b: 1.0 } }
        if k % 4 == 1 { items[k] = P { a: 7, b: 2.0 } }
        let c = it
        s += c.b
        k += 1
    }
    for it in items { s += float(it.a) }
    return s
}
fn boxed(n: int) -> int {
    var rows: [[int]] = []
    var names: [str] = []
    var es: [E] = []
    for i in 0..n {
        rows.push([i, i + 1])
        names.push(f\"n{i}\")
        if i % 2 == 0 { es.push(E.One(i)) } else { es.push(E.Two) }
    }
    var t = 0
    for r in rows { t += r[0] + r.len() }
    for s in names { t += s.len() }
    for e in es {
        match e {
            E.One(v) => { t += v }
            E.Two => { t += 100 }
        }
    }
    var mixed: [P] = []
    let keep = P { a: 5, b: 0.0 }
    for i in 0..n { mixed.push(keep) }
    for m in mixed { t += m.a }
    return t
}";
    for n in [0, 1, 2, 9, 40] {
        same(src, "structs", &[Value::Int(n)], 2, &unlimited);
        same(src, "boxed", &[Value::Int(n)], 2, &unlimited);
    }
    for bytes in (0..4000).step_by(56) {
        for func in ["structs", "boxed"] {
            same(src, func, &[Value::Int(30)], 1, &|c: &mut VmConfig| {
                c.max_allocation_bytes = Some(bytes)
            });
        }
    }
}

/// Copies and releases of shared arrays and structs passed to functions
/// (inline reference counting in ahead-of-time code): copy on write
/// copies exactly when the interpreter does, which every allocation
/// budget tells apart. `stale` leaves the struct `id` returns in a dead
/// temporary (register 9) that `h0`'s second local overwrites: the
/// interpreter drops it there, so the update of `p` after the call runs
/// in place. A call that skipped that drop (a clean-entry variant on a
/// window that is not clean) would make it copy.
#[test]
fn shared_values_across_calls_count_references_like_the_interpreter() {
    let src = "struct V { a: float, b: float }
fn bump(v: V) -> float {
    var w = v
    w.a += 1.0
    return w.a + v.a
}
fn count(a: [int]) -> int { return a.len() }
fn id(v: V) -> V { return v }
fn h0() -> float {
    let t = 2.0
    let u = t + 1.0
    let w = u * 2.0
    let z = w - t
    return z + u
}
fn pass(n: int) -> float {
    var v = V { a: 1.0, b: 2.0 }
    var xs: [int] = [1, 2, 3]
    var s = 0.0
    for i in 0..n {
        s += bump(v)
        s += float(count(xs))
        v.a += 0.5
        if i % 4 == 0 { xs.push(i) }
    }
    return s + v.a + float(xs.len())
}
fn stale(n: int) -> float {
    var p = V { a: 1.0, b: 2.0 }
    var s = 0.0
    for i in 0..n {
        let q = 1.0 + (2.0 + (3.0 + id(p).a))
        s += q + h0()
        p.a = p.a + 1.0
    }
    return s + p.a
}";
    for func in ["pass", "stale"] {
        for n in [0, 1, 5, 300] {
            same(src, func, &[Value::Int(n)], 2, &unlimited);
        }
        for bytes in (0..3000).step_by(40) {
            same(src, func, &[Value::Int(60)], 1, &|c: &mut VmConfig| {
                c.max_allocation_bytes = Some(bytes)
            });
        }
    }
}

/// The vector builtins machine code computes inline (`normalized`,
/// `distance`, `cross`, `lerp`) give glam's results bit for bit, also for
/// zero, tiny, huge, infinite and NaN inputs.
#[test]
fn inline_vector_builtins_match_the_interpreter() {
    let src = "fn vecs(x: float, t: float) -> str {
    var out = \"\"
    let a3 = [vec3(0.0, 0.0, 0.0), vec3(1e-30, 0.0, 0.0), vec3(1e30, 1e30, 0.0), vec3(x, 2.0, -3.0), vec3(3.0, 4.0, 12.0)]
    let a2 = [vec2(0.0, 0.0), vec2(1e-30, 0.0), vec2(1e30, -1e30), vec2(x, -2.0), vec2(3.0, 4.0)]
    for i in 0..5 {
        let p = a3[i]
        let q = a3[(i + 1) % 5]
        let n3 = p.normalized()
        let c3 = p.cross(q)
        let l3 = p.lerp(q, t)
        out = out + str(n3.x) + \",\" + str(n3.y) + \",\" + str(n3.z) + \";\" + str(p.distance(q)) + \";\"
        out = out + str(c3.x) + \",\" + str(c3.y) + \",\" + str(c3.z) + \";\" + str(l3.x) + \",\" + str(l3.y) + \",\" + str(l3.z) + \"|\"
        let u = a2[i]
        let w = a2[(i + 2) % 5]
        let n2 = u.normalized()
        let l2 = u.lerp(w, t)
        out = out + str(n2.x) + \",\" + str(n2.y) + \";\" + str(u.distance(w)) + \";\" + str(l2.x) + \",\" + str(l2.y) + \"|\"
    }
    return out
}";
    for (x, t) in [
        (1.5, 0.25),
        (0.0, 0.0),
        (-7.25, 1.0),
        (f64::INFINITY, 0.5),
        (f64::NEG_INFINITY, -0.5),
        (f64::NAN, 2.0),
        (1e-320, 0.75),
        (3.0e38, 0.5),
    ] {
        same(
            src,
            "vecs",
            &[Value::Float(x), Value::Float(t)],
            2,
            &unlimited,
        );
    }
}

/// Coroutine bodies stay interpreted on every tier; what they call, and
/// the functions that start, query and stop them, run as machine code.
/// Logs, globals, outcomes and instruction counts of every resumption
/// must agree.
#[test]
fn coroutines_run_the_same_on_every_tier() {
    let src = r#"
var total = 0
var handles: [coroutine] = []
fn work(n: int) -> int {
    var s = 0
    for i in 0..n { s += i * 3 % 7 }
    return s
}
fn body(id: int) {
    for k in 0..4 {
        total += work(50 + id)
        world.log(f"{id}:{k}:{total}")
        if k == 1 { wait(0.03) } else { wait_frames(1) }
    }
}
fn launch() -> int {
    for i in 0..3 { handles.push(start(body, i)) }
    var alive = 0
    for h in handles { if h.running() { alive += 1 } }
    return alive
}
fn stop_one() { handles[1].stop() }
fn alive() -> int {
    var n = 0
    for h in handles { if h.running() { n += 1 } }
    return n
}
"#;
    let mut reference: Option<Vec<String>> = None;
    for mode in MODES {
        let module = compile_ok(src);
        let mut vm = Vm::new();
        vm.config_mut().jit = mode;
        let mut world = World::new();
        let mut inst = Instance::new(Rc::clone(&module), SELF);
        inst.init_globals(&mut vm, &mut world).unwrap();
        let mut trace = Vec::new();
        let started = inst.call(&mut vm, "launch", &[], &mut world).unwrap();
        trace.push(format!(
            "launch {started:?} {}",
            vm.last_instruction_count()
        ));
        for frame in 0..8 {
            if frame == 2 {
                inst.call(&mut vm, "stop_one", &[], &mut world).unwrap();
            }
            vm.begin_frame();
            inst.advance_coroutines(&vm, 0.016, 0.016);
            while let Some(r) = inst.resume_next_coroutine(&mut vm, &mut world) {
                trace.push(format!("{frame}: {r:?} {}", vm.last_instruction_count()));
            }
            let alive = inst.call(&mut vm, "alive", &[], &mut world).unwrap();
            trace.push(format!("{frame}: alive {alive:?}"));
        }
        trace.extend(world.log.iter().cloned());
        trace.push(format!("{:?}", inst.get_global("total")));
        assert!(!inst.has_coroutines());
        match &reference {
            None => reference = Some(trace),
            Some(r) => assert_eq!(r, &trace, "{mode:?} disagrees with the interpreter"),
        }
    }
}
