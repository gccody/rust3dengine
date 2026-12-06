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
    if !JitMode::available() {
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
    if !JitMode::available() {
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
        &[Value::Int(2_000)],
        JitMode::Auto,
        3,
        &unlimited,
    );
    let expect = if JitMode::inline_containers() { 2 } else { 0 };
    assert_eq!(module.jit_compiled_functions(), expect);
    // ... while loops dominated by instructions machine code can only run
    // through the generic helper (allocation, pushes) stay interpreted.
    let alloc = "struct Item { id: int, x: float }
fn f(n: int) -> int { var items: [Item] = []
 for i in 0..n { items.push(Item { id: i, x: float(i) * 0.5 }) }
 return items.len() }";
    let module = compile_ok(alloc);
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
    if !JitMode::available() {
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
        // live: 10x the locals cost well under 2x the code.
        // (Three functions: `big`, `main` and the globals' initializer.)
        let m = if containers { 20 } else { 40 };
        let (n_small, (b_small, ir_small)) = size(&guard_heavy(12, m, containers));
        let (n_big, (b_big, ir_big)) = size(&guard_heavy(120, m, containers));
        assert_eq!((n_small, n_big), (3, 3), "containers: {containers}");
        assert!(
            b_big < 2 * b_small && ir_big < 2 * ir_small,
            "containers: {containers}: {b_small} -> {b_big} bytes, {ir_small} -> {ir_big} IR"
        );
        // Past the per-function budget, the function stays interpreted
        // and costs (almost) nothing.
        let (n, (bytes, ir)) = size(&guard_heavy(400, 3000, containers));
        assert_eq!(n, 2, "containers: {containers}");
        assert!(bytes < 20_000 && ir < 2_000, "{bytes} bytes, {ir} IR");
        same(&guard_heavy(30, 60, containers), "main", &[], 1, &unlimited);
    }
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
    for i in 0..1001 { t += small(i) }
    return t
}";
    let module = compile_ok(src);
    let out = run(&module, "main", &[], JitMode::Auto, 1, &unlimited);
    assert!(out[0].result.starts_with("ok: "), "{}", out[0].result);
    assert_eq!(module.jit_compiled_functions(), 2);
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
    assert_eq!(module.jit_compiled_functions(), 1);
    same(&src, "main", &[], 1, &cfg);
    // A native function whose rare call to a function that cannot be
    // compiled (too large) leaves machine code every time: rarely enough,
    // it stays compiled; on every call, it is abandoned.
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
    for (every, compiled) in [(2000, 3), (1, 1)] {
        let src = callers(every);
        let module = compile_ok(&src);
        // (Eager: in Auto, `f` would not be compiled at all, as a caller
        // of a function that cannot be.)
        let out = run(
            &module,
            "run",
            &[Value::Int(20_000)],
            JitMode::Eager,
            1,
            &cfg,
        );
        assert!(out[0].result.starts_with("ok: "), "{}", out[0].result);
        // `run`, `f` and the globals' initializer, unless `f` (and with
        // it `run`, whose native calls to `f` would leave too) gives up.
        assert_eq!(module.jit_compiled_functions(), compiled, "every {every}");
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
