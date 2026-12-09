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

## Profiling in the editor

Over RPC (`docs/rpc.md`), start a capture, play, then stop it:

```sh
ember-ctl -p my_game profiler.start
ember-ctl -p my_game play.start
ember-ctl -p my_game play.step '{"frames": 600}'
ember-ctl -p my_game profiler.stop '{"path": "profiles/run.json", "skip": 30}'
```

`profiler.stop` writes the trace and summary and returns the summary rows as JSON. Each editor
tick and each stepped frame ends one profiler frame. Editor frames include the editor's own work,
so judge a game's frame time with the player.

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
| `render: extract` (`extract: gather`, `extract: meshes`, `extract: lights & effects`), `render: probes`, `hud` | The runtime's scene renderer (`render.rs`); inside `extract: meshes`, a full extraction shows `extract: renderables` (finding the drawn entities and checking the draw cache), `extract: draws` (writing the draw list) and `extract: skin palettes` |
| `renderer: prepare` (`prepare: collect draws`, `prepare: shadow batches`, `prepare: uploads & effects`), `renderer: encode` | The renderer's CPU phases, measured by `ember-renderer` (`FrameStats::cpu`) and forwarded by the runtime (its `renderer: submit` is timed by the runtime's own scope instead) |
| `gpu: …` | `GPU_PASS_GROUPS`, measured with timestamp queries |
| `count: draw calls`, `count: triangles` | `FrameStats` |

To time more code, open a scope; it ends when the guard is dropped:

```rust
let _scope = ember_core::profiler::scope("navmesh: carve");
```

Names are `&'static str`. Group them with a prefix (`sim: `, `render: `). Code that does
more than open a scope for the profiler (formats a name, gathers a counter) should check
`profiler::is_enabled()` first. Crates that must not depend on `ember-core` (the renderer)
measure with `Instant` and let the runtime pass the spans on (`profiler::record_span`).
