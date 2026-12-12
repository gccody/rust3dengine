# Ahead-of-time compilation (Spark → C)

An exported game ships its scripts as native code. While you develop, the
scripts run in the interpreter and the [JIT](jit.md), which compiles hot
functions while the game runs. An export translates every script into C,
builds one shared library for the target platform with a C compiler, and
ships it next to the game's executable. The player loads it at start-up,
so the scripts run as optimized native code from the first frame, with no
code generated at run time.

The library is an optimization, never a requirement. Every guarantee of
the JIT holds: results, errors, stack traces, instruction counts,
allocation metering, host-call order and output are the same in all three
tiers. Anything the library has no code for runs in the interpreter, as
before.

## Using it

**Exporting.** The editor's **File → Export Game…**, `ember-editor export`
and the `export.game` RPC compile the scripts by default. The library goes
where the player looks for it:

| Target | Library |
|--------|---------|
| Linux | `<game>_scripts.so` next to the executable |
| Windows | `<game>_scripts.dll` next to the `.exe` |
| macOS | `<game>.app/Contents/Frameworks/<game>_scripts.dylib` (signed with the app) |

The export report says how many functions were compiled
(`native_scripts: {library, modules, functions, bytes}` over RPC). If no C
compiler for the target is found, the export still succeeds, the game
runs on the interpreter and JIT, and a note says why.
`ember-editor export --no-native-scripts` (RPC: `native_scripts: false`)
turns compilation off, and removes a library an earlier export left in
the output folder.

**C compilers.** The export looks on `PATH` for a compiler that builds for
the player's platform and CPU, which it reads from the player
executable's header. `SPARK_AOT_CC=<program>` overrides the search.

| Exporting for | From | Compiler looked for |
|---------------|------|---------------------|
| The system you are on, same CPU | Linux, macOS | `cc`, `clang`, `gcc` (on macOS: `cc -arch <cpu>`) |
| Windows | Windows | `clang`, `gcc`, `cl` (MSVC, from a developer prompt) |
| Windows (x86-64) | Linux, macOS | `x86_64-w64-mingw32-gcc` or `-clang` (`sudo apt install gcc-mingw-w64-x86-64`, `brew install mingw-w64`) |
| Linux on ARM64 | Linux x86-64 | `aarch64-linux-gnu-gcc` |
| macOS | another system | osxcross's `o64-clang` / `oa64-clang` |

A universal macOS player gets a universal library: one build per CPU,
joined with `lipo`.

**Turning it off at run time.** `SPARK_JIT=0` disables native code
entirely, ahead-of-time code included. Use it to check whether a
difference comes from native code.

**From Rust.** `spark::aot` is the API the export uses:

```rust
let mut g = spark::aot::Generator::new();
for module in &modules {
    g.add(module)?;            // compiled exactly as the player will
}
let c = g.finish()?;
spark::aot::compile(&c, Path::new("game_scripts.so"), &Default::default())?;
// In the player, before compiling any script:
spark::aot::load(Path::new("game_scripts.so"))?;
```

The `sparkrun` example does the same for a single file:
`SPARK_AOT_BUILD=lib.so sparkrun file.spk` builds a library
(`SPARK_AOT_ALL=1` compiles every function, `SPARK_AOT_KEEP_C=1` keeps the
C next to it), and `SPARK_AOT_LIB=lib.so sparkrun file.spk` runs with it.

## How it works

### Why C, and why it mirrors the JIT

The generated C runs under exactly the contract of the JIT's machine code
(`docs/spark/jit.md`). It has the same function signatures, the same
`JitCtx`, the same Rust helpers, the same side exits that turn native
frames back into interpreter frames, and the same fuel segments. So
everything that makes the JIT safe and equivalent carries over unchanged,
and `jit::enter` runs both kinds of code. The generator
(`crates/spark/src/jit/aot/emit.rs`) consumes the JIT's own analysis
(blocks, liveness, location states, fuel segments, entry points,
container speculation, fact rules). It transcribes the translator's
register discipline: plain values live in C locals, one per register and
class, and are written back only where something else may read them.

C rather than C++ because nothing here needs C++. C compilers exist for
every platform the engine targets, including consoles, and C has the
simplest, most stable ABI to load.

The C compiler adds what the JIT cannot do: full register allocation,
instruction selection and scheduling, and inlining between the functions
of one library. The generator keeps the translator's two optimizations
that rest on runtime facts the C does not show:

* **Guard facts.** A checked array header, struct element or field class
  is kept in C locals and reused until something may invalidate it: the
  JIT's `analysis::fact_kills` rules, or a new value in a register the
  fact depends on. Facts flow forward into blocks whose predecessors all
  proved them. An inline store's slow path (its helper) proves the facts
  again into the same locals, so both paths agree where they join. The C
  compiler cannot do this itself, because every store through a
  register-file pointer may alias the checked memory.
* **Two copies of a function.** Blocks are emitted in the location
  states with the loop-header preference (`Analysis::entry`). There,
  dead registers a loop writes plain values to are known to hold no heap
  value, so writing them needs no drop check. On an edge into such a loop
  where a stale heap value may remain, the value is dropped early if the
  analysis allows it (`drop_ok`, see "Dropping dead values early" in
  `jit.md`). Otherwise, the edge continues in a second copy of the
  affected blocks emitted in the states without the preference
  (`Analysis::entry_plain`), as the JIT's plain loop copy does. Native
  code is never left for this.

### What the C adds

The generator goes further than the translator where a C compiler can
take advantage of it, always under the same contract (the interpreter
cannot tell the difference: `tests/aot_suite.rs`).

**Loop versions.** The loops the analysis plans for two copies
(`analysis::plan_loops`, "Loop versions" in `jit.md`) get a pre-header on
every edge from outside into the loop's main copy. It proves the hoisted
arrays into the loop's own fact locals, range-checks a counted loop's
counter (`x <u len && end <= len`, `step > 0`) and checks that no
write-back sequence is open. A failed check continues in the plain copy.
Inside the main copy, an edge that does not keep the loop's facts (a
back edge after something killed one) also continues in the plain copy.
Under the facts, reads and stores indexed by the counter need no bounds
check, and a plain store into a hoisted array needs no slow path at all:
only its index can fail, and an index out of bounds is a fault, raised by
the interpreter after an exit.

**Appending in place.** `push` of a plain value runs inline when the
array is not borrowed, already stores that class unboxed, has spare
capacity, stays below the length limit and the allocation budget covers
the element: it writes the element, the length and the budget, as
`builtins::array_push` does. A `push` that moves a value from memory into
an array of `Value`s (a new struct, say) moves its 24 bytes the same way,
reference and all, and leaves the register `unit`. A moved plain value
leaves its register without a heap value (`Def::Clean`), so the next
write to it needs no drop check. When nothing reads the register again,
its slot isn't even written. Anything else calls the helper.

**Loops over boxed values.** `for x in items` over an array of `Value`s
(structs, arrays, strings, enums) runs the step helper only when it
must. Inline, an element that is plain, or an array or struct (its strong
count raised), replaces a loop variable that is plain, or an array or
struct someone else still references (its count lowered), as
`vm::for_each` does. A loop variable holding the last reference to its
value, a string or map element, or a borrowed array goes through the
helper.

**Clean slots.** The generator tracks, per register, whether its memory
slot may hold a heap value (a stale value the interpreter would drop
when it overwrites the register). Where none can, a write needs no drop
check. Blocks start with what every edge into them brings: entry points
and loop headers of the main copy claim the clean slots the first edges
emitted bring, and a later edge that lacks one continues in the plain
copy. If that happens, the function is emitted again with the claim
reduced (at most four passes). At the native entry, the registers that
are dead there and that every path overwrites or releases before
anything could tell (`Analysis::entry_drops`, see "Dropping dead values
early" in `jit.md`) are dropped at once: one combined tag test, a cold
call when it fails.

**Clean-entry variants.** Every compiled function of at most 256
instructions also gets a variant `<name>c` that assumes every slot of its
frame free of heap values, except its heap parameters. It has no entry
drops, no drop checks before writes until its own code puts a heap value
somewhere, and no interpreter entries. A native call uses it when no slot
of the callee's frame can hold a stale heap value:

* the slots inside the caller's frame are known to the caller (its
  clean-slot tracking);
* the slots above the caller's frame never hold a heap value while it
  runs. A frame that may hold one releases its registers when it returns
  (`Function::clear_on_return`); a frame that never clears holds heap
  values only in its parameters, which lie in its caller's frame; and a
  fault clears the whole register stack.

Should that reasoning ever be wrong, the cost is a leaked reference (a
stale value overwritten without being dropped), never memory unsafety.
Unused variants cost nothing: the C compiler drops unreferenced static
functions and folds identical ones.

**Calls of straight functions.** A straight function (no loop, calls only
of straight functions, at most 64 instructions; see "Instruction budget"
in `jit.md`) spends a bounded amount of fuel, so the caller's check before
the call covers it, and the check after the call disappears (in both
tiers). The C generator also always inlines a straight function whose
code, with its straight callees inlined, stays within 128 instructions
(`SPK_FORCE_INLINE`). The C compiler's own limits refuse many of them,
because their cold exits make them look big. A call of a *quiet*
straight function (no heap effect, see "Dropping dead values early")
does not stop early drops.

**Shared values.** Copying an array or struct into a register (`Move`, as
for arguments) clones its `Rc` inline: one more strong reference, when
the destination holds no heap value and the count is far from overflow.
Reading a global array or struct (`GetGlobal`) does the same. A return
releases its frame inline, slot by slot, and so does every drop before
a write (`drop_check`): an array or struct someone else still
references loses one reference, and anything else is dropped through
the helper. The strong count's place is probed like the
other container fields (`jit/layout.rs`).

**Inlining.** Functions of at most 64 instructions are declared `inline`
(optimizing compilers inline only tiny functions they are not asked to),
straight ones are forced inline as above, and functions with more than
2 KiB of locals never are (see "Stack use"). The library is built without
stack protectors (`-fno-stack-protector`, `/GS-`): the generated code
indexes no C arrays with script values.

Floating point stays bit-exact. The library is built with
`-ffp-contract=off` and without fast-math, and f32 vector math is
computed in f32, as in the interpreter. Integer arithmetic wraps
(computed in `uint64_t`), division and remainder by −1 are special-cased,
shift counts are range-checked as in the interpreter, and float-to-int
conversion saturates (NaN → 0).

### Which functions get code

By default (`Select::Profitable`), a function gets code if the JIT's
profitability estimate says native code gains anything over the
interpreter, plus every function those call (so native calls stay
native). `Generator::all_functions` compiles everything the translator
accepts. A function the library has no code for runs in the interpreter
(the JIT does not compile functions of a module that has a library). Any
function the generator cannot translate is left out, and the rest of the
module still gets code. Functions that wait (coroutine bodies, see
[jit.md](jit.md#coroutines)) are always left out: they run in the
interpreter, which can park their frames, while everything they call gets
code.

### Matching code to modules

The player compiles its scripts from the bundle as usual. When a module
is built (`codegen.rs`), `jit::attach_aot` looks for its fingerprint
among the loaded libraries. The fingerprint is a 128-bit FNV-1a hash of
everything the code depends on: bytecode, constants, types, globals and
host imports. Paths and source spans are excluded, so a script compiles
to the same fingerprint wherever it lives. A module that matches gets the
library's function table. Every other module runs as if no library were
loaded. An edited script, or a script compiled against another host API,
simply does not match.

A library also records:

* an **ABI fingerprint**: a hash of the Spark crate's sources and
  version, computed by `build.rs`. A library from another engine build is
  refused as a whole, whatever its modules' fingerprints. The target
  triple is not part of it, so a Linux editor builds libraries that a
  Windows player of the same build accepts.
* the **layout words**: the container layout and context offsets the C
  was generated for. They are checked against the running process's
  layout probe.
* a magic number and format version.

### Loading

`spark::aot::load` opens the library (`dlopen` with `RTLD_NOW |
RTLD_LOCAL`, or `LoadLibraryW`) and calls its one exported symbol,
`spark_aot_lib`. It checks the magic, version, ABI fingerprint and layout
words, bounds every count (modules, functions, entry points), and copies
the descriptors into a process-wide registry. Libraries are never
unloaded. The library is code the game ships, with the same trust as the
executable next to it. It is not a sandbox boundary, and it is only ever
loaded from the game's own folder.

### Stack use

Native calls between compiled functions recurse on the machine stack, as
in the JIT, but C frame sizes are not known when the C is generated.
Three rules keep them inside the JIT's native-stack reserve (see "Native
stack" in `jit.md`):

* A function's locals are bounded at 16 KiB, or the function is left
  out. Functions with more than 2 KiB of locals are kept from being
  inlined.
* Every function that makes calls checks, at its native entry, that the
  stack pointer is above the floor plus 256 bytes per call depth. It
  leaves softly (the interpreter makes the call) otherwise.
* Leaf functions rely on the floor's reserve, as the JIT's do.

### Limits

* The library runs only in builds with the native-code tier (x86-64 and
  ARM64 with the `jit` feature, as for the JIT). Elsewhere the export
  skips it with a note, and `spark::aot::load` reports `Unsupported`.
* Code is per module and fingerprint. A hot-reloaded script, as in the
  editor, never matches, which is why only exports use libraries.
* Debug interpretation (breakpoints, stepping, `pause_on_error`) runs the
  interpreter, as with the JIT.

## Performance

Measured with `crates/spark/benches/cross/programs` on 2026-12-11 (ms,
one core, medians; Spark is `sparkrun`'s run time with the engine's
allocator (mimalloc, see "Memory" in `docs/architecture.md`). C is the
whole process of the `-O2` build, about 1 ms of it process start. Lower
is better.)

| Program | Interpreter | JIT | AOT (C) | C |
|---------|------------:|----:|--------:|--:|
| fib | 137 | 21.5 | 15.6 | 5.5 |
| mandel | 464 | 61.4 | 59.9 | 62.2 |
| nbody | 910 | 117.3 | 60.6 | 27.7 |
| sieve | 190 | 79.6 | 21.4 | 11.7 |
| particles | 219 | 26.4 | 17.8 | 10.0 |
| calls | 976 | 138.6 | 19.2 | 21.7 |
| sort | 468 | 172.7 | 93.3 | 66.1 |
| matmul | 537 | 29.8 | 18.9 | 13.5 |
| vecmath | 358 | 84.6 | 39.3 | 33.7 |
| alloc | 343 | 288 | 205 | 91 |
| map | 90 | 91 | 91 | |
| strings | 58 | 58 | 58 | |

Before the optimizations in "What the C adds", the C ran fib in 19.4,
nbody 90.8, sieve 79.8, particles 23.9, calls 83, sort 108, matmul 44,
vecmath 100 and alloc 425 (on glibc's allocator). The biggest steps:
- appending in place (sieve);
- plain stores into hoisted arrays (matmul, also 84 → 31 in the JIT);
- straight calls inlined with their fuel covered by the caller, and
  clean-entry variants (calls, vecmath, fib);
- inline reference counting (sort, nbody);
- the inline vector builtins (vecmath, also 136 → 85 in the JIT);
- inline loops over and pushes of structs, plus mimalloc (alloc).

`map` and `strings` spend their time in the runtime's map and string
helpers, which both tiers share (the analysis expects no gain from
native code there). What is left against C elsewhere is mostly safety
the native-code contract requires:
- the tag of every struct field read and the uniqueness of every
  struct written (nbody, particles: about a fifth of their time; see
  "Struct shapes" in `jit.md` for why types do not replace the tags);
- the stack, depth and fuel checks of every call (fib: without them
  it would beat C);
- bounds and fuel checks in tight loops (sort);
- for alloc, building each struct through a helper (the field values
  are copied into a fresh `Rc`).

Ahead-of-time code also needs no warm-up: there is no compile on the
first frames, and no JIT memory or compile time in the game.

## Tests

* `crates/spark/tests/aot_suite.rs` reruns the whole JIT equivalence
  suite (`tests/jit.rs`) with ahead-of-time code. Every program is
  compiled into a library first (all functions) and loaded, so each
  `Auto`/`Eager` run executes C. The randomized container programs are
  included. JIT-internal statistics are skipped there (`aot_mode()`).
* `crates/spark/tests/aot.rs` covers attaching, refusing foreign files and
  libraries from another build, compile errors, deterministic generation
  and fingerprints that ignore paths. It also covers loops entered with a
  stale heap value, dropped early or run in the plain copy without leaving
  native code. `cargo test -p spark-lang --test aot -- --ignored
  --nocapture print_generated_c` prints the C for `SPARK_AOT_SOURCE=<file>`.
* `crates/ember-runtime/tests/native_scripts.rs` exports a real game
  (Lumen Swarm) with native scripts. It checks that the library ships
  where the player finds it and that every compiled module attaches when
  compiled from the bundle. It then checks that the game plays
  bit-for-bit as it does in the interpreter and JIT. `rpc_workflow.rs`
  checks the `native_scripts` export option over RPC.

Tests that need a C compiler skip, with a note, where none is found.
