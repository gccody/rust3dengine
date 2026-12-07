# Many Foxes: an Ember port of Bevy's `many_foxes` stress test

This is a port of Bevy's
[`examples/stress_tests/many_foxes.rs`](https://github.com/bevyengine/bevy/blob/v0.20.1/examples/stress_tests/many_foxes.rs)
(v0.20.1, MIT OR Apache-2.0) to Ember. It exists to compare skeletal
animation and GPU skinning throughput: 1000 animated foxes (the glTF sample
`Fox.glb`, 24 joints each) run in concentric rings, alternate rings in
opposite directions, every fox at its own phase of the "Run" clip.

```sh
cargo run --release -p ember-runtime --bin ember-player -- --project projects/many_foxes
cargo run -p ember-editor -- --project projects/many_foxes          # editor
cargo test -p ember-runtime --test many_foxes                       # plays it headless
```

Keys, as in Bevy: Space pauses and resumes (rings and clips), Up / Down speed
everything up / down, Left / Right seek the clips by 0.1 s, Enter crossfades
every fox to the next clip (Run, Walk, Survey). The fox count and whether
all foxes run in sync are `export` fields of the `Foxes` entity's script
(`count`, `sync`).

| Ember | Bevy 0.20.1 |
|---|---|
| ![1000 foxes in Ember](media/ember.jpg) | ![1000 foxes in Bevy](media/bevy.jpg) |

Both after 300 frames at 1920×1080. Bevy's foxes come out a little more
saturated (TonyMcMapface against AgX) and its horizon reaches further (an
infinite projection against Ember's 1000 m far plane).

## How it was ported

| Bevy | Ember | How |
|------|-------|-----|
| `setup`: one parent entity per ring with a `Ring { radius }` and a rotation direction, foxes as `WorldAssetRoot` children at `(r cos a, 0, r sin a)`, scale 0.01, rotated `base · Ry(-a)` | `scripts/foxes.spk` `on_start`: `world.spawn` per ring, `world.spawn_model("assets/models/Fox.glb", …)` per fox, parented to its ring with the same position, scale and rotation | ported by hand |
| `setup_scene_once_loaded`: play clip 2 ("Run") on repeat, `seek_to(entity index / 10)` unless `--sync` | `play_animation("Run")`, `animation_time = fox index / 10` unless `sync` | ported by hand |
| `update_fox_rings`: rotate each ring by `±speed / radius · dt` (speed 2 m/s) | `on_update`: the same rotation | ported by hand |
| `keyboard_animation_control` | `controls()` | ported by hand |
| Camera at `(1.25, 0.5, 1.5) · 0.8 · r` looking at `0.2 · (x, 0, z)`; 5000 m plane `srgb(0.3, 0.5, 0.3)`; shadow-casting sun `from_euler(ZYX, 0, 1, -π/4)`, cascades to `0.9 r` / `2.8 r` | the same camera (placed by the script for any fox count), plane and sun in `scenes/main.scene.ron`; shadows to 106.4 m (2.8 r at 1000 foxes) | by hand |
| Bevy's defaults: 10,000 lux sun, exposure EV100 9.7, ambient light 80, TonyMcMapface, MSAA 4x | sun intensity 0.2543 (10,000 lux), `exposure_ev` 5.3 (EV100 9.7), a dim procedural sky as ambient, AgX, MSAA 4x | approximated |

Two things are not exact. Ember has no flat ambient term, so a dim
procedural sky (`ibl_intensity` 0.01) stands in for Bevy's ambient light;
and Ember has no TonyMcMapface, so AgX, the closest of its tonemappers,
is used. The scene is a stress test either way: the foxes, their clips,
their rings and the lights are the same.

## Benchmark

`tools/bench.sh` builds `tools/bevy/many_foxes_bench.rs` (the upstream
example unchanged, plus a system that waits until every fox plays, skips
300 frames, records 1000 frame times, prints one `BENCH` line and exits)
with Bevy's own `stress-test` profile (release, fat LTO), and runs it and
`scenes/benchmark.scene.ron` (the same recorder in `scripts/foxes.spk`) on
the GPU inside a private headless compositor (cage) at 1920×1080 with vsync
off, so nothing opens on your desktop:

```sh
git clone --depth 1 --branch v0.20.1 https://github.com/bevyengine/bevy ~/bevy
cargo build --release -p ember-runtime --bin ember-player
projects/many_foxes/tools/bench.sh ~/bevy 3 1000 5000
```

Results (2026-12-07): i9-10900KF (10 cores, 20 threads), RTX 3080 (driver
580), Linux, 1920×1080, vsync off, MSAA 4x, 1000 recorded frames after 300
of warm-up. Bevy 0.20.1 built with its `stress-test` profile; Ember's
release player. Each figure is the median of three runs; frame times in
milliseconds, the better figure in bold.

| Foxes | entities (Ember) | frame avg Bevy | Ember | p50 Bevy | Ember | p95 Bevy | Ember | p99 Bevy | Ember | fps Bevy | Ember |
|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| 1000 | 28,000 | 3.28 | **2.72** | 3.28 | **2.69** | 3.63 | **2.97** | 3.90 | **3.16** | 305 | **368** |
| 5000 | 140,000 | **11.44** | 16.87 | **11.32** | 16.88 | **14.78** | 17.38 | **16.38** | 18.18 | **87** | 59 |

With 1000 foxes Ember is 17% faster than Bevy, with steadier frames. With
5000, Bevy is 1.5 times faster. The difference is how a frame is
scheduled. Bevy's pipelined rendering prepares and submits frame N on a
render thread while the main thread simulates frame N+1, so its frame
costs about the larger of the two. Ember does both on one thread, one
after the other, so its frame costs their sum. With 5000 foxes Ember
spends ~8 ms in the simulation (5.2 ms animating 120,000 bones, 2.8 ms of
transform propagation) and ~8 ms extracting, preparing and submitting the
render. Each half alone is faster than Bevy's frame, but their sum is
not. With 1000 foxes both halves are small enough that Ember's lighter
frame wins.

The port found eight bottlenecks, each fixed in its own pull request.
Frame times are the average with 1000 foxes, except where 5000 is marked.

| PR | Fix | Frame before | after |
|---|---|--:|--:|
| [#19](https://github.com/gccody/rust3dengine/pull/19) | Sample crowds' poses on the thread pool | 7.33 | 6.03 |
| [#20](https://github.com/gccody/rust3dengine/pull/20) | Stop sorting the change log when most of the world moved (transform refresh, physics sync) | 6.03 | 5.61 |
| [#21](https://github.com/gccody/rust3dengine/pull/21) | Fill skin palettes on the thread pool | 5.61 | 4.40 |
| [#22](https://github.com/gccody/rust3dengine/pull/22) | Write poses without a lock per bone | 4.40 | 4.18 |
| [#23](https://github.com/gccody/rust3dengine/pull/23) | Keep the full transform pass's layout and buffers between frames | 31.3 (5000) | 24.0 (5000) |
| [#24](https://github.com/gccody/rust3dengine/pull/24) | Write crowd poses through one ECS writer with cached handles | 24.0 (5000) | 17.8 (5000) |
| [#25](https://github.com/gccody/rust3dengine/pull/25) | Depth-first, parallel global transforms | 3.22 / 17.8 (5000) | 2.84 / 16.9 (5000) |

Together they took the 1000-fox frame from 7.33 ms to 2.72 ms (2.7 times
faster) and the 5000-fox frame from 31.3 ms to 16.9 ms. Still open, in
`docs/backlog.md`: pipelined rendering, the renderer's CPU cost per
skinned draw (~1 µs), the memory-bound transform pass, and the missing
features the port worked around (flat ambient light, TonyMcMapface, a
shadow-distance binding, sorting arrays in Spark).
