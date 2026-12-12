# Profiling

Ember has a built-in frame profiler (`ember_core::profiler`). It records where each
frame's time went (CPU scopes on every thread, the GPU time of the renderer's pass groups,
draw calls and triangles) for a window of frames, and reports it two ways:

* a **summary table**: per scope, its average, median, 95th percentile and worst time per
  frame. Compare it before and after a change;
* a **Chrome trace** (JSON): open it in <https://ui.perfetto.dev> (or `chrome://tracing`) to
  see every frame on a timeline, nested scopes per thread, the GPU passes on their own track
  and the counters as graphs.

It is off by default. While off, a scope costs one relaxed atomic load, so the
instrumentation stays in shipped builds.

## Profiling a game

Set `EMBER_PROFILE` to the trace file when running the player:

```sh
cargo build --release -p ember-runtime --bin ember-player
EMBER_PROFILE=/tmp/trace.json target/release/ember-player --project projects/brackeys3d
```

The player records until the game quits, then writes `/tmp/trace.json`, the summary table
to `/tmp/trace.txt` and logs the summary. Two more variables shape the capture:

| Variable | Default | Meaning |
|----------|---------|---------|
| `EMBER_PROFILE_FRAMES` | everything (at most 100000) | Frames to record after the warm-up; the files are written as soon as they are recorded, and the game keeps running |
| `EMBER_PROFILE_SKIP` | 60 | Warm-up frames left out (shader compilation and uploads are not the game's steady state) |

Always profile release builds; debug builds are several times slower in different places.
The GPU pass times are switched on for the duration of the capture. They are measured with
timestamp queries and arrive a frame or two late, so the GPU row of a frame belongs to a frame
shortly before it.

## The Profiler window

**View → Profiler** (or "profiler" in the command palette: Ctrl+K, or the palette key of your
keymap preset) opens the editor's
Profiler, docked below the scene view. It works like Unity's Profiler or Godot's Debugger →
Profiler:

1. Press **Record**, then **Play** (or play first). The editor ends one profiler frame per
   tick and keeps the latest 600. The **Target** chooses which: **Play mode** (the default, like
   Unity's) keeps only the frames in which the game ran, so a recording you stop after the game
   keeps the game's frames instead of losing them to editor frames (while the game is stopped
   or paused the toolbar says "waiting for the game to run"); **Editor** keeps every tick, to
   profile the editor itself.
2. The **timeline** stacks each frame's time by category: Scripts, Physics, Animation,
   Rendering, the rest of the Simulation, Editor UI (the editor's panels and their painting),
   Waiting (vsync: acquiring and presenting the window's image) and Other (between frames and
   anything not instrumented). The legend gives the inspected frame's milliseconds per
   category at a glance. The guides mark 16.7 ms (60 fps) and 33.3 ms (30 fps). Hover a
   bar for its numbers; click it to inspect that frame (untick **Follow** to stay on it; ticked,
   the newest frame is shown).
3. Under the timeline: the frame's time, GPU time and counters (draw calls, triangles,
   entities, physics bodies in play mode, the editor's memory on Linux), and a **flame strip** of
   its scopes by time and nesting (hover one for its name and time).
4. **Call tree**: the frame's scopes nested as they ran, with total time (and share of the
   frame), self time (not spent in a child scope; 1 ms or more is highlighted) and calls.
   Calls of the same scope under the same parent are merged. Script hooks appear under
   `scripts` as `scripts/player.spk::on_update`, one row per script and hook. Tick **Per
   entity** to split each hook into one row per entity that ran it
   (`scripts/enemy.spk::on_update · Grunt #12`): the one slow enemy stands out.
5. **Hot spots**: every scope of all kept frames ranked by self time per frame: where the
   time goes when no single frame stands out. The filter box keeps the rows whose scope or
   entity contains the text; **Per entity** works here too.
6. Double-click a script row (a hook or, with deep profiling, a function) in either list to
   open the function in the script editor.
7. **GPU**: the inspected frame's GPU time per render pass group (shadows, opaque,
   transparent, post...) with a bar, and each group's average and worst over the kept frames.
   GPU timing switches on while recording; it needs timestamp queries and the Scene view on
   screen.
8. **Export** saves the kept frames as a Chrome trace (`.ember/profiles/profile-<time>.json`,
   with the summary table next to it) for <https://ui.perfetto.dev>. **Stop** ends recording
   and keeps the frames for inspection; **Clear** forgets them.

The category of a scope comes from its name (`editor: wait for display` → Waiting, other
`editor: …` → Editor UI, `scripts`, `*.spk::*` → Scripts, `physics…` →
Physics, `animation…`/`transforms…` → Animation, `render…`/`extract…`/`hud`/`present`… →
Rendering, `simulation`/`sim: …` → Simulation); each scope's self time is counted once, for
the nearest categorised scope around it, so the stack adds up to at most the frame.

### Time every function (deep profiling)

Per hook timing says *which script* is slow. Tick **Time every function** to see *which
function*: every Spark function a hook calls is recorded as a scope nested under the hook,
in the call tree, the flame strip, the hot spots and the exported trace
(`scripts/enemy.spk::find_target`, imported functions under their own file). A hot reload
is picked up on the next frame under the new code's names.

Deep profiling runs scripts in the interpreter copy that also serves the debugger, without
the fast loop and without native code, so profiled scripts run slower: compare functions
with each other, not with the frame time of an unprofiled run. Measured on a hook that
calls a small function 200 times (`cargo test --release -p spark-lang --test call_profile
-- --ignored --nocapture`): 0.66 µs normally (native code), 5.2 µs in the interpreter, 16 µs
with every call timed, so about 55 ns per timed call on top of the interpreter. With deep
profiling off nothing changes for scripts: the recording exists only in the debugger's
interpreter copy (the same hook takes 0.66 µs with and without this feature compiled in), and
the per-hook scopes cost one atomic load per hook call while no capture runs. Exported games
running native (ahead-of-time) scripts get per-hook times only.

## Profiling over RPC

Over RPC (`docs/rpc.md`), start a capture, play, then stop it:

```sh
ember-ctl -p my_game profiler.start
ember-ctl -p my_game play.start
ember-ctl -p my_game play.step '{"frames": 600}'
ember-ctl -p my_game profiler.stop '{"path": "profiles/run.json", "skip": 30}'
```

`profiler.stop` writes the trace and summary and returns the summary rows as JSON. Each editor
tick and each stepped frame ends one profiler frame. Editor frames include the editor's own work,
so judge a game's frame time with the player. `profiler.start {"deep": true}` also times every
Spark function.

The Profiler window's data is reachable too: `profiler.record` starts and stops recording like
its Record button, `profiler.status` tells whether it records, `profiler.frames` returns the
per-category timeline, `profiler.frame` one frame's call tree, `profiler.hotspots` the ranked
scopes and `profiler.export` writes the kept frames without stopping. They show the frames of
whatever capture runs, including one started with `profiler.start`.

## Reading the summary

```
scope                     calls     avg ms     p50 ms     p95 ms     max ms
frame                       1.0      1.251      1.268      1.545      2.881
simulation                  1.0      0.149      0.109      0.522      0.642
render                      1.0      0.843      0.840      0.948      1.258
render: extract             1.0      0.273      0.266      0.314      0.425
renderer: submit            1.0      0.308      0.298      0.384      0.644
sim: physics                1.0      0.455      0.431      0.560      0.685
gpu: Shadows                1.0      0.309      0.326      0.382      0.401
gpu: total                  1.0      1.124      1.038      1.350      1.501
count: draw calls                  238.903    248.000    290.000    298.000
```

* Times are **per frame**: a scope that runs several times in a frame (`calls` > 1) shows its
  sum. Statistics are over the frames a scope appeared in, so `sim: physics` (one fixed step
  every few frames at a high frame rate) shows the cost of a frame that has a step.
* Nested scopes are included in their parents (`render: extract` is part of `render`).
* `frame` is the time between frame ends: everything, including waiting for the GPU
  (`acquire`) and for the render thread (`wait for submit`, `wait for present`). In the
  player, preparing and recording run on the `ember-render` thread and submitting and
  presenting on the `ember-submit` thread while the main thread simulates the next step, so
  only `render: extract` and `simulation` add up on the main thread; the frame costs about
  `render: extract` plus the longer of `simulation` and `render`.
* The frame is **GPU-bound** when `gpu: total` is close to `frame` and `acquire` is large (the
  CPU waits for a free swapchain image). It is **CPU-bound** when the CPU scopes add up to the
  frame time and `gpu: total` is well below it.

## What is instrumented

| Scope | Where |
|-------|-------|
| `player: input & assets`, `render: extract` | The player's main thread (`ember-player`) |
| `render` (the renderer's prepare), `wait for present`, `acquire`, `render: record` (thread `ember-render`) | The player's render thread, overlapped with the next simulation step |
| `wait for submit` | The renderer's first queue write of a frame waiting for the render thread to submit the previous one (`FrameSubmitter::gate`) |
| `renderer: submit`, `present` (thread `ember-submit`) | The player's render thread (`ember_runtime::submit::FrameSubmitter`): finishing the command encoder, `Queue::submit` and presenting, overlapped with the next frame's simulation and preparation |
| `simulation` | `Simulation::frame` |
| `sim: frame begin`, `sim: fixed step`, `sim: physics`, `sim: navigation`, `sim: interpolation`, `sim: lifecycle`, `sim: messages`, `sim: animation`, `sim: frame end`, `sim: ui events` | The simulation's frame steps (`simulation/flow.rs`) |
| `physics: global transforms`, `physics: sync` (`physics sync: bodies`, `physics sync: colliders`, `physics sync: query bounds`), `physics: step` (`physics: rapier step`), `physics: write back` | Inside `sim: physics`: the ECS-to-rapier sync, rapier's step and the pose write-back (`ember-physics`), to tell the engine's share of a physics step from rapier's |
| `animation: setup`, `animation: sample`, `animation: events & root motion`, `animation: pose writes` | Inside `sim: animation`: scheduling the animators, advancing and sampling their players (on the thread pool for crowds), events and root motion, writing the poses into the bones (`animation.rs`) |
| `transforms: compute`, `transforms: lay out`, `transforms: write` | The full world-transform pass (`ember-core`'s `global_pass.rs`), run when much of the world moved: reading the local transforms while multiplying down the hierarchy, rebuilding the hierarchy layout (only after spawns, despawns or re-parenting), storing the results |
| `scripts` | Every script hook call (`on_update`, `on_fixed_update`, collision callbacks...) |
| `<script path>::<hook>` (`scripts/player.spk::on_update`, `::on_message` for message handlers) | Each hook call of each script, under `scripts` (or under the step that called it) |
| `<script path>::<function>` | With deep profiling: each Spark function a hook called, nested by call depth |
| `count: entities`, `count: physics bodies`, `count: memory (MB)` | The editor, once per tick while recording (bodies in play mode, memory on Linux) |
| `render: extract` (`extract: gather`, `extract: meshes`, `extract: lights & effects`), `render: probes`, `hud` | The runtime's scene renderer (`render.rs`); inside `extract: meshes`, a full extraction shows `extract: renderables` (finding the drawn entities and checking the draw cache), `extract: draws` (writing the draw list) and `extract: skin palettes` |
| `renderer: prepare` (`prepare: collect draws`, `prepare: shadow batches`, `prepare: uploads & effects`), `renderer: encode` | The renderer's CPU phases, measured by `ember-renderer` (`FrameStats::cpu`) and forwarded by the runtime (its `renderer: submit` is timed by the runtime's own scope instead) |
| `gpu: …` | `GPU_PASS_GROUPS`, measured with timestamp queries |
| `count: draw calls`, `count: triangles` | `FrameStats` |

To time more code, open a scope; it ends when the guard is dropped:

```rust
let _scope = ember_core::profiler::scope("navmesh: carve");
```

Names are `&'static str`; names made at run time go through `profiler::intern` (bounded, kept
for the process). Group them with a prefix (`sim: `, `render: `). Code that does
more than open a scope for the profiler (formats a name, gathers a counter) should check
`profiler::is_enabled()` first. Crates that must not depend on `ember-core` (the renderer)
measure with `Instant` and let the runtime pass the spans on (`profiler::record_span`).
