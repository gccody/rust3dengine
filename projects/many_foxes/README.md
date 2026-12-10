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

Both after 300 frames at 1920×1080, both tone mapped with TonyMcMapface (the
ground comes out (108, 162, 106) in Ember and (108, 163, 106) in Bevy). Bevy's
horizon reaches further (an infinite projection against Ember's 1000 m far
plane).

## How it was ported

| Bevy | Ember | How |
|------|-------|-----|
| `setup`: one parent entity per ring with a `Ring { radius }` and a rotation direction, foxes as `WorldAssetRoot` children at `(r cos a, 0, r sin a)`, scale 0.01, rotated `base · Ry(-a)` | `scripts/foxes.spk` `on_start`: `world.spawn` per ring, `world.spawn_model("assets/models/Fox.glb", …)` per fox, parented to its ring with the same position, scale and rotation | ported by hand |
| `setup_scene_once_loaded`: play clip 2 ("Run") on repeat, `seek_to(entity index / 10)` unless `--sync` | `play_animation("Run")`, `animation_time = fox index / 10` unless `sync` | ported by hand |
| `update_fox_rings`: rotate each ring by `±speed / radius · dt` (speed 2 m/s) | `on_update`: the same rotation | ported by hand |
| `keyboard_animation_control` | `controls()` | ported by hand |
| Camera at `(1.25, 0.5, 1.5) · 0.8 · r` looking at `0.2 · (x, 0, z)`; 5000 m plane `srgb(0.3, 0.5, 0.3)`; shadow-casting sun `from_euler(ZYX, 0, 1, -π/4)`, cascades to `0.9 r` / `2.8 r` | the same camera (placed by the script for any fox count), plane and sun in `scenes/main.scene.ron`; shadows to 2.8 r, set by the script (`env.set_shadow_distance`; the scenes keep 106.4 m, the 1000-fox value, for the editor) | by hand |
| Bevy's defaults: 10,000 lux sun, exposure EV100 9.7, ambient light 80, TonyMcMapface, MSAA 4x | sun intensity 0.2543 (10,000 lux), `exposure_ev` 5.3 (EV100 9.7), a flat white ambient light of 80 cd/m² (`flat_ambient_intensity` 0.0020345 = 80 / 39,321.6) and no sky light (`ibl_intensity` 0), TonyMcMapface (the same 48³ LUT), MSAA 4x | by hand |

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
milliseconds, the better figure in bold. Ember's figures were measured again
on 2026-12-10 (same machine and method, median of three runs on an otherwise
idle machine, main at 43b7bf5, with every change in the table below); Bevy's
are from the first run, since Bevy was not run again.

| Foxes | entities (Ember) | frame avg Bevy | Ember | p50 Bevy | Ember | p95 Bevy | Ember | p99 Bevy | Ember | fps Bevy | Ember |
|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| 1000 | 28,000 | 3.26 | **1.28** | 3.26 | **1.28** | 3.66 | **1.38** | 3.90 | **2.20** | 307 | **781** |
| 5000 | 140,000 | 11.54 | **6.44** | 11.41 | **6.45** | 15.08 | **7.19** | 16.65 | **7.91** | 87 | **155** |

Ember is faster at both sizes: 2.5 times Bevy's frame rate with 1000 foxes,
1.8 times with 5000, where its worst frames are also 52% shorter (p95, p99).
On 2026-12-08 it was 2.3 and 1.3 times (1.43 and 8.90 ms); the extraction
and crowd-simulation work since then (the last rows of the table below) took
10% and 28% off the frame. Both engines pipeline: the main thread extracts
what the renderer needs, then simulates frame N+1 while a render thread
prepares and submits frame N, so a frame costs extraction plus the larger of
the two. With 5000 foxes Ember spent (player profile, 2026-12-08) ~2.3 ms
extracting (1.1 ms of it filling 120,000 joint matrices on the thread pool),
~6.0 ms simulating (0.6 ms scheduling the animators, 1.4 ms sampling their
clips and 1.5 ms writing 100,000 bone transforms, all but the scheduling on
the thread pool, and 2.0 ms of transform propagation) and ~4.7 ms preparing
and submitting on the render thread, which the simulation hid. Extraction
has since dropped to ~1.3 ms and the simulation to ~4.6 ms (headless
profiles, below), so the frame is now close to extraction plus the render
thread. `cargo test --release -p ember-runtime --test many_foxes --
--ignored --nocapture crowd_simulation` prints the simulation's share of
that profile without a GPU (`FOXES` sets the count), and `... crowd_render`
the extraction's and the render thread's on a headless GPU, without the
simulation running beside them.

The port found these bottlenecks; the table lists the pull request that
fixed each. Frame times are the average with 1000 foxes, except where 5000
is marked.

| PR | Fix | Frame before | after |
|---|---|--:|--:|
| [#19](https://github.com/gccody/rust3dengine/pull/19) | Sample crowds' poses on the thread pool | 7.33 | 6.03 |
| [#20](https://github.com/gccody/rust3dengine/pull/20) | Stop sorting the change log when most of the world moved (transform refresh, physics sync) | 6.03 | 5.61 |
| [#21](https://github.com/gccody/rust3dengine/pull/21) | Fill skin palettes on the thread pool | 5.61 | 4.40 |
| [#22](https://github.com/gccody/rust3dengine/pull/22) | Write poses without a lock per bone | 4.40 | 4.18 |
| [#23](https://github.com/gccody/rust3dengine/pull/23) | Keep the full transform pass's layout and buffers between frames | 31.3 (5000) | 24.0 (5000) |
| [#24](https://github.com/gccody/rust3dengine/pull/24) | Write crowd poses through one ECS writer with cached handles | 24.0 (5000) | 17.8 (5000) |
| [#25](https://github.com/gccody/rust3dengine/pull/25) | Depth-first, parallel global transforms | 3.22 / 17.8 (5000) | 2.84 / 16.9 (5000) |
| [#27](https://github.com/gccody/rust3dengine/pull/27) | Cache skinned draws, check the draw cache on the thread pool | 16.9 (5000) | 16.0 (5000) |
| [#28](https://github.com/gccody/rust3dengine/pull/28) | Pipeline rendering with the simulation (render thread) | 2.72 / 16.0 (5000) | 2.12 / 12.56 (5000) |
| [#29](https://github.com/gccody/rust3dengine/pull/29) | Cull deformed draws on the thread pool, upload the frame's palettes as given | 12.56 (5000) | 12.39 (5000) |
| [#30](https://github.com/gccody/rust3dengine/pull/30) | Write crowd poses on the thread pool (`World::par_write`) | 12.39 (5000) | 11.99 (5000) |
| [#31](https://github.com/gccody/rust3dengine/pull/31) | Schedule animators by walking both id-ordered lists | 11.99 (5000) | 11.68 (5000) |
| [#32](https://github.com/gccody/rust3dengine/pull/32) | Keep skins' joint handles between frames | 11.68 (5000) | 11.49 (5000) |
| [#33](https://github.com/gccody/rust3dengine/pull/33) | One lookup per cached draw in extraction | 11.49 (5000) | 10.94 (5000) |
| [#70](https://github.com/gccody/rust3dengine/pull/70) | Physics sync: one pass over the bodies when a crowd's edits outnumber them (following 100,000 bone edits cost a step 45 ms, and a 5000-fox frame that ran one fell into a spiral of steps) | 56.4 (5000) | 11.0 (5000) |
| [#70](https://github.com/gccody/rust3dengine/pull/70) | One keyframe search per clip timeline and typed channel sampling; the transform pass reads the local transforms as it multiplies; cached draws copied on the thread pool | 1.80 / 11.0 (5000) | 1.61 / 10.2 (5000) |
| [#70](https://github.com/gccody/rust3dengine/pull/70) | Pose evaluation scratch shared per work item instead of kept by each character | 1.61 / 10.2 (5000) | 1.46 / 9.27 (5000) |
| [#70](https://github.com/gccody/rust3dengine/pull/70) | Crowds keep their list of bones to write while it stays the same | 1.46 / 9.27 (5000) | 1.43 / 8.90 (5000) |
| [#126](https://github.com/gccody/rust3dengine/pull/126) | 48-byte pose slots; the transform pass checks ids and parent links only after a hierarchy edit and keeps its results packed; animators compared with their runtimes only after an animator edit; bone lists rebuilt only when the animated nodes change; no per-bone change log for a crowd | sim 0.57 / 6.38 (5000) | sim 0.46 / 4.61 (5000) |
| next | Extraction keeps the draw list while a crowd's bones move: the world's content log (edits of everything but transforms) says which entities to extract again, every other draw only takes its new matrix, and skinned draws keep their palette slices | extract 0.44 / 2.45 (5000) | extract 0.18 / 1.26 (5000) |

Joint palettes were then cut to 48 bytes a joint (3×4 rows, the bottom row
of a palette matrix is always the same; [#125](https://github.com/gccody/rust3dengine/pull/125)): the render thread's
uploads of 5000 foxes took 1.40 ms and take 1.13 ms (`crowd_render`,
medians of three interleaved runs; the upload is bound by the bus, so
copying on more threads did not help).

Together they took the 1000-fox frame from 7.33 ms to 1.28 ms (5.7 times
faster) and the 5000-fox frame from 31.3 ms to 6.44 ms (4.9 times; player
benchmark, 2026-12-10). The #126 row is the headless simulation's p50
(`crowd_simulation_profile`, 15 interleaved runs each on a loaded machine,
2026-12-09), not the player's frame. Within it, at 5000 foxes: sampling 1.34
to 0.95 ms (slots of 48 bytes instead of 96, the bone lists not read again
while the animated nodes stay the same), pose writes 1.49 to 1.06 ms (the
slots, and 100,000 ids a frame no longer copied into the change log), the
transform pass 2.23 to 1.74 ms (ids and parent links read only after a
hierarchy edit, results kept as 48-byte columns), scheduling 0.64 to 0.48 ms
(source paths compared only after an animator edit) and the sequential
events and root-motion pass 0.14 to 0.01 ms.

The last row is the headless `crowd_render_profile`'s extraction (medians
of three interleaved runs on a loaded machine, 2026-12-09; its frame, which
runs extraction, simulation and rendering one after the other, went from
3.19 to 2.73 ms with 1000 foxes and from 12.34 to 11.27 ms with 5000).
Extraction no longer finds and checks every renderable and writes every
draw (0.14 + 0.12 ms with 1000 foxes, 0.61 + 0.69 ms with 5000; the kept
draws now take 0.04 and 0.26 ms) and no longer reserves each skin's palette
slice one after the other; the palettes themselves take 0.13 and 0.98 ms
(were 0.15 and 1.07). The render thread's draw collection rose by 0.04 and
0.11 ms (see `docs/backlog.md`). The player benchmark with #125, #126 and
this change is the table at the top (1.43 → 1.28 ms with 1000 foxes,
8.90 → 6.44 ms with 5000).

Still open, in `docs/backlog.md`: the memory-bound pose writes, transform
pass and skin palettes, the rest of sampling, and the render thread's draw
collection. The script fits the shadow distance to the crowd as Bevy does
(`env.set_shadow_distance(2.8 * radius)`) and sorts its frame times with
`sort()`.
