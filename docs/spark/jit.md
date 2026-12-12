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

Exported games add a third way to run the same machine-code contract:
**ahead-of-time code**, C generated from the JIT's analysis
(`src/jit/aot/`), built into a shared library at export time and loaded by
the player. It is described in [aot.md](aot.md). Everything below about
contexts, helpers, side exits, fuel and the native stack applies to it
unchanged.

## Switching it on and off

| Switch | Effect |
|--------|--------|
| Cargo feature `jit` (default) | Builds the JIT on x86_64 and aarch64. Elsewhere, or with `--no-default-features`, `src/jit_off.rs` stands in: the same interface, doing nothing, and the build behaves exactly as an interpreter-only build. `build.rs` sets the `spark_jit` cfg when the feature is on and the target is supported. |
| `VmConfig::jit: JitMode` | Per VM: `Off`, `Auto` (default) or `Eager`. The default comes from `SPARK_JIT`. |
| `SPARK_JIT=0` / `off` / `false` | Default mode `Off`: interpreter only. |
| `SPARK_JIT=force` / `eager` | Default mode `Eager`: every function is compiled on its first call, and a running loop is entered at its first back-edge (on-stack replacement). Tests use this mode to push every program through native code. |
| `SPARK_JIT_DUMP=1` | Prints, to stderr, each function's profitability estimate, the reason for every refusal, and the Cranelift IR, IR size, machine-code size and codegen time of every compiled function. When a module is dropped, it prints totals: functions compiled, bytes, native entries and side exits. |
| `SPARK_JIT_DUMP=asm` | As `1`, plus the machine code of each function. |
| `SPARK_JIT_INLINE=0` | Machine code does not read or write containers itself; every container access goes through its Rust helper, as when the layout probe fails (see Container access). Read once per process. |
| `JitMode::available()` | Whether this build has a JIT at all. `JitMode::inline_containers()`: whether container access is inline in this process. |

Even in `Auto` and `Eager`, the interpreter runs alone in these cases:

- Debug interpretation: breakpoints, stepping, or `pause_on_error`. While
  the VM's debugger is armed (any breakpoint set, or a step pending) every
  call of that VM stays in the interpreter, also calls of files without
  breakpoints, so emitted signals and sent messages carry the sender's
  stack for the debugger.
- Critical write-back sequences in progress: the interpreter polls only
  outside them.
- Functions the JIT declines to compile: over a compile budget (see
  Compile budgets), too many registers, or an unsupported shape.
- Functions it has abandoned after repeated deopts.
- In `Auto` only: functions it judges unprofitable (see Tiering).
- Calls made with too little native stack left (see Native stack).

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
| `jit/analysis.rs` | Decides how each instruction runs (`Plan`): natively, as an inline container access, as a plain copy, as a native call, or through a helper. It also computes liveness, block-entry register states, entry points, fuel segments and the profitability estimate. |
| `jit/translate.rs` | Emits Cranelift IR, compiles it, and keeps the code table. |
| `jit/ctx.rs` | `JitCtx`, the `#[repr(C)]` block the machine code and the helpers share. It also holds the value-layout constants, checked against `Value` at compile time and at startup. |
| `jit/layout.rs` | The container layout probe (see Container access). |
| `jit/stack.rs` | The native-stack allowance (see Native stack). |
| `jit/helpers.rs` | `extern "C"` functions called from machine code. They are thin wrappers that rebuild safe references and call the interpreter's own functions (`vm::get_index`, `vm::set_index_field`, `vm::call_host`, ...). |
| `jit/step.rs` | Generic helper: runs one instruction exactly like the interpreter, on the register file. |

### Tiering

Each function has a heat counter. Every call adds 1. In the fast loop,
every 64th backward branch polls. At 400 the function is compiled. In
`Eager` mode the first call or the first back-edge is enough. A native
call to a function without code compiles it only if it is hot too (or in
`Eager` mode): a cold callee is left to the interpreter, so one hot
caller cannot compile its whole call graph at once.

A poll leaves the interpreter's fast loop. A function that was refused
or abandoned never runs as machine code again (that status is never
reset), so when a batch of back-edges runs out inside such a function,
the fast loop starts the next batch without polling
(`JitState::never_native`, one check per 64 back-edges). Otherwise the
loops of refused functions would pay a fast-loop exit every 64 iterations
(about 1% on `alloc`). Other functions are unaffected: the check is
about the function running at that moment.

A function whose code side-exits more than 64 times is abandoned and
stays interpreted. Only exits that say something about the code count:

- *Soft* exits do not: running into the native stack floor, the depth or
  register limit (the interpreter makes the call, and maybe raises the
  error), or a callee without code — unless that callee will never get
  code, in which case the call would exit every time and does count.
- Faults do not (the program ends or the host handles the error).
- The count decays: it halves after every 2^20 instructions of native
  work, so rare exits in a long-running function never add up to 64.

**Profitability (`Auto` only).** Before compiling, `JitState::profitable`
estimates what machine code would save (`analysis::Profile`). Each
instruction inside a loop (or in the whole function if it has none) adds
its expected saving per execution, in half nanoseconds, measured on an
i9-10900KF with small loops of each kind run interpreted and forced
through the JIT:

| Instruction runs as | Saving |
|---------------------|--------|
| Inline machine code (arithmetic, branches, plain moves) | +1.5 ns (0.3 against 1.7 ns) |
| Inline container access | +3 ns |
| Native call to a function with machine code | +11 ns (call and return about 13 ns cheaper) |
| Host call; map lookup (`get`, `get_or`, `has`, `remove`) through its lean helper | 0 (the same work in both tiers) |
| Other lean helpers (containers, maps, allocation, copies of heap values) | −2 ns |
| Generic `jit_step` helper | −12.5 ns (about 14 ns, against 1.5 ns) |

Each level of loop nesting multiplies an instruction's weight by 4 (up to
three levels), because inner loops run more often. The function is
compiled only if its own weighted sum is positive. A call to a callee
that will not get machine code itself (not profitable, refused or
abandoned; cycles are assumed profitable, and the check looks at most 24
calls deep) does not save a native call's +11 ns but costs a nested
interpreter run (see Calls), about 50 ns more than the interpreter's own
call (−50 ns, `Saving::Nested`). So a caller is judged on what it
gains itself; an uncompilable callee no longer keeps its callers
interpreted, and no longer drags them out of machine code on every call.

Helper calls cost more than the interpreter's inline handlers because
machine code writes back the registers it keeps in CPU registers before
the call and reloads them after it, and `jit_step` also decodes the
instruction a second time. So a loop dominated by map updates or string
building runs faster interpreted. Of the cross-language benchmarks,
`nbody`, `sieve`, `particles`, `mandel`, `fib`, `hostcall` and `alloc`
compile in `Auto`; `map` and `strings` stay interpreted (`strings` is
slower forced through the JIT, `map` about 6% faster, below what the
estimate can tell apart). The analysis is done once per function and kept
for the compiler. In `Eager` mode every function is compiled regardless,
so the tests cover all of them.

**Compile cost (`Auto` only).** Compiling costs about 250 µs per function
plus about 1.3 µs per bytecode instruction (Cranelift, the host-entry
wrapper, code memory; measured by compiling 200 functions of 10 to 650
instructions). A function that gains a few nanoseconds per call or loop
iteration earns that back only after tens of thousands of them, far
beyond the 400 of `HOT`: a program of 1000 small functions, each running
8000 iterations of a 5-instruction loop, ran 5 times slower compiled. So
when a profitable function first gets hot, `JitState::pays_off` compares
the heat it has spent (calls and loop iterations) with the compile cost
divided by its estimated gain per call or iteration, and lets it run
interpreted until the two match: the break-even rule of the "ski rental"
problem, which never loses more than twice what the better choice in
hindsight would have. Then it is compiled. A loop body gaining 100 ns per
iteration still compiles at `HOT`; one gaining 5 ns waits for about 50000
iterations. (Nested loops weight inner instructions by 4 per level, so
their gain per iteration is an overestimate, which only compiles them
sooner.) A function that machine code calls while it has none (a nested
interpreter run, about 50 ns more per call) also saves those runs once
compiled, so it breaks even sooner (it is looked at again within `HOT`
calls of the first such call).

The interpreter enters machine code in two places:

- **At pc 0**, for a call.
- **At a loop header** that is the target of a backward branch. This is
  on-stack replacement (OSR).

Each such pc is an *entry*. Compilation is lazy and happens once per
function and module. Every entry of one function shares one body of code.

### Coroutines

A function that *suspends* (it waits, or calls a function that does; see
`spec.md` §8.1) is refused with the reason `waits (a coroutine body)`.
Suspending means leaving the function with its frames intact and
re-entering it frames later; the interpreter's frames are plain data that
the VM moves into the coroutine and back, while native frames live on the
machine stack and cannot be parked. Nothing a native function calls can
wait (a callee that waits would make its caller suspending too), so no
native frame is ever on the stack when a coroutine suspends. Everything a
coroutine calls that does not wait is compiled as usual, and native code
can start, stop and query coroutines (`StartCo` and `CoOp` run through the
generic step helper with the instance's coroutine table in the context).
The `Wait` instruction only occurs in suspending functions, so it never
reaches the translator.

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

**Loop headers prefer plain state.** A register that is dead at a loop
header but written only as a plain value inside the loop enters the
header as *plain* rather than *memory*, so the body writes it without a
drop check. Edges into such a header (including OSR entry stubs) must
then guarantee that the slot holds no heap value. One OR of the tag
bytes of those slots tests that (heap tags have bit 3 set). If one does
hold a heap value, the edge does one of three things, chosen at compile
time per register:

- **drops it** on the spot, when that drop cannot be told apart from
  the interpreter's later one (see "Dropping dead values early" below);
- **enters the plain copy** of a versioned loop, whose states are
  computed without preferences, so the body's write drops the value at
  the same instruction as the interpreter (see "Loop versions");
- otherwise **side-exits softly** to the header, and the interpreter
  runs the loop.

Which registers a header prefers is decided in two steps
(`analysis::analyze`):

1. A first forward pass computes the states with no preferences at all.
2. A second, local pass starts with every non-parameter register plain
   and adds no entry stubs. It shows whether a register can arrive at
   the header holding a heap value along an ordinary path from outside
   the loop (*at risk*).

A register at risk stays preferred only if it can be dropped early or
the loop is versioned. Otherwise it enters in memory, because every
entry would side-exit. The same preferences apply at the block where a
`while` loop is entered from outside (its test at the bottom).

#### Dropping dead values early

The interpreter drops a register's old value exactly when the register
is overwritten. Machine code may drop it sooner, on the edge into a loop
header, if nothing in between could tell. `analysis::early_drops`
computes this as a backward greatest fixpoint over the plain copy's
states. A register is droppable at a block's entry if every path from
there either:

- overwrites it before any instruction that may change the heap (one
  that `fact_kills` says kills a fact, or a register clobber, except a
  call of a *quiet* function: see below); or
- reaches a `Return` of a frame that clears its registers on return
  (register 0 excluded when the receiver is kept).

A call of a quiet function (`analysis::Callees::quiet`) does not stop a
path. Quiet is a straight function (see "Instruction budget") that
leaves no heap value behind (`heap_free_calls`) and whose instructions,
analysed with nothing known about its registers, kill no fact and call
only quiet functions. Its only heap effects are its own drops of stale
values in its frame, and nothing in it reads a reference count. The
registers it clobbers keep what is known about them from later on.

A path that faults or ends otherwise allows nothing. Along such a path
the earlier drop is invisible:

- only a copy on write reads a reference count (`Rc::strong_count` and
  `Rc::get_mut` in `StructValue::make_mut`), and no instruction on the
  path copies;
- the allocation meter is cumulative and never gives bytes back, so
  freeing sooner changes no budget decision;
- a `Value` drop runs no user or host code (see "What the JIT relies
  on").

The drop costs one tag test on the edge. The cold side calls
`jit_drop_slot` for each register (`Tr::drop_stale`), and the guard
facts survive it: the values are dead, so no fact is about them, and a
container a fact names is still held by that fact's own slot. In the
swarm combat phase this removes about 40 000 soft exits per run. Default
mode then runs at force mode's speed (0.21 ms per frame against 0.33
before). The test on the edge costs loops that are entered often and
mostly run zero or one iteration: swarm's flocking phase is about 1.5%
slower for it (0.2345 against 0.2295 ms per frame).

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
  - inlined builtins: `sqrt`, `abs`, `floor`, `ceil`, `min` and `max` of
    ints (not of floats: their NaN and signed-zero results would have to
    match Rust's `f64::min` bit for bit), `clamp`, `lerp`, int↔float
    conversions, `vec2`/`vec3` constructors, `length`,
    `length_squared`, `dot`, and for `vec2`/`vec3` `normalized`,
    `distance` and `lerp` (and `vec3` `cross`), computed as glam does
    (`normalized`: the reciprocal of the length, zero unless it is finite
    and positive; `lerp`: `a * (1 - t) + b * t` in f32; `distance`: the
    f32 length of the difference), so the results match bit for bit.
* **Inline.** A container access done by machine code itself, behind
  guards (see Container access):
  - element reads and writes of plain kinds, on local and global arrays,
    including the fused array-of-struct forms (`a[i].x`, `a[i].x = v`);
  - struct and enum field reads, struct field writes;
  - `len()` of an array, enum tag tests (`match`);
  - `for x in array` over plain elements.
* **Copy.** A `Move` or global access of a heap or unknown value. A
  `Move` goes to the lean helper `jit_move`, which stores a copy of the
  source the way the interpreter does (a reference-count increment for
  heap values, the reference swapped in place when the destination holds
  the same variant): about 4 ns, against 14 ns through `jit_step`. Global
  reads and writes of such values go through `jit_step`.
* **Call.** `Call` to a Spark function runs natively; see below.
* **Lean helper.** Container accesses that cannot be inline (heap
  elements and fields, a failed guard's slow path, or inline access
  switched off) and host calls get dedicated helpers with few arguments:
  - field reads;
  - array/element reads and writes (also through globals);
  - indexed field writes;
  - map access, allocation, `push`/`pop` (see Maps, Allocation);
  - `Move` of a heap value (see Copy);
  - host calls.

  Each helper handles the common case directly (an element of the
  array's own kind, in bounds) and otherwise calls the interpreter's
  function for that instruction, which produces the same errors.
* **Step.** Everything else goes through `jit_step`, which runs the
  instruction with the interpreter's own code on the register file:
  - allocation (`NewArray`/`NewStruct`/`NewVariant`/`NewMap`, `Concat`);
  - map access;
  - `ForEach` over heap elements, `ForMap`;
  - `Print`, `Send`, `Broadcast`;
  - `Take`, the `Clear*` instructions, `CheckSame`.

### Container access

Machine code reads arrays, structs and enums in place. Every access
starts from a register or global slot and checks, in one straight line
with no call in between:

| Guard | Fails when |
|-------|-----------|
| Value tag of the slot | it is not an array (struct, enum) |
| Array storage kind | the array stores another kind (the element type the code was compiled for is not what the array holds, e.g. an empty `[]` that has not adopted a kind yet) |
| `RefCell` borrow flag | a read finds the array mutably borrowed, a write finds it borrowed at all (the host holds a borrow) |
| Bounds | `idx >= len`, compared unsigned, so negative indices fail too |
| Element or field tag | a `Value` element or field is not of the expected plain class |
| Field count | the struct or enum has no such field (never, for well-typed code) |
| Copy on write | a struct field write finds the struct shared (`Rc` strong count ≠ 1 or any weak reference): the helper copies it |
| Old value | a field write would overwrite a heap value: the helper drops it |

A failed guard either side-exits (the interpreter re-executes the
instruction and raises the error, e.g. `index 8 out of bounds for array
of length 8`) or branches to the instruction's lean helper, which
completes it with the interpreter's code. Either way the outcome is the
interpreter's.

**Guard facts.** Within one straight line of machine code, a guard that
passed is not checked again. The translator keeps a table of what the
guards already passed prove (`Facts` in `jit/translate.rs`):

| Fact | Key | Says |
|------|-----|------|
| array | register (with its definition generation) or global | the slot holds an array of storage kind *k*, readable (or writable: not borrowed at all), with data pointer *d* and length *n* |
| struct | `arr[idx]` (array key + index register and generation) or a register | the value is a struct (or enum) at address *a*; fields `0..p` exist; optionally: nothing else references it (copy on write would write in place) |
| field | struct key + field number | the field holds a plain value of class *c* |

A later access with the same key reuses the pointers and skips the
guards the fact covers: `p[i].x` then `p[i].y` then `p[i].z` checks the
array, the bounds, the element tag and the field count once. Bounds are
not a fact of their own: a struct fact for `arr[idx]` was only made
after `idx < n` passed, for that value of `idx`.

Facts end (the *kill rules*, applied in one place each):

* **at block boundaries**, by the forward dataflow described in "Facts
  across blocks" below. A block starts with the meet (intersection) of
  the facts on its incoming edges. Entry points and loop headers reached
  by back edges start from nothing, unless they are a hoisted loop copy,
  which starts from what its pre-header proved;
* **every helper call** (`Tr::call_helper`: steps, lean container
  helpers, drops, `push`, `pop`, host and builtin calls, the budget
  helpers) and **every Spark call** (native or not). Only `call_pure`
  (the libm math functions, which touch no memory) keeps them. Anything
  that can grow, shrink, clear, reallocate, re-kind, borrow, replace or
  share a container runs in a helper or a callee, so this covers every
  way an array or struct can change behind machine code's back;
* **a definition of a register** a fact is keyed on (the array register,
  the index register, the struct register): its generation changes, and
  facts with the old generation are dropped. A global's array facts end
  only at helpers, calls, `SetGlobal`, and joins where another incoming
  edge lacks them: within machine code an array global is written only
  by helpers;
* **an inline field store** to field *f* of struct *s* leaves the field
  fact (*s*, *f*, class of the stored value) and drops every other fact
  about field *f* that names a *different* class: another key may be the
  same struct (`p[i]` and `p[j]` with `i == j`), so a fact for it is
  kept only if it still says what the field now holds. Element stores
  change no fact: the inline store only replaces a plain element by a
  plain one of the array's kind in place (anything else is the slow
  path, a helper);
* **the rejoin after an inline store's slow path** keeps the facts from
  before the store minus what that helper can change: after a field
  store's helper (`set_index_field`, the `SetField` step), which writes
  one value slot of a `Values` array or a register and may replace the
  element by a copy but never reallocates, re-kinds or borrows an array
  beyond its own call, the array facts stay and the element and field
  facts of other array elements (and of the stored-to register) end;
  after a whole-element store's helper nothing stays. The stored-to
  struct's own facts survive (`Tr::reprove_store`): after the helper,
  the slow path proves them again (array tag, storage kind and no
  borrow, bounds, struct tag, field count, uniqueness) and passes the
  new pointers to the join as block parameters, the fast path passes its
  own. These guards cannot fail after the helper returned (it returns
  only after a `try_borrow_mut`, an in-bounds index into `Values`
  storage holding a struct with the field, and `StructValue::make_mut`,
  which leaves the struct with one strong and no weak reference); if one
  did, the code would leave *after* the store (`Fail::After`: at
  `pc + 1`, with the fuel of a run that completed `pc`). The stored-to
  struct's field facts hold on both paths: the helper wrote the same
  field with the same class, and a copy on write copies the others. So
  `p[i].x = a` then `p[i].y = b` then `p[i].z = c` checks the array,
  the bounds and the element once, also when the first store took its
  slow path; nbody's inner loop runs about 20% faster for it.

`JitStats::fact_hits` counts, at compile time, the guards left out
because a fact proved them (array lookups and element lookups reused,
field accesses that needed no check); the tests assert it on the shapes
above.

Why reusing a pointer is sound:

- **The container outlives the fact.** Every fact is keyed on a slot
  that holds a strong reference (a register or global), and the fact is
  dropped when that slot is redefined.
- **Nothing ran in between that could change it.** On every path from
  the guard to the reuse, no callee or host code ran, and no helper ran
  except at the joins named above. In machine code only helpers change
  reference counts or borrow flags. The joins that keep facts after a
  helper are of three kinds:
  - **Dropping a value** (a register's previous value, or a dead
    register on a loop edge). A drop lowers counts and releases
    borrows. It cannot free a container a fact names, because that
    fact's own slot still holds the container. Dropping runs no code
    that could reach one (invariant 13).
  - **Closing a write-back sequence.** This touches no container.
  - **A field store's helper.** It writes one field of one struct, and
    when the struct is shared it first copies it. A copy *raises* the
    reference counts of the copied struct's heap fields, so "helpers
    only lower counts" is not the argument. What matters is which facts
    survive. Element facts end, except for the stored-to element, which
    is proved again. Array facts stay: no array is reallocated,
    re-kinded or borrowed beyond the call, and an array whose count
    rises is a reference type, so sharing it changes nothing. The
    stored-to struct's uniqueness fact is proved again after the helper.
    The facts that could be affected are the uniqueness facts of other
    structs. A struct with a uniqueness fact has a strong count of 1, so
    the only reference to it is the slot or element the fact is keyed
    on. It therefore cannot also be a field of the struct being copied:
    that would be a second reference. So the copy raises no count that a
    surviving fact relies on. Structs are copied by value elsewhere, so
    a struct nested in a field is itself shared or copied, never aliased
    by a uniqueness fact.
- A callee that shrinks, grows, clears, replaces or shares the array is
  always seen: a call kills every fact, and the access after the call
  reloads and re-checks everything.

#### Facts across blocks

Guard facts are a forward dataflow problem over the function's blocks,
solved in a single pass (`Tr::entry_facts`, `Facts::meet`).

- **Order.** Blocks are translated in bytecode order. Every edge into a
  block is then either a forward edge from a block already translated,
  or a back edge.
- **Forward edges.** Each forward edge records the facts at the jump.
  The target starts with their meet: the facts present on every edge,
  with identical keys, generations and values. A fact's values (data
  pointer, length, struct address) are SSA values. An identical value
  on every incoming edge was defined in a block that dominates them all,
  so it is still available at the target.
- **Entry points and loop headers.** An entry point (reached by entry
  stubs, which prove nothing) and a loop header reached by a back edge
  start with no facts. The hoisted copy of a versioned loop is the
  exception: it starts with what its pre-header proved (below).
- **No fixpoint is needed.** Facts never flow around a back edge into a
  plain header. In a hoisted copy, the pre-header facts reach the header
  from the back edge only if the body never kills them. The planner
  establishes this beforehand from `fact_kills`, which is the per-loop
  kill summary, and the translator checks it as it goes.

`JitStats::facts_carried` counts the facts that entered blocks this way.

**What kills what** (`analysis::fact_kills`). This is the one place that
says which facts an instruction may invalidate under its plan. The
translator applies it after every instruction, and the loop planner uses
it to decide which facts a loop keeps:

| Plan | Instruction | Kills |
|------|-------------|-------|
| Native | `SetGlobal` (may drop what the global held) | everything |
| Native | anything else (plain arithmetic, branches, `call_pure`) | nothing |
| Inline | reads, `len()`, enum tags (a failed guard leaves machine code) | nothing |
| Inline | field stores (`SetIndexField`, `SetGlobalIndexField`, `SetField`): the slow path writes one field, possibly copying the struct | element facts; array facts stay |
| Inline | whole-element store `SetIndex` of a plain value whose array a write fact proves (kind and borrow state): no slow path; an index out of bounds is a fault, so it leaves machine code and the interpreter raises it (no check at all under a range fact) | nothing |
| Inline | any other `SetIndex` (the helper may re-kind the array) | everything |
| Inline | `ForEach` (drops the loop variable through a helper) | everything |
| Copy, Step, Call | everything else, including lean helpers for maps, allocation, `push`/`pop` and moves, and every Spark call | everything |

On top of the table, every helper call kills structurally
(`Tr::call_helper`), and a definition of a register a fact is keyed on
bumps the register's generation. The table is an over-approximation of
what the translator kills: a block can only lose facts the planner did
not count on. If a hoisted copy ever lost a pre-header fact, the
translator would refuse the function (`base_lost`, a translation
failure that the tests assert never happens), rather than use a stale
pointer.

#### Loop versions

An innermost loop can be compiled twice behind a *pre-header*
(`analysis::plan_loops`, `Tr::preheader`). It qualifies when:

- its body is at most 400 bytecode instructions;
- it contains no other loop header;
- it is entered from outside at exactly one block: its header, or a
  test at the bottom that leads only to the header or out of the loop
  (a test of several blocks, `while a and b`, is not copied);
- its body keeps something worth hoisting.

The pre-header checks, once per entry:

- **every array the loop's inline accesses use**, held in a register the
  loop never defines or in a global: tag, storage kind, and borrow state
  (not borrowed at all if the loop writes the array);
- **for a counted loop** (`ForPrep`…`ForLoop`, with or without a step,
  counter registers not defined in the body) whose counter indexes such
  an array: `x <u len && end <= len`, plus `step > 0` for a stepped
  loop. Every value the counter takes at the header then lies in
  `[x, end)`, so one range check replaces the per-iteration bounds
  checks (a *range fact*). `<u` is an unsigned comparison, so a negative
  `x` fails it;
- **for a loop with inline stores** and nothing that could open a
  write-back sequence: that none is open (`no_critical`), so the stores
  skip that check.

If every check passes, the pre-header enters **copy A**, which starts
with those facts and leaves out the guards they cover. If any check
fails, it enters **copy B** through `to_b`. Copy B is translated with no
loop facts and in the states computed without loop-header preferences,
so it checks everything as usual.

The pre-header has no effect the interpreter could see:

- it writes nothing to the register file;
- it charges no fuel (the header's segment is charged in either copy);
- it never leaves machine code;
- a failed check only selects the slower copy;
- faults, error messages, instruction counts and budgets are
  identical, because both copies run the same instructions with the
  same exits.

`JitStats::hoisted_entries` and `loop_fallbacks` count the entries into
each copy at run time, and `hoisted_loops` / `versioned_loops` count the
loops at compile time.

Further rules:

- **Copy A never loses a pre-header fact.** The planner drops every
  array fact if anything in the body kills everything, and the
  translator refuses the function if a pre-header fact is lost in
  copy A (see above).
- **Edges leaving the loop.** These come from either copy. A block after
  the loop therefore joins the plain copy's states too (`alt` in
  `analysis::forward`), and a register that copy B leaves in memory is in
  memory after the loop.
- **Loops entered at the bottom.** A `while` loop whose test is at the
  bottom is entered at its test block. It is inverted: edges from
  outside enter an extra copy of the test block, whose edge into the
  body goes through the pre-header. A loop that runs no iteration pays
  for the test only, not for the pre-header checks. An entry stub at
  the header of such a loop enters copy B.
- **OSR.** Entry stubs at the header of a versioned loop enter the
  pre-header like any edge from outside, so a loop entered by on-stack
  replacement runs hoisted too.
- **Stale heap values.** On an edge into the loop, a stale heap value in
  a register that copy A expects plain selects copy B (see "Loop
  headers prefer plain state"). Copy B's writes drop it at the same
  instruction as the interpreter.
- **Hoisted values in registers.** The hoisted data pointer and length
  stay SSA values defined in the pre-header. Cranelift's register
  allocator keeps them in registers across the body, or spills them
  when registers run out.

Budgets (see "Compile budgets"):

- versioning doubles a loop's code, so at most 1 200 bytecode
  instructions per function are versioned;
- a versioned translation that exceeds the IR budget is retried once
  without versioning, and both attempts count against the module's
  budgets;
- code size stays linear in the number of loops (`tests/jit.rs`:
  `versioned_loops_cost_linear_code`).

`tests/jit.rs` tries to break these rules with differential tests
against the interpreter (two registers or a global and a register naming
the same array, `p[i]`/`p[j]` with equal indices, field stores of
different classes through aliases, a callee or host function changing
the container between two accesses, shared structs copied mid-loop,
store slow paths followed by reads) and with the random program
generators, which mix those shapes into loops.

**Struct shapes (not implemented).** We considered checking a
struct's type once, with one compare of its `Rc<StructType>` pointer
against the type the code was compiled for, in place of the field count
and the per-field tag checks. It was not done, for two reasons:

- **The field count is already almost free.** It is checked once per
  struct fact, for every field the static type has (`Tr::struct_hint`),
  not once per field. A pointer compare would cost the same load and
  compare.
- **A type does not prove field tags.** A field declared `float` holds
  `Unit` between a `ClearField` and the store that follows it (an
  in-place update of a heap field), and the tag of each field is only
  kept right by the type checker and by every helper that writes fields.
  Invariant 2 forbids trusting the type checker for memory safety, so
  machine code would still need a tag check before using a payload.

Making shapes sound would require a VM invariant enforced at run time:
every field store, inside and outside the JIT, keeps a field's tag
equal to its declared class whenever machine code can observe it. On
top of that, a field could never be cleared in place. Every `ClearField`
and `Take` path in `vm/` would need checking for this, and types that
are equal by fingerprint but distinct `Rc`s (one per module, so hot
reload and imports) would always fail the pointer compare. The tag
checks that remain cost one byte load, one compare and one never-taken
branch per field read, and a field fact skips the check while it holds.

**Layouts.** `Value` (`repr(C, u8)` with the JIT), `Array` (`repr(C,
u8)`), and the single-allocation `StructValue`/`EnumValue` have defined
layouts. The types they are built from do not: where `Vec` keeps its
pointer and length, where `RefCell` keeps its flag and how it encodes
borrows, where `Rc` keeps its counts (for arrays and structs: the
ahead-of-time code copies and releases shared ones inline), which word
of a fat pointer is the length. These are probed instead of hard-coded (`jit/layout.rs`): at
startup the probe builds known objects with documented APIs only
(`Vec::as_ptr`/`len`, `RefCell::borrow`/`borrow_mut`, `Rc::clone`/
`downgrade`/`get_mut`, ...), finds each field by looking at their memory,
and checks the result on independently built objects of every array kind
and struct and enum sizes. On any mismatch — a field it cannot locate
uniquely, two objects that disagree, a borrow encoding other than
"0 free, positive shared, negative exclusive" — container access stays in
the Rust helpers for the whole process, exactly as with
`SPARK_JIT_INLINE=0`. A unit test fails if the probe stops matching on
the toolchain the crate is built with, and `tests/jit.rs` runs its whole
suite a second time with `SPARK_JIT_INLINE=0`, so the fallback is
always tested.

The alternative considered was to own the layouts outright: replace
`Rc<RefCell<Array>>` and the struct `Rc` with `repr(C)` types of our own
(a header with count, borrow flag, kind and length, then the elements)
whose layout the compiler cannot change. That removes the probe and its
fallback, but every container operation in the interpreter, the host ABI
and the engine bindings would move to the new types, so it was left for
later.

The `Value` layout itself is checked at startup too
(`ctx::layout_matches`: tags and payload offsets of every plain class);
on a mismatch nothing is compiled. A build without the JIT leaves
`Value`'s layout to the compiler, which is a few percent faster for the
interpreter on array-heavy code.

### Maps

Map instructions run through lean helpers (`jit/helpers.rs`, "Maps"):
`jit_map_get` (`m[k]`, `m.get(k, d)`), `jit_map_has` (`has`, `remove`),
`jit_set_map` (`m[k] = v`) and `jit_for_map` (one step of `for k, v`).
Machine code writes back only the operand registers (not every dirty
register, as `jit_step` does), and `has`/`remove` return their bool in a
machine register. Each helper does the common case first and leaves
every fault to the interpreter's own functions (`vm::get_map`,
`vm::map_fault`, `builtins::map_set`), so messages are the
interpreter's; `m.get` writes the found value straight into its
register (building it first as an `Option<Value>` and moving it costs a
store-forwarding stall per call: 18 ns instead of 8.7 per `get`).
`jit_set_map` is metered like the interpreter's insertion (a new entry
is an allocation): it takes the fuel and returns what is left, and ends
a write-back sequence as the interpreter does. `JitStats::map_helpers`
counts the instructions compiled this way.

Measured on an i9-10900KF (release, 4 M operations on a 1024-entry
`{int: int}` map, loop overhead subtracted): `get` 8.7 ns per operation
in machine code against 8.8 in the interpreter, `has` 6.5 against 7,
insertion 12 against 9.2, a `for k, v` step about 2 ns slower. So the
cost model counts lookups (`get`, `has`, `remove`) as neutral and
insertion and loop steps like other lean helpers (−2 ns): a loop that
does integer arithmetic around its map accesses compiles and runs about
25% faster (`map.spk`'s integer part: 77 → 59 ms), while one that
builds string keys (`str`, `+` through `jit_step`, about 13 ns each)
stays interpreted.

**An inline integer-key path** (no helper call for `get`/`has` on an
`{int: int}` map) would need `map.rs` to guarantee, and the layout probe
to verify, a fixed layout of `SparkMap` for integer keys: the offset of
the storage discriminant that says "integer keys" and whether the
direct-index or hashed table is in use; for the direct table, its base
key, slot count and slot array (entry positions, with the "empty"
encoding); for the hashed table, the slot array, its mask, the 26-bit
position encoding and the hash function (fixed and simple enough to
compute in IR); the entry array's pointer and the `Entry<i64>` layout
(key, then a `Value`, with the encoding of a removed entry); and that a
lookup never changes any of it (no lazy re-sorting or compaction on
reads). Plus the `RefCell` borrow flag of the map, as for arrays. None
of this is promised by `map.rs` today, and the helpers already cost what
the interpreter does, so the gain would be the call (about 3 ns of
8.7).

### Allocation

`NewStruct`, `NewVariant` and `NewArray` go through one lean helper,
`jit_new`, which calls the interpreter's `vm::new_struct`,
`vm::new_variant` or `vm::new_array`; `push` goes through `jit_push`
(`builtins::array_push`) and `pop` through `jit_pop`. The allocation is
charged by the same `Meter::alloc` calls, which also charge the work,
so `jit_new` and `jit_push` take the fuel and return what is left (like
`jit_set_index_field`): an allocation or instruction budget runs out at
the same instruction with the same message, and the memory charged is
the interpreter's to the byte. `pop` allocates nothing; its faults (empty
array, host borrow) come from the builtin itself.
`JitStats::alloc_helpers` counts the instructions compiled this way.

Measured on an i9-10900KF (release, `SPARK_JIT=force` against
`SPARK_JIT=0`, user+system time): 2 M struct literals 54 against 76 ms,
1 M three-element array literals 50 against 58 ms, 2 M `push` with 1 M
`pop` 39 against 56 ms. `alloc.spk` compiles in the default mode now
and takes 460 ms instead of 515 (user 325 instead of 381; the 130 ms of
system time are the kernel's page faults while the 200 000-element array
grows, the same in every mode). The cost model counts these as lean
helpers (−2 ns per execution).

### Host calls

`jit_call_host` calls the host function inside `catch_unwind` and moves
its result into the destination register inside the same closure. The
earlier version returned the `Result<Value, String>` out of
`catch_unwind` and stored it afterwards: two whole-value moves of a
result the host function had just written piece by piece, each a
store-forwarding stall, which cost about a third of a call (10 M calls
of `host.noop`: 133 ms against 95 now; the interpreter takes 141). An
out-of-line function for the store costs about 1.2 ns more per call and
a typed in-place store (as the interpreter's `call_host_into` does)
1.1 ns more than the plain `put`, so a seemingly equivalent move of the
store "inside the helper" can end up slower than the original.

### Calls

A native call between compiled functions uses Cranelift's `tail` calling
convention on an internal entry:

```
internal(ctx, base, fuel, depth_left, entry, [retp], plain args...) -> (fuel_out, ret...)
```

The fields work like this:

- **`base`** points at the callee's register window, which overlaps the
  caller's argument registers exactly as in the interpreter.
- **Plain arguments** arrive in machine registers and are never written
  to memory unless the callee needs them there.
- **`retp`** is where a memory-class result goes; functions with a plain
  or unit result have no such parameter, so on x86-64 their first plain
  argument still travels in a register.
- **`fuel_out < 0`** means a callee side-exited. The stack is unwinding,
  and every native frame on the way out turns itself into an interpreter
  frame.

Before a call the caller checks one number, `depth_left`, and passes one
less to the callee. `jit::enter` sets it to the smallest of three
allowances, so this one check bounds all three:

- the interpreter's call depth (`max_call_depth`; the rest of the
  interpreter's depth, `depth_bias`, stays in the context for nested
  runs and traces);
- the register stack: each native call moves the window up by fewer
  than `max_frame_regs` slots (the largest `num_regs` of the module; the
  translator refuses a call whose argument window does not lie inside
  the caller's frame), so `d` more levels fit below `max_registers` and
  the reserved register vector if `(d + 1) × max_frame_regs` slots do;
- the native stack: every level whose frame fits in `stack::FRAME_UNIT`
  (256 bytes) takes at most that much, so `d` more levels stay above the
  floor if `d` units fit between the entered function's frame and the
  floor. A function with a larger frame that makes calls is compiled a
  second time with a prologue check `sp >= floor + depth_left × 256`
  (soft exit at pc 0 when it fails), which keeps the invariant below it.

When `depth_left` reaches 0 the caller side-exits *before* the call (a
soft exit). The interpreter then repeats the call and raises the same
error, or keeps going (the register and stack allowances are not
language limits: the interpreter checks the real limits and machine
code is entered again with a fresh allowance).

**After a call.** The callee returns the fuel left. A call that ends a
fuel segment (the next instruction starts a new one in the same block)
merges that segment's check into the call's: one `fuel < need` test,
with a cold path that tells a callee side exit (`fuel < 0`) from a
budget about to run out (a soft exit at the next instruction, after the
result is stored). The next instruction then skips its own check.
Registers above the argument window may hold anything after a call; the
caller forgets what it knew about them, except that a callee proven not
to leave heap values in the register stack (`analysis::heap_free_calls`:
plain parameters, plain or unit result, no allocation, transitively
over its own calls) leaves the caller's knowledge of which registers
are heap-free intact, which saves the drop checks before their next
write.

The callee is found in the module's code table. If it has no machine
code (cold, refused or abandoned), the call goes through
`jit_call_interp`: the interpreter runs the callee *nested* under the
machine code, on the same register stack (`vm::call_nested`), and
returns to the native caller with the result in its register and the
fuel left. `jit::enter` reserves the register stack's capacity up to
`max_registers` plus one window before it takes pointers into it, so a
nested run never moves it (checked after every run). Depth limits and
messages are the interpreter's (`Vm::depth_base` counts the frames below
a nested run). A fault in the nested run returns with its interpreter
frames intact: the native callers unwind as after any callee that left
machine code, and `jit::enter` puts the nested frames on top, so the
message, trace and instruction count are the interpreter's. A cold
callee is compiled by the nested run's own hotness poll once it is hot.

The register stack is reserved only once some compiled function of the
module calls a function other than itself (the only way machine code
reaches a nested run): the capacity is address space on Linux with the
default overcommit, but committed memory on Windows and under strict
overcommit (about 25 MB at the default limit of 1 M registers).

The nested run is not possible when the register stack was not or could
not be reserved (no such call compiled yet, limits too large), inside a
write-back sequence, with too little native stack (128 KiB), at the
interpreter's depth limit, or when the callee's frame would pass the
register limit; then, before any effect, the caller leaves machine code
(a soft exit, `ctx::SOFT_NO_CODE`) and the interpreter makes the call.
`JitStats::interpreted_calls` counts nested runs, `JitStats::call_exits`
these exits. Only exits to a callee that will never get code count
towards abandoning the caller, and never exits caused by a limit of
the nested run itself (stack, depth, registers): deep recursion that
alternates between compiled and interpreted functions runs out of room
for nested runs at some depth, every time, without that saying anything
about the caller.

### Native stack

Native calls between compiled functions recurse on the machine stack;
helpers, host functions and the compiler run below the deepest native
frame. The interpreter's own frames live in the VM's register stack, so
it needs none of that. `jit/stack.rs` keeps native code inside a known
part of the real thread stack:

- The thread's stack bounds, both ends, come from the platform
  (`pthread_getattr_np` on Linux and Android, `pthread_get_stackaddr_np`
  on Apple platforms, `GetCurrentThreadStackLimits` on Windows). The
  platform's answer is queried once per thread and cached, whatever the
  stack pointer was at the time; each lookup checks the current stack
  pointer against the cached bounds, a few comparisons. On Windows the
  reported limits follow the current fiber, so there a lookup whose
  stack pointer lies outside the cached bounds queries again.
- If the stack pointer is not between them (a fiber, a coroutine or a
  signal stack the platform does not report), machine code is not
  entered and nothing is compiled; the function is polled again only
  after another round of heat, not at every call. A first call from a
  foreign stack does not disable machine code for the thread's own
  stack.
- On Linux the main thread's stack grows on demand, and the kernel keeps
  a guard gap (`stack_guard_gap`, 256 pages by default) between it and
  the mapping below. With a large stack size limit, glibc reports the low
  end as the end of that mapping, so the usable low end is taken to be
  256 pages higher.
- The *floor* is 256 KiB below the stack pointer at entry, but never
  closer than 256 KiB to the end of the stack. A native call below the
  floor side-exits softly and the interpreter makes the call.
- With less than 288 KiB left, machine code is not entered at all.
- Nothing is compiled with less than 1 MiB left (Cranelift's own
  recursion).
- Frames are bounded: a function whose native frame exceeds 64 KiB is
  refused.
- Where the bounds are unknown, the allowance shrinks to 64 KiB and
  native calls never compile.

The reserve covers the frame that crosses the floor plus the helpers it
calls. Host functions, `print` handlers and the compiler run there, so a
host function called from machine code may run up to 320 KiB (the
256 KiB allowance plus one native frame) deeper than the interpreter
would have called it, but always with at least 192 KiB of stack left.
Tests run native recursion on threads with 192–640 KiB of stack and from
deep host recursion.

### Compile budgets

Scripts are untrusted, so the work and memory a script can make the
compiler spend are bounded:

| Budget | Limit | When exceeded |
|--------|-------|---------------|
| Bytecode per function | 4 000 instructions | not compiled |
| Liveness table | 4 Mbit per function | not compiled |
| Registers | 4 096 per function | not compiled |
| Analysis work | 2 M units per function | not compiled |
| Entry stubs | 2 000 register loads per function | not compiled |
| Cranelift IR | 8 000 instructions per function | translation stops at once; not compiled |
| SSA values | 48 000 per function | translation stops at once; not compiled |
| Variables × blocks | 4 M per function (Cranelift's SSA maps, 16 MiB) | translation stops at once; not compiled |
| Native frame | 64 KiB | not compiled |
| Bytecode of one versioned loop | 400 instructions | the loop is compiled once, with every guard |
| Versioned bytecode per function | 1 200 instructions (each versioned loop is translated twice) | further loops are compiled once |
| Cranelift IR of a versioned translation | 8 000 instructions | translated again without versioning (both attempts count against the module) |
| Machine code per function | 40 bytes per IR instruction + 16 KiB | compiled again without optimizations; not compiled if still over |
| Code generation time of one function | 50 ms | this and every later function of the module are generated without optimizations |
| Analysis work per module | 50 M units | nothing more is compiled for the module |
| IR per module | 400 000 instructions | nothing more is compiled for the module |
| Code memory per module | 16 MiB of pages (each function's code and its host wrapper, each rounded up to whole pages) | nothing more is compiled for the module |
| Code generation time per module | 2 s | nothing more is compiled for the module |
| Functions per module | 2 048 | nothing more is compiled for the module |
| Code memory live in the process | 256 MiB of pages, counted as per module (all modules of all VMs; freed with its module) | further functions are not compiled |

**Refusal is decided before the expensive work.** The analysis
(`analysis::Work`) charges each phase before running it, from sizes
known at that point, and checks a lower bound of what is still to come
(one liveness pass, the per-pc sets, and the forward pass over the
location states: every block visited once, twice if there is a loop,
`registers × (2 + successors)` per visit) right after building the
blocks. A function whose estimate exceeds its budget is refused after an
`O(bytecode)` scan. After the location states are known, it refuses
functions whose entry stubs alone would load more registers than the IR
budget allows. A unit is about one register state joined or one bitset
word merged (2 ns on an i9-10900KF).

**Translation is bounded by the IR limits.** The translator checks the
IR instruction, SSA value and `variables × blocks` limits at every guard
and after every instruction and entry-stub load, and stops at the first
one exceeded. Every scan over all registers happens at most once per
instruction or block edge (bounded by the liveness table). A side exit
finds the registers to write back from a bitset of the dirty registers
(`O(registers / 64 + dirty)`), not by scanning every register.

**Refused work counts.** The analysis work and the IR built for a
function count against the module's budgets also when the function ends
up refused. A refused function is never analysed again.

**Code size and code generation time are bounded too.** Optimized
machine code takes 5–15 bytes per IR instruction. Past 40 (plus 16 KiB)
the optimizer has duplicated code; the function is generated again
without optimizations (`Backend::plain`, output and time linear in the
IR) and refused if that is still too large. A code generation slower
than 50 ms switches the module to unoptimized code generation for good.
The memory budgets count what the code really takes: Cranelift's JIT
module maps every finalized function (and its host wrapper) into fresh
pages, so a 300-byte function costs two pages. `JitStats::code_bytes`
is the machine code itself, `JitStats::code_memory` the pages charged.
The process-wide limit is an atomic counter of those pages, so many
VMs (or many hot reloads that keep their old modules alive) cannot pin
more than 256 MiB of code memory between them.

Measured on an i9-10900KF (release build, `SPARK_JIT=force`, whole
process): 400 straight-line division guards in one loop (`gq`) compile
to 57 KB of code in 22 ms and 18 MB peak memory (before the cold-path
rules below: 2.2 MB, 1.05 s, 300 MB); 800 shift guards are refused at
the IR limit in 6 ms and 12 MB (1.5 s and 561 MB before); 50 such
functions take 0.46 s and 33 MB in total (10.5 s and 137 MB before). A
function refused by the estimates costs well under a millisecond. A
module whose 600 functions are all hot (`Auto`) compiles 327 of them,
2.2 MB of code, in about 0.9 s before its IR budget is spent, at 43 MB.
`tests/jit.rs` asserts the work counters and code sizes
(`Module::jit_stats`, `Module::jit_code_size`) on these shapes rather
than wall-clock times.

**Hot reload.** The budgets belong to a module. Reloading a script
compiles a new module, which starts with fresh budgets, and the old
module's code memory is freed when it is dropped. Reloads are made by
the host (an editor action), never by a script, so a script cannot reset
its own budget; a host that reloads in a loop pays for each compile like
for the first.

**Compile time across modules is not bounded.** Every budget above
belongs to one module (2 s of code generation, 50 M analysis units),
except code memory, which is also bounded per process. There is no
process-wide limit on compile *time*: a host that loads `n` modules
(or reloads one `n` times) may spend up to `n × 2 s` compiling them,
and many modules hot at once compile one after another on the thread
that runs them. Only hosts create modules, so a script cannot multiply
its own budget; a host that loads untrusted modules in bulk should
bound how many it loads, or run them with `SPARK_JIT=0`
(`VmConfig::jit = JitMode::Off`).

**Memory.** What the JIT keeps, measured with `sparkrun`'s `SPARK_RSS=1`
(Linux `/proc/self/status`; release build, x86-64):

- *Per module, always:* 8 bytes per function (heat counter and status,
  `FnHot`), read by the interpreter on every call. Everything else per
  function (entry points, side-exit counts, profitability, the cached
  analysis, the code table machine code calls through) is made when the
  first function of the module gets hot (`JitState::lazy`), so a module
  run with `SPARK_JIT=0` or without hot code costs nothing more.
- *Per module, once something compiles:* the Cranelift backend (JIT
  module, two target ISAs, the compiler contexts), made at the first
  compile. The contexts keep the capacity of the largest function
  compiled since they were last made, for reuse; a compile that built
  more than 1 500 IR instructions releases them (`KEEP_CONTEXT_IR`):
  after compiling eight 700-line functions the live heap is 3.7 MB
  instead of 10 MB.
- *Per compiled function:* its code and host wrapper, whole pages (see
  the code memory budgets above), plus a few hundred bytes of
  bookkeeping.
- *Per VM:* the register stack's reserve for nested interpreter runs,
  only once a compiled function calls another (see Calls).
- *Per thread:* the cached stack bounds (a few words).

Two things look like JIT memory in RSS but are not held by it. The
first compile touches about 3.7 MB of Cranelift's own machine code in
the executable: clean, file-backed pages shared with every process
running the binary, which the kernel can drop (they show as `RssFile`,
or `RssShmem` for a binary on tmpfs). And the allocator keeps memory
the compiler freed: one tiny function adds about 250 KB of anonymous
memory, eight large ones 5.6 MB, of which only 0.7 MB is still in use
(`malloc_trim(0)` returns the rest; the JIT does not call it, as it acts
on the whole process's allocator). The binary's text is 2.2 MB without
the `jit` feature and 7.3 MB with it. Only the host's backend is built
(`host-arch`); `unwind` is required by `cranelift-jit` and friends, and
leaving out the `timing` default would save 13 KB.

**Cold paths do not recompute the hot path.** Each guard branches to
its own cold block, which computes the exit's pc and fuel and jumps to
an exit stub shared by consecutive exits that write back the same
registers (at most 16 registers are kept dirty at once, so a stub
writes back at most 16). Cranelift places a pure value where it is
first used in dominator order, so a value an exit writes back would be
recomputed inside the cold block, together with every pure value it
depends on that the hot path has not placed yet: with `n` guards along
one chain of arithmetic that is `n²` instructions, and as many live
ranges kept open to the cold blocks. So a cold block receives such a
value as a block parameter (*anchored*: `Tr::anchor_regs`) when
recomputing it would cost more than 64 instructions and leaves (the
loads and other non-pure values it reads, each kept live up to the cold
block), or when the function's total recomputation would exceed its IR
so far; cheaper values are recomputed (passing everything costs about
10% on `nbody`). Two details make this work. Cranelift removes block
parameters that receive the same value on every edge, which is every
parameter of a block with one predecessor, so each cold block has a
second, never-taken predecessor (`brif` on the always-zero
`JitCtx::zero` byte) that passes zeros (`Tr::keep_params`). And a guard's
continuation is sealed as soon as its only predecessor is known, so the
size walk sees real values rather than SSA placeholders. Code size is
then linear in the number of guards, helper calls and fuel check
points, whatever is live across them (`tests/jit.rs`:
`guarded_lines_cost_linear_code`, `code_size_stays_linear_and_bounded`). A compile that fails midway (a Cranelift error
or panic) retires the module's backend: nothing more is compiled for
it, and its existing code keeps running.

**Translation failures are bugs.** A function the analysis accepts and
the translator then rejects is counted (`JitStats::translation_failures`),
logged as a warning, and trips a `debug_assert!` in debug builds (set
`SPARK_JIT_ALLOW_FAILURES` to silence it while investigating one); the
tests assert the count is 0 after every run. The function stays
interpreted. Its callers keep their machine code: their native calls to
it leave machine code softly, and only a caller that does so often
(the side-exit limit below) is abandoned.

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

The fuel test is not repeated in every segment. Check points are pc 0,
every entry, every backward branch target and the segment after a call
or helper. A check point tests that the fuel covers the longest path of
segments up to the next check point; the other segments only subtract
their charge. A segment start where that path would exceed 256
instructions becomes a check point itself, so a check covers its own
segment (whole, however long) plus at most 256 instructions beyond it. If the test fails, the code exits
at the check point with the fuel unchanged, as above. So a loop body
without calls tests the fuel once per iteration, and the fuel never goes
negative between check points.

**Straight callees.** A call ends a segment, and normally the next one
is a check point, because the callee spends an amount the caller cannot
know. A *straight* function's spending is bounded
(`analysis::Callees::cost`, computed once per module): at most 64
instructions, every branch forward, no host call and no helper that
charges the meter (`ends_segment` is false), and calls only of straight
functions. Its bound is the longest path through it, a call weighing one
plus its callee's bound (at most 256). The interpreter charges exactly
one unit per instruction on that path, and machine code the same, in
whatever tier the callee runs. So the run of charges through such a call
counts the bound as well, the check before the call covers the callee
and what follows, and the segment after the call only subtracts. Fuel
left over (a shorter path through the callee) is simply carried on. A
straight function never reaches itself through calls, since each callee
is bounded before its callers.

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
- a callee with no code that cannot be run nested (see Calls).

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
caught at every helper boundary with `catch_unwind` (the `guarded`
wrappers, and `jit_resolve` around the compiler), carried through the
machine code as a side exit, and resumed with `resume_unwind` in
`jit::enter`. That puts the panic in the host's hands exactly as with
the interpreter. Unwinding never crosses generated frames. Every helper
reports a caught panic to the machine code (a negative result), and the
machine code leaves at once: helpers without a result of their own
(`jit_drop_slot`, `jit_release`, `jit_ret_mem`, which only move and drop
values and are not expected to panic) return 0 or -1 too. A caught panic
also sets `JitCtx::panicked`; a native caller that sees a callee fail
checks it first and then goes straight to the failure return without
writing back registers or pushing interpreter frames, and `jit::enter`
resumes the panic before it counts an exit or touches the frame stack.
So no machine code runs between a caught panic and its resumption
(tested by injecting a panic into `jit_release` and into a unit helper).
If a second panic is caught before the first is resumed, the first
payload is kept (`helpers::record_panic`).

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
   the current window. The outermost window was bounds-checked against
   the register vector by `jit::enter`; a nested window lies inside the
   register vector because `depth_left` bounds the number of native
   levels to what fits below the vector's length and `max_registers`
   (see Calls), and nested interpreter runs only grow the vector.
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
5. The register vector is never reallocated while machine code runs, so
   the pointers into it that machine code and helpers hold (the window
   base, `regs` in the context) stay valid. Machine code itself never
   grows it. A nested interpreter run (`jit_call_interp`) may grow its
   length, but only within the capacity `jit::enter` reserved before
   taking any pointer (`max_registers` plus one window, the most the
   interpreter can ever grow it to), and `Vec` never reallocates while
   the length stays within the capacity; the helper checks after every
   run that the buffer did not move (and aborts if it did). Without that
   reservation no nested run happens: the call side-exits instead.
6. The code memory is owned by the module's `JitState`. It outlives
   every activation, because an activation borrows the module (`&Module`
   for the whole of `jit::enter`), so the module cannot be dropped while
   its code runs.
   Dropping the module frees the memory (`JITModule::free_memory`).
   Hot reload therefore releases old code.
7. Floating-point arithmetic matches the interpreter bit for bit:
   - no FMA fusion (Cranelift never fuses on its own);
   - `f32` vector arithmetic is done in `f32`;
   - the float remainder calls the same `fmod` the interpreter uses;
   - `clamp` keeps the interpreter's NaN behaviour (float `min`/`max`
     are not inlined).
8. Integer arithmetic wraps exactly like the interpreter's
   `wrapping_*`. The shift-range and divide checks side-exit so that
   the interpreter produces the errors.
9. Machine code follows a heap pointer only after checking, in the same
   straight line of code, the tag of the slot it came from; it follows a
   container's data pointer only after checking its borrow flag and
   storage kind; it reads an element only below the length loaded in the
   same line; it uses a `Value` payload only after checking its tag.
10. A pointer into a container is used only where the guards that
    produced it still hold. That is either in the instruction that
    loaded it, or through a guard fact at a later point. Every path to
    that point passes the guards, and on every such path nothing could
    reallocate, free, re-kind, borrow or share the container:
    - no callee or host code runs;
    - no helper runs, except the ones whose joins keep facts ("Guard
      facts": drops, closing a write-back sequence, field-store helpers
      followed by a re-proof);
    - no slot the fact is keyed on is redefined.

    A slow path that does more than those helpers ends the facts before
    it rejoins. Copy A of a versioned loop holds its pre-header's facts
    only because nothing in the loop kills them (`fact_kills`, checked
    again by the translator).
11. Inline writes store plain data only: an element of a plain-kind
    array, or a struct field that holds plain data, in a struct nobody
    else references (strong count 1, no weak references). A write that
    would replace a heap value, or write a shared struct, goes to the
    helper (which copies or drops).
12. The offsets used for 9–11 come from the layout probe, which uses
    only documented APIs to build its objects; any doubt disables inline
    container access for the process.

13. **What the JIT relies on outside `src/jit/`.** Facts, early drops
    and hoisting depend on these properties of the rest of the crate.
    Each is written here with where it is enforced and what would fail
    if it stopped being true:
    - **No weak references.** The only `Rc::downgrade` is in the layout
      probe. So a strong count of 1 means unique, and dropping a value
      cannot run a destructor that resurrects or observes one. Tripwire:
      `the_sources_keep_what_the_jit_relies_on` in `tests/jit.rs` scans
      the crate's sources for `downgrade`/`Weak` outside an allowlist.
    - **A `Value` drop runs no user or host code, and cannot recurse
      deeply.** `Value`'s variants hold only plain data, `Rc`s of the
      crate's own containers and strings, and the host never stores an
      object with its own `Drop` in a `Value`. Recursive types are
      rejected by the type checker, so a drop's depth is bounded by the
      types' nesting. Tripwire: the same test lists `Value`'s variants
      and fails when one is added, so whoever adds one revisits this
      list.
    - **`StructValue::make_mut` leaves the stored-to struct unique**
      (strong count 1). Copy on write is the only reader of reference
      counts. `StructValue::new` and `make_mut` are `pub(crate)`, so the
      host cannot build or share structs behind the VM's back.
      Tripwire: the same source scan checks for `strong_count` and
      `get_mut` outside `StructValue` and the probe.
    - **The field-store helper never reallocates or re-kinds an array**
      (`vm::set_index_field` only checks the borrow flag and writes one
      slot). Tripwire: a `debug_assert!` in
      `helpers::set_index_field_body` compares the array's length and
      kind before and after.
    - **The allocation meter is cumulative.** `max_allocation_bytes`
      counts bytes allocated, never bytes freed, so an earlier drop
      changes no budget decision. Tripwire: the allocation budget sweeps
      of the hoisting tests (`hoisted_loops_end_budgets_the_same_way`).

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
  globals vector, all owned by the suspended `jit::enter` frame. Register
  and global indices are bounds-checked again in Rust before use, so a
  corrupted index yields a fault, not undefined behaviour. The pointers
  that only generated code can produce are checked too, and a bad one
  aborts the process rather than being used: the window base of
  `jit_push_frame` and `jit_release`, the return slot of `jit_ret_mem`
  (a register slot or the context's return value), and the slot of
  `jit_drop_slot` (a register or global slot).
* **The layout probe and stack bounds** (`layout.rs`, `stack.rs`). The
  probe reads the bytes of objects it has just built and still owns;
  the stack query calls platform functions with valid out-parameters. The host context,
  meter, RNG and output buffers are reborrowed for the duration of one
  helper call.
* **Freeing code memory** (`translate.rs`). This happens only in `Drop`
  of the owning state, when no activation can exist.
* **Loading ahead-of-time libraries** (`aot/load.rs`). Opening a library
  runs its initializers, so only the game's own library is opened (see
  [aot.md](aot.md)). Its descriptor is read through the one exported
  symbol, after the magic, format version, ABI fingerprint and layout
  words have been checked and every count bounded. The descriptors are
  static data of a library that is never unloaded. The entry points it
  provides follow the same signatures and invariants as Cranelift's code,
  because the generator emits them from the same analysis.

Machine code itself is "unsafe" in the sense that Rust cannot check it.
Invariants 1–5 and 9–13 are what make it sound. They are enforced
structurally: guards go through `Tr::check`; slot writes go through
`def`/`flush`; heap overwrites are classified in the analysis; container
accesses are built from `load_array`, `elem_addr`, `field_addr` and
`load_value`, which emit the guards before returning an address. The
test suite checks them across all three modes, with and without inline
container access.

## What is and isn't compiled

The JIT compiles any function within the compile budgets (see above).
Within a compiled function, every instruction runs either natively, as a
lean helper, or through `jit_step`. No instruction forces the whole
function back to the interpreter.

| Runs natively | Through a helper | Always side-exits |
|---------------|------------------|-------------------|
| Arithmetic, comparisons and bit operations on `int`/`float` | Element and field accesses of heap values, and any whose guard fails | Faults: div-by-zero, shift range, bounds (the interpreter raises them) |
| Vector and quaternion math, component get/set | Host calls | Guard mismatches without a slow path |
| All jumps, `Switch`, numeric `for` | Allocation, `push`, `pop` and maps (lean helpers), strings, `for` over heap elements | Limit hits: budget, depth, registers, native stack |
| `Call` / `Return` between compiled functions | `print`, messages, `Take`, `Clear*`, `CheckSame`; calls to functions without code (a nested interpreter run) | Calls to functions without code when no nested run is possible |
| Plain globals, constants, `self` | Builtins that aren't inlined (`sin`, `random`, float `min`/`max`, ...) | |
| Element reads/writes of plain arrays, field reads, plain field writes, `len()`, enum tags, `for` over plain arrays | Copies of heap values | |
| Inlined math builtins | | |

## Debugging

* `SPARK_JIT=0` reproduces a run in the interpreter alone. If a
  difference disappears, the JIT is at fault.
* `SPARK_JIT=force` sends everything through native code from the first
  call. Use it to make a JIT bug deterministic.
* `SPARK_JIT_DUMP=1` prints profitability estimates, refusals, IR, code
  sizes and side-exit counts. Many side exits mean the function deopts
  on a hot path. `SPARK_JIT_DUMP=asm` adds the machine code.
* `SPARK_JIT_INLINE=0` keeps containers in the helpers. If a difference
  disappears, an inline container path is at fault.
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
- every container guard failing in the middle of a hot loop: indices
  negative, equal to the length and huge; arrays borrowed by the host;
  shared arrays; arrays shrunk, grown, cleared, refilled and re-adopting
  a kind between two accesses; struct copy on write; struct fields
  holding heap values being overwritten; every array kind, empty arrays
  included; `for` over arrays changed while iterating; enum tags and
  payloads;
- every instruction budget and allocation budget over several programs;
- depth and register limits inside native recursion;
- recursion deeper than the native stack; small thread stacks and deep
  host recursion;
- side exits three native frames deep, with and without containers;
- OSR with every class live, and with containers live;
- `mut fn` receivers, recursion and mutual recursion;
- heap values across calls (reference counts checked);
- instances sharing a module, a second VM entering the JIT during a host
  call;
- hundreds of modules created and dropped;
- host panics, including a panic in a helper without a result of its
  own (no side exit counted, the first payload kept); native-stack
  bounds looked up first from a foreign stack;
- calls from machine code to callees without code (cold, refused,
  abandoned, faulting, recursing) run nested in the interpreter, with
  the same results, traces and counts, and without exits
  (`JitStats::interpreted_calls`, `call_exits`);
- compile budgets: code size linear in the number of guards (arithmetic
  chains, field reads, element reads, helper-call lines and fuel check
  points, with long chains live), bounded per function (a function over
  its code budget is compiled again without optimizations, or refused)
  and per module; the work counters of refused functions (wide
  nested loops, 600 hot functions) and of a spent module budget; only
  hot callees compiled by native calls; rare
  and soft exits not abandoning functions; a retired backend;
- profitability decisions in `Auto`;
- `for` loops over arrays of every plain kind (and of structs): the
  array grown, shrunk, cleared, replaced or written in the body, by
  callees and by host functions (which also change its storage kind),
  `break`/`continue`, nested loops over the same array, empty arrays,
  globals, on-stack replacement, a host borrow, every instruction and
  allocation budget;
- reused guard facts: two registers, or a global and a register, naming
  one array; `a[i]` and `b[j]` with `i == j` written and read in turn;
  callees and host functions growing, shrinking, re-kinding or
  replacing the array between two accesses; structs shared mid-loop
  (copy on write after a fact proved them unique); index registers
  redefined between accesses; whole-element stores followed by field
  writes; bounds at `i64::MIN`, `-1`, the length and `i64::MAX`; long
  loops entered by on-stack replacement; every instruction budget and
  allocation budgets; facts surviving field stores whose slow path
  copies a shared element or register struct (`JitStats::fact_hits`);
- every inline container path in a hot loop that must compile and run
  without a single side exit (`Module::jit_stats`, `jit_is_compiled`),
  and after every differential run, that no function the analysis
  accepted failed to translate;
- two seeded random program generators: one for arithmetic, one for
  structs with `mut fn`, arrays of every kind and of structs, enums with
  `match`, maps, `while` with `break`/`continue`, vectors and
  quaternions, globals changed by callees and recursion, `for` loops over
  arrays the body or a callee mutates, aliased arrays (a local alias of
  a local and of a global, rebound at random, indices that may be
  equal, struct copies taken between writes), each also under
  instruction and allocation budgets. `SPARK_JIT_FUZZ_SEEDS=N` raises the
  default of 150 and 120 seeds;
- hoisted loops (`HOIST` in `tests/jit.rs`): each shape asserts that
  the function compiled, that the loop was versioned and its hoisted
  copy ran (`JitStats::hoisted_loops`, `hoisted_entries`), how often it
  fell back (`loop_fallbacks`), and that no side exit was taken. The
  shapes are:
  - two names for one array;
  - the array grown, shrunk, re-kinded, replaced or borrowed by the host
    between entries or inside the loop;
  - counters out of range at either end, negative, and with steps;
  - nested loops;
  - `while` loops with the test at the bottom, `break`/`continue`;
  - float and struct-field bodies;
  - globals;
  - stale heap values on the loop edge;
  - OSR into the loop;
  - every instruction and allocation budget.

  Further loop-versioning tests:
  - code size linear in the number of versioned loops, and the retry
    without versioning when the IR budget is exceeded;
  - the source scan of invariant 13.

  The random container generator emits counted, stepped, nested,
  `while`, aliased and break/continue loops over arrays of every kind;
- the whole suite again with `SPARK_JIT_INLINE=0`, in a child process.

The whole crate's test suite also passes with `SPARK_JIT=0`,
`SPARK_JIT=force` and `--no-default-features`.
