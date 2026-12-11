# Cross-language benchmarks

The same small programs in Spark, Lua 5.4, LuaJIT, Python, Node and C, run
as whole processes. Each one prints a checksum that every language must
match. The criterion benches in `../vm.rs` cover VM internals. The game-scale
stress test is `cargo test --release -p ember-runtime --test swarm -- --ignored --nocapture`.

```sh
python3 crates/spark/benches/cross/run.py            # everything
python3 crates/spark/benches/cross/run.py fib map    # a subset
```

`run.py` does the following:

* builds `examples/sparkrun.rs` in release mode and the C programs with `-O2`;
* runs each (program, language) pair 5 times, interleaved;
* pins each run to one core through `measure.c`, a tiny static fork+exec
  wrapper, so the peak RSS it reports belongs to the child alone;
* reports the median CPU time and peak RSS.

Missing languages are skipped. Use `LUA`, `LUAJIT`, `PYTHON`, `NODE` and `CC`
to pick specific binaries. The host-call program embeds Lua through
`luahost.c`, which registers `host.noop`. It needs `LUA_SRC` and/or
`LUAJIT_SRC`, each a source directory containing `lua.h` and the static
library.

| Program | What it stresses |
|---|---|
| startup | Process start, compile, empty `main` |
| fib | `fib(32)`: calls and integer arithmetic |
| mandel | Floating-point loops (800×800 pixels, up to 100 iterations) |
| nbody | Struct field access and float math (5 bodies, 500k steps) |
| sieve | Array of 5M bools: indexing, plus the memory cost of a value |
| particles | `vec3` math over 10k structs for 500 frames (typical game code) |
| alloc | Building and dropping 20 arrays of 200k structs |
| map | Integer and string keys: insert, lookup, iteration and delete |
| strings | Concatenation, formatting, slicing |
| hostcall | 10M calls into a native host function |
| calls | 5M iterations of small float helpers calling each other (`seek` → `lerp`, `clampf`) |
| sort | Recursive quicksort of 1M ints: array reads and swaps, calls passing an array |
| matmul | 200×200 float matrix product, 3 times: index arithmetic, stores into a hoisted array |
| vecmath | A 400×300 ray-sphere tracer over 10 frames: `vec3` `normalized`, `dot`, a helper call per sphere |

`calls`, `sort`, `matmul` and `vecmath` exist in Spark and C only: they
measure the ahead-of-time tier against C.

## Results

These results were measured on 2026-12-05 with an x86-64 desktop CPU
(Linux 7.0) and the following runtimes:

* Lua 5.4.7, built with `-O2`;
* LuaJIT 2.1;
* CPython 3.14.4;
* Node 22.22.1;
* GCC `-O2`.

Each cell gives the median CPU seconds and the peak RSS.

| Program | Spark | Lua 5.4 | LuaJIT -joff | LuaJIT | Python 3.14 | Node --jitless | Node | C -O2 |
|---|---|---|---|---|---|---|---|---|
| startup | 0.001 / 5.1 MB | 0.000 / 2.2 MB | 0.001 / 2.6 MB | 0.001 / 2.6 MB | 0.009 / 9.6 MB | 0.076 / 57 MB | 0.077 / 57 MB | 0.000 / 1.4 MB |
| fib | 0.128 / 5.1 MB | 0.104 / 2.2 MB | 0.076 / 2.6 MB | 0.015 / 2.8 MB | 0.205 / 9.7 MB | 0.245 / 57 MB | 0.098 / 63 MB | 0.003 / 1.6 MB |
| mandel | 0.440 / 5.2 MB | 0.473 / 2.4 MB | 0.321 / 2.7 MB | 0.063 / 2.8 MB | 1.666 / 9.9 MB | 1.050 / 59 MB | 0.140 / 64 MB | 0.059 / 1.6 MB |
| nbody | 0.912 / 5.4 MB | 0.853 / 2.6 MB | 0.438 / 2.7 MB | 0.076 / 2.9 MB | 1.835 / 10.3 MB | 1.553 / 59 MB | 0.130 / 66 MB | 0.025 / 1.6 MB |
| sieve | 0.359 / 120 MB | 0.258 / 130 MB | 0.175 / 67 MB | 0.066 / 67 MB | 0.454 / 48 MB | 0.511 / 196 MB | 0.209 / 203 MB | 0.009 / 6.5 MB |
| particles | 0.232 / 6.5 MB | 0.331 / 5.2 MB | 0.203 / 5.2 MB | 0.033 / 5.5 MB | 0.441 / 12.2 MB | 0.600 / 65 MB | 0.119 / 71 MB | 0.008 / 2.5 MB |
| alloc | 0.581 / 34 MB | 0.949 / 70 MB | 0.526 / 109 MB | 0.408 / 119 MB | 0.993 / 42 MB | 1.027 / 188 MB | 0.363 / 197 MB | 0.086 / 9.2 MB |
| map | 0.205 / 41 MB | 0.172 / 35 MB | 0.084 / 24 MB | 0.056 / 24 MB | 0.239 / 74 MB | 0.372 / 110 MB | 0.236 / 116 MB | — |
| strings | 0.091 / 38 MB | 0.164 / 32 MB | 0.123 / 38 MB | 0.103 / 38 MB | 0.082 / 39 MB | 0.211 / 123 MB | 0.166 / 116 MB | — |
| hostcall | 0.144 / 5.2 MB | 0.220 / 2.4 MB | 0.142 / 2.8 MB | 0.124 / 2.9 MB | — | — | — | — |

Spark before and after the interpreter work, from commit `7c70b69` to
`7677ddb`, measured on the same machine. Lower is better.

| Program | Before | After | Speed-up |
|---|---|---|---|
| fib | 0.206 s | 0.128 s | 1.6× |
| mandel | 1.636 s | 0.440 s | 3.7× |
| nbody | 3.906 s | 0.912 s | 4.3× |
| sieve | 0.744 s / 156 MB | 0.359 s / 120 MB | 2.1× |
| particles | 1.001 s | 0.232 s | 4.3× |
| alloc | 0.901 s / 40 MB | 0.581 s / 34 MB | 1.6× |
| map | 0.733 s / 51 MB | 0.205 s / 41 MB | 3.6× |
| strings | 0.110 s | 0.091 s | 1.2× |
| hostcall | 0.204 s | 0.144 s | 1.4× |

### With the JIT

Spark on 2026-12-06 (late), same machine, after loop versioning, guard
facts across blocks and early drops (`docs/spark/jit.md`: "Facts across
blocks", "Loop versions", "Dropping dead values early"), merged with the
calls, maps, allocation and compile-cost work. The three columns are the
default (`Auto`: only functions the cost model expects to win are
compiled, once they have run long enough to pay for compiling), the
interpreter alone (`SPARK_JIT=0`) and every function compiled at its
first call (`SPARK_JIT=force`). CPU seconds, medians of 5 runs pinned to
one core (`taskset -c 5`); LuaJIT with its JIT on for comparison. Peak
RSS was not measured again: these changes allocate nothing at run time,
and the code they add is a few KB per function (see "Compile budgets").

| Program | Default | `SPARK_JIT=0` | `SPARK_JIT=force` | LuaJIT |
|---|---|---|---|---|
| fib | 0.022 s | 0.133 s | 0.023 s | 0.015 s |
| mandel | 0.062 s | 0.458 s | 0.062 s | 0.063 s |
| nbody | 0.117 s | 0.902 s | 0.120 s | 0.075 s |
| sieve | 0.080 s | 0.190 s | 0.080 s | 0.066 s |
| particles | 0.028 s | 0.221 s | 0.028 s | 0.033 s |
| alloc | 0.424 s | 0.476 s | 0.427 s | 0.399 s |
| map | 0.106 s | 0.104 s | 0.100 s | 0.057 s |
| strings | 0.072 s | 0.071 s | 0.099 s | 0.102 s |
| hostcall | 0.096 s | 0.140 s | 0.095 s | — ¹ |

¹ `hostcall.lua` needs the C host in `luahost.c`, which `run.py` builds.

Against the calls work (`main` at 86d19c2, 7 alternating runs each):
`nbody` 0.158 → 0.119 s, `sieve` 0.099 → 0.081 s, `particles` 0.050 →
0.028 s (below LuaJIT); the other programs are unchanged within noise
(`strings`, which compiles nothing, is 2–3 ms slower in both builds with
`SPARK_JIT=0` too: binary layout, not the JIT). Machine instructions on
the hot path of one iteration, read from `SPARK_JIT_DUMP=asm` (the path
through the loop's blocks taking no guard's cold branch):

| Loop | Before | After | Stack accesses before → after |
|---|---|---|---|
| `sieve`, `flags[j] = false` (stepped) | 52 | 21 | 9 → 0 |
| `nbody`, inner pair loop | 218 | 122 | 54 → 34 |
| `nbody`, position update | 152 | 68 | 26 → 9 |
| `particles`, body loop | 156 | 79 | 31 → 5 |

The hoisted copy checks the array's tag, storage kind and borrow flag
once per loop entry, and for a counted loop one range check replaces
every bounds check; the fuel counter stays in a register.

What is left against LuaJIT:

* `nbody`'s inner loop still spills its loop-invariant floats (34 stack
  accesses per iteration) and checks, for every element, the struct's
  tag, field count, uniqueness and each field's tag. These depend on the
  element, so a pre-header cannot check them. A type check would not
  replace the field tags either (see "Struct shapes" in
  `docs/spark/jit.md`).
* `sieve`'s stepped loop spends about 12 of its 21 instructions on the
  overflow-exact `step` arithmetic of `ForLoopStep`.
* `fib` pays a fixed cost per native call.
* `map` runs its lookups and updates in Rust helpers.

Swarm (`projects/swarm`, script ms per frame, flocking / combat, medians
of 3, `taskset -c 5`): default 0.236 / 0.212 (`main` 0.230 / 0.333),
force 0.227 / 0.214, `SPARK_JIT=0` 0.566 / 0.487. Combat no longer
leaves machine code about 40 000 times a run. The early drops that allow
this cost flocking about 1.5% (0.2345 against 0.2295 over 8 alternating
runs): a tag test on every entry into loops that mostly run zero or one
iteration.

### Ahead-of-time C (release exports)

`spark aot` runs the same program on a library generated by
`spark::aot` and built with `cc -O2` before timing (`docs/spark/aot.md`).
This is how exported games run their scripts. Whole-process CPU time and
peak RSS on the same machine (x86-64, one pinned core, median of 5):

| program | spark (interp + JIT) | spark aot | C -O2 |
|---|---|---|---|
| fib | 0.022 s / 10.3 MB | 0.022 s / 7.6 MB | 0.003 s / 1.6 MB |
| mandel | 0.059 s / 10.8 MB | 0.059 s / 7.7 MB | 0.057 s / 1.6 MB |
| nbody | 0.115 s / 14.0 MB | 0.088 s / 7.7 MB | 0.024 s / 1.6 MB |
| sieve | 0.076 s / 16.0 MB | 0.077 s / 11.5 MB | 0.009 s / 6.5 MB |
| particles | 0.027 s / 12.3 MB | 0.026 s / 7.7 MB | 0.008 s / 2.5 MB |
| alloc | 0.400 s / 36.7 MB | 0.398 s / 32.6 MB | 0.084 s / 9.2 MB |
| map | 0.098 s / 29.0 MB | 0.098 s / 29.2 MB | — |
| strings | 0.069 s / 39.5 MB | 0.070 s / 39.7 MB | — |
| hostcall | 0.094 s / 10.4 MB | 0.093 s / 7.7 MB | — |

Ahead-of-time code is never slower than the JIT, and is faster where the
C compiler's register allocation and scheduling pay off (nbody −23%). It
uses 3–6 MB less memory, because no Cranelift and no code memory are
needed at run time, and it has no warm-up. Programs dominated by the
runtime's allocation, map and string helpers (`alloc`, `map`, `strings`)
run the same Rust code in both tiers. Measured as `run_ms` inside the
process (no start-up), the gains are clearer: fib 21.2 → 19.4 ms, nbody
119.6 → 90.8 ms, particles 27.1 → 23.9 ms.

### Earlier: the calls, maps and allocation work

| Program | Default | `SPARK_JIT=0` | `SPARK_JIT=force` | LuaJIT |
|---|---|---|---|---|
| fib | 0.022 s / 10.1 MB | 0.136 s / 6.2 MB | 0.023 s / 10.2 MB | 0.014 s / 2.9 MB |
| mandel | 0.062 s / 10.4 MB | 0.470 s / 6.2 MB | 0.062 s / 10.5 MB | 0.063 s / 2.9 MB |
| nbody | 0.155 s / 12.2 MB | 0.925 s / 6.4 MB | 0.157 s / 12.6 MB | 0.076 s / 2.9 MB |
| sieve | 0.100 s / 15.4 MB | 0.193 s / 10.8 MB | 0.098 s / 15.4 MB | 0.068 s / 66.7 MB |
| particles | 0.050 s / 11.7 MB | 0.224 s / 7.2 MB | 0.050 s / 11.7 MB | 0.033 s / 5.5 MB |
| alloc | 0.427 s / 36.3 MB | 0.496 s / 32.2 MB | 0.453 s / 36.4 MB | 0.418 s / 118.7 MB |
| map | 0.107 s / 28.8 MB ² | 0.107 s / 28.5 MB | 0.101 s / 32.5 MB | 0.062 s / 23.9 MB |
| strings | 0.074 s / 39.0 MB | 0.073 s / 38.9 MB | 0.101 s / 43.2 MB | 0.124 s / 38.2 MB |
| hostcall | 0.098 s / 10.1 MB | 0.143 s / 6.3 MB | 0.098 s / 10.2 MB | 0.126 s / 2.9 MB |

² `map` is not compiled by default; `run.py` measured 0.133 s during a
burst of background load (LuaJIT's own runs were 15% slower in the same
pass), and 11 interleaved runs of each mode gave medians of 108 ms
default and 108 ms with `SPARK_JIT=0`.

Since the previous table:

* `fib` 0.028 → 0.022 s: a native call and return run about 77 machine
  instructions instead of 103 for a non-leaf call (31 instead of 35 for a
  leaf); a compiled call now saves about 13 ns over the interpreter's.
* `hostcall` 0.137 → 0.098 s, below LuaJIT: the host function's result is
  stored into its register inside the helper, without building a
  `Result<Value, _>` on the stack and moving it (a store-forwarding stall
  on every call).
* `sieve` 0.132 → 0.100 s and `alloc` 0.532 → 0.427 s: allocation,
  `push`, `pop` and map access go to lean helpers instead of the generic
  `jit_step`, so `alloc` now compiles by default and beats the
  interpreter by about 14%.
* `map` stays interpreted: its lookups through lean helpers cost what the
  interpreter's handlers cost, and insertion and iteration lose about
  2 ns each; forced through the JIT it is about 6% faster, below what the
  estimate can tell apart.
* Peak RSS: `alloc` 32 → 36 MB, the JIT's usual 3.5–4 MB of Cranelift
  code paged in from the binary once anything compiles (see "Memory" in
  `docs/spark/jit.md`).

Before that, facts about a stored-to struct came to survive the
store's slow path (it proves them again after its helper and hands the
pointers to the join): `p[i].x`, `p[i].y`, `p[i].z` check the array, the
bounds and the element once. That took `nbody` from 0.195 s to 0.160 s
(about 20%) and `particles` from 0.066 s to 0.052 s (about 25%); the
other programs did not move beyond noise (`alloc`, interpreted by
default, measured 525–532 ms in both modes over several runs).

Then, before loop versioning, `nbody`'s inner loop was about 218 machine
instructions per iteration (270 before the calls work) and re-checked
the global array on every iteration.

The interpreter changes merged before the guard-fact work were small:
map lookups, `has` and `remove` store their result typed and in place
(`map_get_into` and friends in `vm/fast.rs`), and a host call's result goes
straight from the return slot into its register (`call_host_into`), which
took `hostcall` from 0.148 s to 0.142 s with `SPARK_JIT=0` and from 0.139 s
to 0.134 s by default. `alloc` did not move: about a quarter of its time is
glibc returning the freed structs to the operating system and faulting
them back in on the next round (about 130k page faults a run), which no
interpreter change reaches. Running it with `MALLOC_TRIM_THRESHOLD_` and
`MALLOC_MMAP_THRESHOLD_` raised, or with the allocator primed at start, takes
it to about 0.36 s.

`map` and `strings` stay interpreted in the default mode: their loops are
dominated by map updates and string building, which machine code can
only hand to helpers (`strings` is slower forced through the JIT). The JIT adds 4–6 MB of peak resident memory once anything is
compiled: about 3.5 MB of Cranelift's own machine code paged in from the
binary, and up to about 2 MB of compiler heap while the largest function
compiles (`nbody`'s `advance`). Both are peaks; releasing compiler state
afterwards cannot lower them.

## How to read the results

* Spark is in the same class as the Lua 5.4 interpreter.
  * It is faster on vector math (particles), allocation, strings and host
    calls.
  * It is within 5–25% on calls, maps and numeric loops.
  * It is 2–3× faster than CPython and Node with the JIT off.
* JIT compilers (LuaJIT, V8) are 5–15× faster on numeric code than the
  interpreters. Spark has a Cranelift JIT tier (`docs/spark/jit.md`, on by
  default on x86_64 and aarch64). Run with `SPARK_JIT=0` to measure the
  interpreter alone, or `SPARK_JIT=force` to compile everything at the
  first call. The first table was measured before the JIT existed; see
  "With the JIT" for the current numbers.
* The memory baseline is about 5 MB. It is the binary plus the 1.5 MB of
  register-window slack that removes bounds checks (`vm::WINDOW`).
* A value takes 24 bytes. An array of bools or ints therefore costs 24 bytes
  per element; see sieve. Typed arrays would bring this down to 1–8 bytes.

### Ahead of time (C)

Spark's ahead-of-time tier (`docs/spark/aot.md`, `run.py` column `spark
aot`) on 2026-12-11, same machine: milliseconds of run time inside
`sparkrun` (medians of 5, one core; `sparkrun` uses the engine's
allocator, mimalloc), next to the JIT and the C programs' whole process
(`-O2`).

| Program | JIT | AOT | C -O2 |
|---|---|---|---|
| fib | 21.5 | 15.6 | 5.5 |
| mandel | 61.4 | 59.9 | 62.2 |
| nbody | 117.3 | 60.6 | 27.7 |
| sieve | 79.6 | 21.4 | 11.7 |
| particles | 26.4 | 17.8 | 10.0 |
| calls | 138.6 | 19.2 | 21.7 |
| sort | 172.7 | 93.3 | 66.1 |
| matmul | 29.8 | 18.9 | 13.5 |
| vecmath | 84.6 | 39.3 | 33.7 |
| alloc | 288 | 205 | 91 |
