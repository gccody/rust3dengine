//! The interpreter runs ordinary code in a fast loop and hands the rest to
//! its general loop, which is also the only loop debuggable calls use.
//! These tests run the same programs both ways (normally, and with a
//! breakpoint armed on a line that never runs, which sends every
//! instruction through the general loop) and require identical outcomes:
//! results, errors with their locations and call stacks, instruction
//! counts, host side effects and global state, including when an
//! instruction or allocation budget runs out at any point.

mod common;

use common::*;
use spark::{Debugger, Instance, JitMode, Module, Value, Vm, VmConfig};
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
var flags: [bool] = []
var fl: [float] = [0.5, 1.5]
// Every unboxed array storage kind, through indexing, loops and builtins.
fn typed_mix() -> str {
    for i in 0..20 { flags.push(i % 3 == 0) }
    flags[1] = true
    var cnt = 0
    for f in flags { if f { cnt += 1 } }
    var vs: [vec3] = [vec3(1.0, 2.0, 3.0)]
    vs.push(vec3(0.0, 1.0, 0.0))
    vs[0] = vs[0] + vs[1]
    vs[1].y = 5.0
    var qs = [quat.from_euler(0.1, 0.0, 0.0)]
    qs.insert(0, quat.from_euler(0.0, 0.2, 0.0))
    var es = [self, world.spawn("t")]
    let e = es.pop()
    var ints = [3, 1, 2]
    ints[2] += 10
    let r = ints.remove(0)
    var v2s: [vec2] = []
    v2s.push(vec2(1.0, 2.0))
    v2s[0].x = 4.0
    fl[1] = fl[0] + fl[1]
    let g = fl[1]
    var sum = 0.0
    for x in fl { sum += x }
    let copied = ints.copy()
    copied.push(7)
    return f"{cnt} {flags[1]} {vs} {qs.len()} {es} {e != self} {ints} {r} {v2s} {g} {fl.contains(2.0)} {sum} {copied} {ints.len()}"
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
var ids: {entity: int} = {}
fn map_mix() -> str {
    var m: {int: int} = {}
    var s: {str: float} = {}
    var b: {bool: str} = {}
    var acc = 0
    var seen = 0
    for i in 0..40 { m[i * 7 % 23 - 5] = i }
    for i in -8..30 {
        acc += m.get(i, -1)
        if m.has(i) { seen += 1 }
    }
    for i in 0..30 {
        if m.remove(i * 3 % 17) { acc += 100 }
    }
    for k, v in m { acc += k * v }
    for i in 0..25 { s["key" + str(i % 11)] = float(i) * 0.5 }
    let present = s.get("key3", 0.0) + s.get("nope", 1.5)
    if s.has("key10") { seen += 10 }
    if not s.remove("absent") { seen += 20 }
    s.remove("key0")
    ids[self] = 7
    ids[self] += 1
    b[true] = "t"
    b[false] = "f"
    var text = ""
    for k, v in s { text += k + str(v) + "," }
    return f"{acc} {seen} {m.len()} {present} {s.len()} {ids[self]} {ids.get(self, 0)} {ids.has(self)} {b} {text}"
}
struct Item {
    id: int
    name: str
    tags: [int]
    pos: vec3
}
enum Tok { Num(float), Word(str), End }
// Struct, enum and array construction with every kind of field, pushed and
// read back.
fn alloc_mix() -> str {
    var items: [Item] = []
    var toks: [Tok] = []
    for i in 0..40 {
        items.push(Item { id: i, name: "n" + str(i), tags: [i, i * 2], pos: vec3(float(i), 0.0, 1.0) })
        if i % 3 == 0 {
            toks.push(Tok.Word("w" + str(i)))
        } else if i % 3 == 1 {
            toks.push(Tok.Num(float(i) * 0.5))
        } else {
            toks.push(Tok.End)
        }
    }
    var total = 0
    var words = ""
    for it in items { total += it.id + it.tags[1] + it.name.len() }
    for t in toks {
        match t {
            Num(x) => total += int(x)
            Word(w) => words += w
            End => total += 1
        }
    }
    let first = items[0]
    var moved = first
    moved.id = 99
    let pair = [first, moved]
    return f"{total} {words} {first.id} {moved.id} {items.len()} {items[39].pos} {pair.len()}"
}
// Map lookups, `has`, `remove` and `get` with a default for every kind of
// value, found and missing.
fn value_maps() -> str {
    var a: {int: float} = {}
    var b: {str: str} = {}
    var c: {int: [int]} = {}
    var d: {int: vec3} = {}
    var e: {int: bool} = {}
    var f: {int: P} = {}
    var g: {int: Shape} = {}
    var h: {int: entity} = {}
    var i2: {int: quat} = {}
    for i in 0..12 {
        a[i] = float(i) * 1.5
        b["k" + str(i)] = "v" + str(i)
        c[i] = [i, i + 1]
        d[i] = vec3(float(i), 1.0, 2.0)
        e[i] = i % 2 == 0
        f[i] = P { x: float(i), y: 1.0 }
        g[i] = Shape.Circle(float(i))
        h[i] = self
        i2[i] = quat.from_euler(0.1 * float(i), 0.0, 0.0)
    }
    var out = ""
    for i in 4..16 {
        let t = i % 7 + 3
        let ka = a.get(i, -1.0)
        let kb = b.get("k" + str(i), "none")
        let kc = c.get(i, [])
        let kd = d.get(i, vec3(0.0, 0.0, 0.0))
        let ke = e.get(i, false)
        let kf = f.get(i, P { x: -1.0, y: -1.0 })
        let kh = h.get(i, self)
        let ki = i2.get(i, quat.from_euler(0.0, 0.0, 0.0))
        out += f"{ka}|{kb}|{kc}|{kd}|{ke}|{kf.x}|{kh == self}|{ki.w > 0.9};"
        if g.has(i) { out += "g" }
        out += str(a[t]) + b["k" + str(t)] + str(c[t]) + str(d[t]) + str(e[t]) + str(f[t].y) + ";"
    }
    var removed = 0
    for i in 0..14 {
        if a.remove(i * 2) { removed += 1 }
        if b.remove("k" + str(i)) { removed += 10 }
        if c.remove(i) { removed += 100 }
    }
    return f"{out} {removed} {a.len()} {b.len()} {c.len()}"
}
fn missing_key() -> int {
    var m: {int: int} = {1: 1}
    var acc = m[1]
    for i in 0..5 { acc += m[1 - i] }
    return acc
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

/// The line the breakpoint is set on: past the end of the program, so it
/// never pauses but arms the debugger for every call.
const UNREACHED_LINE: u32 = 10_000;

/// What one call did, rendered for comparison.
#[derive(Debug, PartialEq)]
struct Outcome {
    result: String,
    instructions: u64,
    globals: String,
    log: Vec<String>,
    position: String,
}

fn run(
    module: &Rc<Module<World>>,
    func: &str,
    args: &[Value],
    general: bool,
    config: impl FnOnce(&mut VmConfig),
) -> Outcome {
    let mut vm = Vm::new();
    let mut world = World::new();
    let mut inst = Instance::new(Rc::clone(module), SELF);
    inst.init_globals(&mut vm, &mut world).unwrap();
    if general {
        let mut d = Debugger::new();
        d.set_breakpoints("test.spark", [UNREACHED_LINE]).unwrap();
        vm.set_debugger(Some(d));
    }
    config(vm.config_mut());
    let result = match inst.call(&mut vm, func, args, &mut world) {
        Ok(v) => format!("ok: {v:?}"),
        Err(e) => format!("error: {e}"),
    };
    assert!(!vm.is_paused(), "{func}: a call paused");
    let globals = inst
        .module()
        .globals()
        .iter()
        .map(|g| format!("{} = {:?}", g.name, inst.get_global(&g.name)))
        .collect::<Vec<_>>()
        .join("; ");
    Outcome {
        result,
        instructions: vm.last_instruction_count(),
        globals,
        log: world.log.clone(),
        position: format!("{:?}", world.positions.get(&SELF)),
    }
}

/// Runs `func` both ways and returns the (identical) outcome.
#[track_caller]
fn same(
    module: &Rc<Module<World>>,
    func: &str,
    args: &[Value],
    config: impl Fn(&mut VmConfig),
) -> Outcome {
    let fast = run(module, func, args, false, &config);
    let general = run(module, func, args, true, &config);
    assert_eq!(fast, general, "{func}{args:?}: the two loops disagree");
    fast
}

fn unlimited(_: &mut VmConfig) {}

#[test]
fn ordinary_code_computes_the_same_both_ways() {
    let module = compile_ok(PROGRAM);
    for func in [
        "math_mix",
        "heap_mix",
        "host_mix",
        "int_mix",
        "builtin_mix",
        "typed_mix",
        "map_mix",
        "alloc_mix",
        "value_maps",
    ] {
        let out = same(&module, func, &[], unlimited);
        assert!(out.result.starts_with("ok: "), "{func}: {}", out.result);
        assert!(out.instructions > 100, "{func}: {}", out.instructions);
    }
    let out = same(&module, "heap_mix", &[], unlimited);
    assert_eq!(
        out.result,
        "ok: Str(\"3.5 24.5 4.5 4.0 9.0 18.0 1 n! player\")"
    );
    // Arrays are shared references: `copy` is `parts`.
    assert_eq!(out.log, ["changed/changed/30"]);
    let out = same(&module, "host_mix", &[], unlimited);
    assert_eq!(out.result, "ok: Float(385.0)");
    assert_eq!(out.position, "Some(Vec3(20.0, 0.0, 0.0))");
    let out = same(&module, "typed_mix", &[], unlimited);
    assert_eq!(
        out.result,
        "ok: Str(\"8 true [vec3(1.0, 3.0, 3.0), vec3(0.0, 5.0, 0.0)] 2 [entity(1)] true [1, 12] 3 [vec2(4.0, 2.0)] 2.0 true 2.5 [1, 12, 7] 2\")"
    );
}

#[test]
fn faults_are_the_same_both_ways() {
    let module = compile_ok(PROGRAM);
    let cases: [(&str, Vec<Value>, &str); 7] = [
        (
            "missing_key",
            vec![],
            "key 0 not found in map (use `has` or `get` with a default)",
        ),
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
    ];
    for (func, args, needle) in cases {
        let out = same(&module, func, &args, unlimited);
        assert!(out.result.contains(needle), "{func}: {}", out.result);
        assert!(out.result.contains("test.spark:"), "{func}: {}", out.result);
    }
    // The failing host call is three frames deep, and its log line was
    // written before it failed.
    let out = same(&module, "nested_fail", &[Value::Int(3)], unlimited);
    assert_eq!(
        out.result.matches("nested_fail").count(),
        4,
        "{}",
        out.result
    );
    assert_eq!(out.log, ["about to fail"]);
}

#[test]
fn every_instruction_budget_ends_the_same_way() {
    let module = compile_ok(PROGRAM);
    for func in [
        "math_mix",
        "heap_mix",
        "host_mix",
        "int_mix",
        "builtin_mix",
        "typed_mix",
        "map_mix",
        "alloc_mix",
        "value_maps",
    ] {
        let total = same(&module, func, &[], unlimited).instructions;
        for budget in 1..=total + 1 {
            let out = same(&module, func, &[], |c| c.instruction_budget = Some(budget));
            if budget < total {
                assert!(
                    out.result.contains("instruction budget exceeded"),
                    "{func} with budget {budget}: {}",
                    out.result
                );
            } else {
                assert!(out.result.starts_with("ok: "), "{func}: {}", out.result);
            }
        }
    }
    // A loop that never ends stops at exactly its budget.
    let out = same(&module, "spin", &[], |c| c.instruction_budget = Some(1000));
    assert!(out.result.contains("instruction budget exceeded"));
    assert_eq!(out.instructions, 1000);
}

#[test]
fn every_allocation_budget_ends_the_same_way() {
    let module = compile_ok(PROGRAM);
    for func in [
        "heap_mix",
        "math_mix",
        "typed_mix",
        "map_mix",
        "alloc_mix",
        "value_maps",
    ] {
        for bytes in (0..6000).step_by(8) {
            same(&module, func, &[], |c| c.max_allocation_bytes = Some(bytes));
        }
    }
    // Pushes and concatenations that run out of memory fault in place.
    let out = same(&module, "grow", &[], |c| {
        c.max_allocation_bytes = Some(200_000);
    });
    assert!(
        out.result.contains("memory limit exceeded"),
        "{}",
        out.result
    );
}

#[test]
fn deep_calls_grow_the_stacks_the_same_way() {
    // Each frame of `deep` needs registers past the end of the stack the
    // previous calls used, so the register and frame stacks grow while the
    // recursion descends; the limit on call depth applies in both loops.
    let src = "fn deep(n: int) -> int {\n    if n == 0 { return 0 }\n    let a = n * 2\n    let b = a + 1\n    return deep(n - 1) + b - a\n}";
    let module = compile_ok(src);
    let out = same(&module, "deep", &[Value::Int(1000)], unlimited);
    assert_eq!(out.result, "ok: Int(1000)");
    let out = same(&module, "deep", &[Value::Int(1000)], |c| {
        c.max_call_depth = 100;
    });
    assert!(
        out.result.contains("maximum call depth of 100"),
        "{}",
        out.result
    );
    let out = same(&module, "deep", &[Value::Int(1000)], |c| {
        c.max_registers = 300;
    });
    assert!(
        out.result.contains("register stack exhausted"),
        "{}",
        out.result
    );
}

#[test]
fn returns_from_frames_holding_heap_values_release_them() {
    // `keep` and `twice` hold references to the argument; their returns
    // run in the fast loop and must drop them, as the general loop does.
    let src = "struct Box { items: [int] }
fn keep(a: [int]) -> int { let b = a
 let s = Box { items: b }
 return s.items.len() }
fn twice(a: [int]) -> int { return keep(a) + keep(a) }
fn outer(a: [int]) -> int {
    var n = 0
    for i in 0..50 { n += twice(a) }
    return n
}";
    let module = compile_ok(src);
    for general in [false, true] {
        let arr = Value::array(vec![Value::Int(1), Value::Int(2)]);
        let Value::Array(rc) = &arr else {
            unreachable!()
        };
        let rc = Rc::clone(rc);
        let mut vm = Vm::new();
        let mut world = World::new();
        let mut inst = Instance::new(Rc::clone(&module), SELF);
        inst.init_globals(&mut vm, &mut world).unwrap();
        if general {
            let mut d = Debugger::new();
            d.set_breakpoints("test.spark", [UNREACHED_LINE]).unwrap();
            vm.set_debugger(Some(d));
        }
        let out = inst.call(&mut vm, "outer", &[arr], &mut world).unwrap();
        assert_eq!(out, Value::Int(200));
        // The VM (and its register stack) is still alive.
        assert_eq!(Rc::strong_count(&rc), 1, "general loop: {general}");
    }
}

/// Registers the VM holds (`Vm`'s debug output lists them).
fn registers_of(vm: &Vm) -> usize {
    let text = format!("{vm:?}");
    let rest = text.split(" registers: ").nth(1).expect("registers field");
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().expect("register count")
}

/// A function with `n` locals that are all live at the end, and the value
/// it returns for the argument 1.
fn many_locals(n: usize) -> (String, i64) {
    let mut src = String::from("fn f(a: int) -> int {\n");
    for i in 0..n {
        src += &format!("    let v{i} = a + {i}\n");
    }
    src += "    var sum = 0\n";
    for i in 0..n {
        src += &format!("    sum += v{i}\n");
    }
    src += "    return sum\n}\n";
    let n = i64::try_from(n).unwrap();
    (src, n + n * (n - 1) / 2)
}

/// The largest register count in the module's disassembly (`[regs: N, ...`).
fn max_regs(module: &Module<World>) -> usize {
    module
        .disassemble()
        .split("[regs: ")
        .skip(1)
        .filter_map(|r| r.split(',').next()?.parse().ok())
        .max()
        .expect("a function")
}

#[test]
fn the_register_window_follows_the_modules_needs() {
    // A module of small functions runs in a window of 256 registers and
    // leaves a small register stack behind; one function with more than 256
    // registers moves the whole module to the full window. Both loops (the
    // general one always uses the full window) agree on the results around
    // the boundary.
    let module = compile_ok(PROGRAM);
    assert!(max_regs(&module) <= 256);
    let mut vm = Vm::new();
    vm.config_mut().jit = JitMode::Off;
    let mut world = World::new();
    let mut inst = Instance::new(Rc::clone(&module), SELF);
    inst.init_globals(&mut vm, &mut world).unwrap();
    inst.call(&mut vm, "int_mix", &[], &mut world).unwrap();
    let small = registers_of(&vm);
    assert!((256..4096).contains(&small), "{small}");
    // Machine code gets the full window as soon as it runs (native callees
    // are called in the register stack without growing it).
    if cfg!(feature = "jit") && JitMode::from_env() != JitMode::Off {
        let mut vm = Vm::new();
        vm.config_mut().jit = JitMode::Eager;
        let mut inst = Instance::new(Rc::clone(&module), SELF);
        inst.init_globals(&mut vm, &mut world).unwrap();
        inst.call(&mut vm, "int_mix", &[], &mut world).unwrap();
        if module.jit_compiled_functions() > 0 {
            assert!(registers_of(&vm) >= 65536, "{}", registers_of(&vm));
        }
    }

    let mut classes = [false; 2];
    for n in [
        1, 100, 230, 250, 253, 254, 255, 256, 257, 258, 260, 300, 600,
    ] {
        let (src, expect) = many_locals(n);
        let module = compile_ok(&src);
        let out = same(&module, "f", &[Value::Int(1)], unlimited);
        assert_eq!(out.result, format!("ok: Int({expect})"), "n = {n}");
        let mut vm = Vm::new();
        vm.config_mut().jit = JitMode::Off;
        let mut world = World::new();
        let mut inst = Instance::new(Rc::clone(&module), SELF);
        inst.init_globals(&mut vm, &mut world).unwrap();
        inst.call(&mut vm, "f", &[Value::Int(1)], &mut world)
            .unwrap();
        let full = max_regs(&module) > 256;
        classes[usize::from(full)] = true;
        let regs = registers_of(&vm);
        if full {
            assert!(regs >= 65536, "n = {n}: {regs} registers");
        } else {
            assert!(regs < 4096, "n = {n}: {regs} registers");
        }
    }
    assert_eq!(classes, [true, true], "the sizes cover both windows");
}
