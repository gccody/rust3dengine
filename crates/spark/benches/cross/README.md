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

Spark on 2026-12-06, same machine, after the guard-fact work
(`docs/spark/jit.md`, "Guard facts"). The three columns are the default
(`Auto`: only functions the cost model expects to win are compiled), the
interpreter alone (`SPARK_JIT=0`) and every function compiled at its first
call (`SPARK_JIT=force`). CPU seconds and peak RSS; LuaJIT with its JIT on
for comparison.

| Program | Default | `SPARK_JIT=0` | `SPARK_JIT=force` | LuaJIT |
|---|---|---|---|---|
| fib | 0.027 s / 10.0 MB | 0.136 s / 6.1 MB | 0.027 s / 10.1 MB | 0.015 s / 2.9 MB |
| mandel | 0.062 s / 10.4 MB | 0.464 s / 6.2 MB | 0.062 s / 10.4 MB | 0.063 s / 2.8 MB |
| nbody | 0.195 s / 12.0 MB | 0.903 s / 6.4 MB | 0.198 s / 12.2 MB | 0.076 s / 2.9 MB |
| sieve | 0.130 s / 15.5 MB | 0.191 s / 11.0 MB | 0.131 s / 15.7 MB | 0.066 s / 66.8 MB |
| particles | 0.066 s / 11.8 MB | 0.224 s / 7.2 MB | 0.065 s / 12.2 MB | 0.033 s / 5.4 MB |
| alloc | 0.480 s / 32.2 MB | 0.472 s / 32.4 MB | 0.482 s / 36.3 MB | 0.411 s / 118.8 MB |
| map | 0.101 s / 28.6 MB | 0.100 s / 28.5 MB | 0.123 s / 32.7 MB | 0.056 s / 23.8 MB |
| strings | 0.070 s / 39.1 MB | 0.071 s / 38.8 MB | 0.103 s / 43.1 MB | 0.102 s / 38.2 MB |
| hostcall | 0.131 s / 10.0 MB | 0.143 s / 6.3 MB | 0.132 s / 10.0 MB | 0.123 s / 2.9 MB |

Since the previous table, three changes took `nbody` from 0.335 s to
0.195 s and `particles` from 0.102 s to 0.066 s: one fuel check per loop
iteration with loop headers that keep their plain state (`nbody` 0.34 →
0.27 s in isolation, `mandel` 0.104 → 0.062 s, level with LuaJIT), guard
facts (a guard that passed is not checked again along a straight line of
code; `nbody` 0.27 → 0.21 s) and side-exit arguments built off the hot
path (0.21 → 0.19 s). `alloc`, `map` and `strings` stay
interpreted by default; their loops no longer poll the JIT once it has
refused them. In 21 alternating runs `alloc` is level with
`SPARK_JIT=0` (median 475.4 ms vs 474.9 ms); `map` is about 1% slower
(99.6 ms vs 98.3 ms). That is the heap layout the one-time analysis
(about 80 µs) leaves behind, not ongoing work: skipping the analysis
removes it, and with `MALLOC_TOP_PAD_` set the default mode is 2 ms
faster on `map` instead.

What is left against LuaJIT: `nbody` re-checks the element after every
field store (the store's slow path may copy the struct, and facts do not
survive the join), and nothing is hoisted out of loops; `fib` pays a
fixed cost per native call (frame setup, depth, register-limit and stack
checks, a fuel check after each call); `sieve` and `particles` check the
array guards on every iteration; `hostcall` is about 1 ns per call above
LuaJIT, all of it in the Rust host-function call itself (the boxed
closure, its `Result<Value, String>` return and the result type check;
the machine code around the call is about 30 instructions).

The interpreter changes merged just before this table were small:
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

`alloc`, `map` and `strings` stay interpreted in the default mode: their
loops are dominated by allocation, map access and string building, which
machine code can only hand to helpers, and forcing them through the JIT
is slower. The JIT adds 4–6 MB of peak resident memory once anything is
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
