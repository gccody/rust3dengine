# The Spark JIT

Spark has two execution tiers. The **interpreter** (`crates/spark/src/vm.rs`
and its fast loop `vm/fast.rs`) runs every function at first and is the
reference for what a program means. The **JIT** (`crates/spark/src/jit/`)
translates hot functions to machine code with
[Cranelift](https://cranelift.dev). Programs must not be able to tell the
two apart. The results, errors, stack traces, instruction counts,
allocation metering, host-call order and output are the same; only the
speed differs.

This document covers the design, the contracts that keep the tiers
equivalent, and the safety argument for the `unsafe` code involved.

## Switching it on and off

| Switch | Effect |
|--------|--------|
| Cargo feature `jit` (default) | Builds the JIT on x86_64 and aarch64. Elsewhere, or with `--no-default-features`, `src/jit_off.rs` stands in: the same interface, doing nothing, and the build behaves exactly as an interpreter-only build. `build.rs` sets the `spark_jit` cfg when the feature is on and the target is supported. |
| `VmConfig::jit: JitMode` | Per VM: `Off`, `Auto` (default) or `Eager`. The default comes from `SPARK_JIT`. |
| `SPARK_JIT=0` / `off` / `false` | Default mode `Off`: interpreter only. |
| `SPARK_JIT=force` / `eager` | Default mode `Eager`: every function is compiled on its first call, and a running loop is entered at its first back-edge (on-stack replacement). Tests use this mode to push every program through native code. |
| `SPARK_JIT_DUMP=1` | Prints the Cranelift IR and machine-code size of every compiled function to stderr. When a module is dropped, it prints totals: functions compiled, bytes, native entries and side exits. |
| `JitMode::available()` | Whether this build has a JIT at all. |

Even in `Auto` and `Eager`, the interpreter runs alone in these cases:

- Debug interpretation: breakpoints, stepping, or `pause_on_error`.
- Critical write-back sequences in progress: the interpreter polls only
  outside them.
- Functions the JIT declines to compile: too large, too many registers,
  or an unsupported shape.
- Functions it has abandoned after repeated deopts.
- In `Auto` only: functions it judges unprofitable (see Tiering).

## Architecture

```
            ┌───────────── interpreter (vm.rs / fast.rs) ─────────────┐
 call  ───▶ │ count heat per call and per loop back-edge               │
            │   hot? ── jit::enter(func, pc) ──────────────┐           │
            │                                              ▼           │
            │                        compile once (translate.rs)       │
            │                        run machine code                  │
            │   ◀── Returned(value)  ─ or ─  Exited(frames, pc) ──┘    │
            │   resume at the exit pc with full semantics              │
            └──────────────────────────────────────────────────────────┘
```

| File | Role |
|------|------|
| `jit/mod.rs` | `JitState` (per module: code table, heat counters, deopt counts, the Cranelift module that owns the code memory) and `enter`, which builds the context, calls the code, and turns a side exit back into interpreter frames. |
| `jit/analysis.rs` | Decides how each instruction runs (`Plan`): natively, as a plain copy, as a native call, or through a helper. It also computes liveness, block-entry register states, entry points and fuel segments. |
| `jit/translate.rs` | Emits Cranelift IR, compiles it, and keeps the code table. |
| `jit/ctx.rs` | `JitCtx`, the `#[repr(C)]` block the machine code and the helpers share. It also holds the value-layout constants, with compile-time checks against `Value`. |
| `jit/helpers.rs` | `extern "C"` functions called from machine code. They are thin wrappers that rebuild safe references and call the interpreter's own functions (`vm::get_index`, `vm::set_index_field`, `vm::call_host`, ...). |
| `jit/step.rs` | Generic helper: runs one instruction exactly like the interpreter, on the register file. |

### Tiering

Each function has a heat counter. Every call adds 1. In the fast loop,
every 64th backward branch polls. At 400 the function is compiled. In
`Eager` mode the first call or the first back-edge is enough. A function
whose code side-exits more than 64 times is abandoned and stays
interpreted.

**Profitability (`Auto` only).** Before compiling, `JitState::profitable`
looks at the function's static profile (`analysis::Profile`). It counts
the instructions inside loops, or in the whole function if it has none,
that would run as inline machine code and those that would call a helper.
Host calls are left out, because they cost the same in both tiers.

The function is compiled only if both conditions hold:

- its inline instructions outnumber its helper instructions at least
  5 to 1;
- every function it calls is profitable too. Cycles are assumed
  profitable, and the check looks at most 24 calls deep.

The reason for the rule: a helper call from machine code costs more than
the interpreter's inline handler for the same instruction (an indirect
call, rebuilt references, register flushes). A loop dominated by
container accesses therefore runs faster interpreted. A caller that
would side-exit into an interpreted callee on every call would lose too.
In `Eager` mode every function is compiled regardless, so the tests
cover all of them.

The interpreter enters machine code in two places:

- **At pc 0**, for a call.
- **At a loop header** that is the target of a backward branch. This is
  on-stack replacement (OSR).

Each such pc is an *entry*. Compilation is lazy and happens once per
function and module. Every entry of one function shares one body of code.

### Value classes and register state

The bytecode is typed, so the JIT knows each register's static class at
each pc. Six plain classes live in machine registers (Cranelift
variables):

| Class | Machine type |
|-------|--------------|
| `Bool` | `i8` |
| `Int` | `i64` |
| `Float` | `f64` |
| `Vec2` | 2 × `f32` |
| `Vec3` | 3 × `f32` |
| `Quat` | 4 × `f32` |
| `Entity` | `i64` |

At every pc, each register is one of these:

- **Plain and clean**: the variable holds the value and memory agrees.
- **Plain and dirty**: only the variable is current.
- **Memory**: the value lives in the VM register file (`regs[base + r]`,
  24-byte `Value`s). Every heap value, unit, and anything of unknown
  class is in this state.

Dirty registers are written back (*flushed*) before anything that may
read the register file:

- helpers;
- calls;
- side exits;
- block edges whose target expects memory.

Flushes write only live registers. Liveness is computed per pc. A flush
writes the payload fields and the tag separately, so a later wholesale
load by Rust code does not cause a store-forwarding stall.

### Instruction plans

`analysis::effect` decides each instruction's plan:

* **Native.** The instruction becomes IR on plain values. Covered:
  - integer and float arithmetic, comparisons, bit operations and shifts;
  - vector arithmetic, quaternion products, component get/set;
  - every conditional jump and fused compare-and-jump, `Switch`;
  - the numeric `for` loops (`ForPrep`/`ForLoop`, including `step`);
  - loads of int/bool/self/plain constants;
  - globals of plain class (tag-guarded);
  - `Eq`/`Ne` on plain classes;
  - inlined builtins: `sqrt`, `abs`, `floor`, `ceil`, `min`, `max`,
    `clamp`, `lerp`, int↔float conversions, `vec2`/`vec3` constructors,
    `length`, `length_squared`, `dot`.
* **Copy.** A `Move` or global access of a heap or unknown value. The
  helper clones the `Value` (a reference-count increment for heap values).
* **Call.** `Call` to a Spark function runs natively; see below.
* **Lean helper.** Hot container and host operations get dedicated
  helpers with few arguments:
  - field reads;
  - array/element reads and writes (also through globals);
  - indexed field writes;
  - host calls.

  Each helper wraps the interpreter's function for that instruction.
* **Step.** Everything else goes through `jit_step`, which runs the
  instruction with the interpreter's own code on the register file:
  - allocation (`NewArray`/`NewStruct`/`NewVariant`/`NewMap`, `Concat`);
  - map access;
  - `ForEach`/`ForMap`;
  - `Print`, `Send`, `Broadcast`;
  - `Take`, the `Clear*` instructions, `CheckSame`.

Machine code never dereferences a heap pointer. Containers are reached
only through helpers that call the existing safe Rust functions. Their
representation is unchanged.

### Calls

A native call between compiled functions uses Cranelift's `tail` calling
convention on an internal entry:

```
internal(ctx, base, fuel, depth_left, entry, retp, plain args...) -> (fuel_out, ret...)
```

The fields work like this:

- **`base`** points at the callee's register window, which overlaps the
  caller's argument registers exactly as in the interpreter.
- **Plain arguments** arrive in machine registers and are never written
  to memory unless the callee needs them there.
- **`retp`** is where a memory-class result goes.
- **`fuel_out < 0`** means a callee side-exited. The stack is unwinding,
  and every native frame on the way out turns itself into an interpreter
  frame.

The caller checks, before calling:

- the call depth (`depth_left`);
- the register-window limit (`regs_limit`, including `max_registers`);
- the native stack (`stack_floor`, 256 KiB below the entry).

If a check fails, the caller side-exits *before* the call. The
interpreter then repeats the call and raises the same error, or keeps
going (the native stack limit is not a language limit).

The callee is found in the module's code table. If the table has no code
yet, `jit_resolve` compiles the callee when it is hot. If the callee
cannot be compiled, the caller side-exits and the interpreter makes the
call.

The interpreter enters through a host wrapper in the platform calling
convention:

```
host(ctx, base, fuel, depth_left, entry) -> fuel_out
```

`entry` selects pc 0 or an OSR entry. An entry stub loads the registers
that are live at that pc from the register file, with tag guards, into
variables.

### Instruction budget

The interpreter charges one unit of fuel before each instruction. Native
code charges a straight-line **segment** at once and keeps, per pc, how
much of the segment's charge belongs to instructions not yet executed
(`charged_after`).

- A segment ends at:
  - block boundaries;
  - calls;
  - helpers that may fault or allocate;
  - branches.
- On a side exit at pc *p*, the exit fuel is the current fuel plus
  `charged_after[p]`, which hands back the unexecuted rest.
- When a segment's charge would overdraw the fuel, the code side-exits at
  the segment's first pc with the fuel unchanged. The interpreter then
  runs the instructions one by one and faults at exactly the instruction
  where it would have.

So `Vm::last_instruction_count`, and the point where
`instruction budget exceeded` fires, are identical in every mode. This
holds for every possible budget; `tests/jit.rs` sweeps the budgets.

The allocation meter (`max_allocation_bytes`) is touched only by the
shared Rust functions that allocate, so it needs no JIT logic.

### Deoptimization (side exits)

Anything native code cannot finish exactly triggers a side exit:

- a tag-guard mismatch;
- integer division by zero (`MIN / -1` is handled natively: it wraps,
  exactly like the interpreter's `wrapping_div`);
- a shift out of range;
- an out-of-bounds index;
- running out of fuel;
- depth, register or stack limits;
- a callee with no code.

The protocol:

1. The code flushes every live dirty register to the register file.
2. It stores `exit_pc`, `exit_base`, `exit_fuel`, `exit_func` and
   `exit_kind = EXIT_DEOPT` in the context.
3. Native frames below it return `fuel_out = -1`. Each records its own
   interpreter frame (`jit_push_frame`: function, pc after the call,
   base, return slot), after flushing its own live registers.
4. `jit::enter` rebuilds the interpreter's frame stack from these
   records and returns `Outcome::Exited`. The interpreter resumes at
   `exit_pc` and re-executes the instruction with full semantics: the
   error message, the trace through every frame, the budget charge.

A helper fault (for example a host function returning an error) uses
`EXIT_FAULT`. The fault is stored in the context. The exit pc is the
instruction *after* the faulting one, which is how the interpreter
reports faults. The interpreter raises the stored error with the same
trace it would have built itself.

A Rust panic inside a helper (in practice a panicking host function) is
caught at the helper boundary with `catch_unwind`, carried through the
machine code as a side exit, and resumed with `resume_unwind` in
`jit::enter`. That puts the panic in the host's hands exactly as with
the interpreter. Unwinding never crosses generated frames.

### Returns

The three return paths:

- **Plain value:** returned in machine registers. The callee first
  releases its heap registers through `jit_release`, as the interpreter
  does on return.
- **Memory-class value:** moved to `retp` by `jit_ret_mem`.
- **`ReturnUnit`:** releases the registers and writes `Unit` in place.

At the outermost native frame, the host wrapper stores a plain result in
`ctx.ret` for `jit::enter`.

## Invariants

1. Machine code reads and writes the register file only in slots inside
   the current window. The window was bounds-checked against the
   register vector by `jit::enter` (outermost) or by the caller's
   `regs_limit` guard (nested).
2. Any `Value` loaded from memory and used as a plain class is
   tag-checked first. This covers parameters at entry stubs, globals,
   and slots written by helpers. Machine code never trusts the type
   checker for memory safety.
3. Machine code writes a slot whole: tag plus payload of a plain class,
   or `Unit`. It writes a slot only if it holds a non-heap value or was
   just released by a helper. Overwriting a heap value always goes
   through a helper that drops it. So machine code never leaks or
   double-frees a reference count.
4. Helpers receive raw pointers that came from `JitCtx` and from window
   offsets that the generated code bounds-checked. Each helper turns
   them into references for its own duration only, while machine code
   is suspended. So no `&mut` aliases another live reference.
5. The register vector is never reallocated while machine code runs.
   `jit::enter` grows it before entry, and nested calls side-exit
   instead of growing it.
6. The code memory is owned by the module's `JitState`. It outlives
   every activation, because an activation holds an `Rc` of the module.
   Dropping the module frees the memory (`JITModule::free_memory`).
   Hot reload therefore releases old code.
7. Floating-point arithmetic matches the interpreter bit for bit:
   - no FMA fusion (Cranelift never fuses on its own);
   - `f32` vector arithmetic is done in `f32`;
   - the float remainder calls the same `fmod` the interpreter uses;
   - min/max/clamp keep the interpreter's NaN behaviour.
8. Integer arithmetic wraps exactly like the interpreter's
   `wrapping_*`. The shift-range and divide checks side-exit so that
   the interpreter produces the errors.

## Safety argument

`unsafe` exists only in `crates/spark/src/jit/`, which carries
`#![allow(unsafe_code)]`. Clippy's `undocumented_unsafe_blocks` requires
a `// SAFETY:` comment on every block. The blocks fall into three
groups:

* **Calling generated code** (`mod.rs`). The function pointer comes from
  the module's own code table. Its signature is fixed by `translate.rs`
  for exactly this call. The arguments satisfy invariants 1 and 5.
* **Rebuilding references in helpers** (`helpers.rs`, `step.rs`). The
  pointers point into the live `JitCtx`, the register vector and the
  globals vector, all owned by the suspended `jit::enter` frame. The
  indices are bounds-checked again in Rust before use, so a corrupted
  index yields a fault, not undefined behaviour. The host context,
  meter, RNG and output buffers are reborrowed for the duration of one
  helper call.
* **Freeing code memory** (`translate.rs`). This happens only in `Drop`
  of the owning state, when no activation can exist.

Machine code itself is "unsafe" in the sense that Rust cannot check it.
Invariants 1–5 are what make it sound. They are enforced structurally:
guards are emitted by a single function (`Tr::guard`); slot writes go
through `def`/`flush`; heap overwrites are classified in the analysis.
The test suite checks them across all three modes.

## What is and isn't compiled

The JIT compiles any function that passes `analysis::analyze`:

- at most 20 000 instructions;
- at most 4096 registers;
- a liveness table within the memory cap.

Within a compiled function, every instruction runs either natively, as a
lean helper, or through `jit_step`. No instruction forces the whole
function back to the interpreter.

| Runs natively | Through a helper | Always side-exits |
|---------------|------------------|-------------------|
| Arithmetic, comparisons and bit operations on `int`/`float` | Field and element reads/writes | Faults: div-by-zero, shift range, bounds (the interpreter raises them) |
| Vector and quaternion math, component get/set | Host calls | Guard mismatches |
| All jumps, `Switch`, numeric `for` | Allocation, maps, strings, `for` over collections and maps | Limit hits: budget, depth, registers, native stack |
| `Call` / `Return` between compiled functions | `print`, messages, `Take`, `Clear*`, `CheckSame` | |
| Plain globals, constants, `self` | Builtins that aren't inlined (`sin`, `random`, ...) | |
| Inlined math builtins | Copies of heap values | |

## Debugging

* `SPARK_JIT=0` reproduces a run in the interpreter alone. If a
  difference disappears, the JIT is at fault.
* `SPARK_JIT=force` sends everything through native code from the first
  call. Use it to make a JIT bug deterministic.
* `SPARK_JIT_DUMP=1` prints IR, code sizes and side-exit counts. Many
  side exits mean the function deopts on a hot path.
* `cargo run --release -p spark-lang --example sparkrun -- file.spk`
  prints `jit_functions=N` on stderr.
* In debug builds, Cranelift's IR verifier runs on every function.

## Tests

`crates/spark/tests/jit.rs` runs every program in `Off`, `Auto` and
`Eager` mode, each on a freshly compiled module. It compares the
results, error messages with traces, instruction counts, globals, host
side effects and printed output. It covers:

- every instruction class;
- integer and float edge cases (wrapping, `MIN / -1`, NaN, infinities,
  signed zero);
- every instruction budget and allocation budget over several programs;
- depth and register limits inside native recursion;
- recursion deeper than the native stack;
- side exits three native frames deep;
- OSR with every class live;
- `mut fn` receivers, recursion and mutual recursion;
- heap values across calls (reference counts checked);
- instances sharing a module;
- hundreds of modules created and dropped;
- host panics;
- a seeded random program generator. `SPARK_JIT_FUZZ_SEEDS=N` raises
  the default of 150 seeds.

The whole crate's test suite also passes with `SPARK_JIT=0`,
`SPARK_JIT=force` and `--no-default-features`.
