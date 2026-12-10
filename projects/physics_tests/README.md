# Physics Tests: an Ember port of Godot's "3D Physics Tests" demo

This is a port of the
[3D Physics Tests](https://github.com/godotengine/godot-demo-projects/tree/master/3d/physics_tests)
demo from the Godot demo projects (MIT) to Ember. It exists to compare
Ember's physics (rapier) with Godot's (Jolt, the demo's default) on the same
scenes. The robot head collision mesh is James Redmond's (fracteed, CC-BY,
created for Godot 3).

```sh
cargo run -p ember-editor -- --project projects/physics_tests          # editor
cargo run -p ember-runtime --bin ember-player -- --project projects/physics_tests
cargo test -p ember-runtime --test physics_tests                       # plays it headless
```

Keys 1-5 pick a test and R restarts it. Drag with the right mouse button to
orbit and scroll to zoom. The HUD shows the body count, the awake bodies,
the touching contact pairs and what the physics step costs
(`physics.step_ms()` and friends, see `docs/scripting-api.md`).

| Key | Test | Godot scene |
|-----|------|-------------|
| 1 | Contacts: 500 bodies of one shape dropped into a 0.2 m cube, each of the five shapes in turn | `tests/performance/test_perf_contacts.tscn` |
| 2 | Contact Islands: 16 piles of 200 bodies, each shape in turn (3200 bodies) | `tests/performance/test_perf_contact_islands.tscn` |
| 3 | Broadphase: a 20 x 20 x 50 grid of floating 0.8 m boxes (20000 bodies) added, moved by 1 m and removed | `tests/performance/test_perf_broadphase.tscn` |
| 4 | Box Stack: a tower of 10 boxes | `tests/functional/test_stack.tscn` |
| 5 | Box Pyramid: 10 rows, 100 boxes | `tests/functional/test_pyramid.tscn` |

## How it was ported

| Godot | Ember | How |
|-------|-------|-----|
| `tests/static_scene.tscn`: a 100 m `ConcavePolygonShape3D` plane and the robot head's `ConcavePolygonShape3D` | `scenes/main.scene.ron`: two fixed bodies with `mesh_collider: TriMesh` of `assets/models/ground.glb` and `robot_head.glb` (the head's transform baked into the mesh) | `tools/make_assets.py` |
| The five `RigidBody3D` templates (`BoxShape3D`, `SphereShape3D`, `CapsuleShape3D`, `CylinderShape3D`, four-point `ConvexPolygonShape3D`; 1 kg, friction 1) | `prefabs/*.prefab.ron`: the same sizes, mass and friction; the convex shape is a `ConvexHull` mesh collider of `assets/models/convex.glb` | by hand, meshes by `tools/make_assets.py` |
| `test_perf_contacts.gd`, `test_perf_broadphase.gd`, `test_stack.gd`, `test_pyramid.gd` | `scripts/tests.spk` (one runner for all tests) | ported by hand |
| `utils/camera_orbit.gd` | `scripts/camera_orbit.spk` | ported by hand |

The upstream tests draw nothing but debug collision shapes. The port gives
every body a mesh, and so does the Godot benchmark, so both engines also
render what they simulate.

Two things differ from the upstream scripts. Bodies start awake instead of
being spawned asleep and woken a second later, and the benchmark runs the
stages back to back with fixed tick counts instead of timers, so both
engines simulate exactly the same steps.

Regenerate the meshes from a checkout of the demo projects:

```sh
git clone https://github.com/godotengine/godot-demo-projects /tmp/gdp
python3 projects/physics_tests/tools/make_assets.py /tmp/gdp/3d/physics_tests
```

## Benchmark

`scenes/benchmark.scene.ron` runs the three performance tests back to back
with fixed tick counts (300 ticks per shape in the contact tests, 60 + 120 +
5 + 5 in the broadphase test: add and settle, idle with every body asleep,
move, remove) and prints one `BENCH` line per stage.
`tools/godot/bench.gd` does exactly the same in Godot with the demo's
settings (Jolt, 60 Hz, the same LCG seeds, so both engines drop bodies at the
same positions). `tools/bench.sh` runs both on the GPU inside a private
headless compositor (cage), so nothing opens on your desktop:

```sh
cargo build --release -p ember-runtime --bin ember-player
projects/physics_tests/tools/bench.sh path/to/Godot_v4.7.2-stable_linux.x86_64 /tmp/gdp/3d/physics_tests 3
```

Results (2026-12-07): i9-10900KF (10 cores, 20 threads), RTX 3080, Linux,
1280×720, vsync off. Godot 4.7.2-stable with Jolt (multithreaded); Ember
release player, rapier 0.36 with its `parallel` feature and Ember's patches
(`third_party/rapier3d`). Each figure is the median of three runs, in milliseconds; the better figure (by more than 5%)
is bold. "step" is one physics step as each engine reports it (Godot:
`Performance.TIME_PHYSICS_PROCESS`, Ember: `physics.step_ms()`, which
includes the ECS sync and write-back); "spawn/edit" is the script time to
add, move or remove the bodies. Ember's frame column was measured again on
2026-12-08 (same machine, median of three runs) after the renderer started
keeping the draws of unchanged entities between frames (#66), and Ember's
contact and broadphase/add rows on 2026-12-09 after rapier gained position
iterations and new bodies stopped wasting a step before they can sleep.

| Stage | bodies | step avg Godot | Ember | step p50 Godot | Ember | worst step Godot | Ember | frame avg Godot | Ember | spawn/edit Godot | Ember |
|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| contacts/box | 502 | 3.81 | **2.84** | 1.40 | **1.29** | 480 | **230** | 0.80 | **0.64** | 9.24 | **1.95** |
| contacts/capsule | 502 | 2.79 | **2.63** | **1.14** | 1.36 | 224 | **126** | 1.13 | **0.84** | 8.36 | **2.00** |
| contacts/cylinder | 502 | **4.52** | 5.04 | **1.83** | 1.95 | **311** | 535 | 0.87 | **0.70** | 8.21 | **1.84** |
| contacts/convex | 502 | 4.28 | **3.35** | 1.89 | **1.74** | 364 | **199** | 0.83 | **0.68** | 8.52 | **2.08** |
| contacts/sphere | 502 | **1.78** | 2.15 | **0.67** | 1.10 | 222 | **155** | 1.21 | **1.01** | 7.16 | **1.89** |
| contact_islands/box | 3202 | **7.49** | 8.82 | **4.81** | 5.60 | **350** | 460 | 5.80 | **4.77** | 56.08 | **16.38** |
| contact_islands/capsule | 3202 | **6.78** | 8.50 | 5.21 | 5.26 | **165** | 302 | 6.36 | **4.79** | 51.84 | **10.48** |
| contact_islands/cylinder | 3202 | **13.55** | 14.33 | 10.02 | **6.67** | **330** | 1364 | 13.55 | **6.12** | 51.84 | **10.36** |
| contact_islands/convex | 3202 | **9.62** | 10.17 | 6.26 | 6.34 | **317** | 493 | 7.34 | **5.97** | 53.01 | **11.53** |
| contact_islands/sphere | 3202 | **5.16** | 7.13 | **4.08** | 4.98 | **126** | 298 | 5.95 | **4.46** | 43.54 | **10.22** |
| broadphase/add | 20000 | 7.97 | **4.85** | **0.01** | 0.06 | **70.33** | 79.83 | 10.55 | **1.45** | 362 | **69.30** |
| broadphase/asleep | 20000 | **0.01** | 0.03 | **0.01** | 0.03 | **0.02** | 0.06 | 4.58 | **0.96** | – | – |
| broadphase/move | 20000 | 22.93 | **12.26** | 16.54 | **8.60** | 40.08 | **31.09** | 32.32 | **5.54** | 10.11 | **3.46** |
| broadphase/remove | 0 | 18.79 | **4.28** | **0.01** | 0.01 | 113 | **25.63** | 99.81 | **0.56** | 43.59 | **2.08** |

What it shows (43 of the 69 figures are better in Ember, 24 in Godot):

* **Pile-ups now separate like Jolt's.** Both engines end a step with
  position iterations that move overlapping bodies apart (Ember's are a
  rapier patch, see `third_party/README.md`). One step after the sixteen
  sphere piles spawn, 32,800 of their 318,400 overlapping pairs are left
  in Ember and 88,500 in Jolt. Before, rapier pushed them apart only
  through velocity, capped at 3 m/s: all of them stayed overlapped for
  three steps, a dozen steps solved ~300,000 contacts each, and the boxes
  left the pile at up to 16 m/s. That lowered Ember's average step by
  20–43% in every contact stage (cylinder islands: 25.3 → 14.3 ms against
  Jolt's 13.6 ms; convex pile: 4.65 → 3.35 ms against 4.28 ms). The piles
  stay more compact afterwards, so more bodies keep touching: the median
  step rose by 0.1–1.9 ms and the frame average with it.
* **Typical steps are faster in Ember** where many bodies move: the
  median step of the cylinder islands is 6.7 ms against 10.0 ms, and the
  step that moves 20,000 bodies at once takes 8.6 ms against 16.5 ms.
* **Frames are faster in every stage**, and spawning, moving and
  removing bodies is 3–21× faster (ECS instantiation and rapier's insertion
  against Godot's scene tree).
* **The worst step of a 500-body pile-up is lower than Jolt's** for four
  of the five shapes (230 ms against 480 ms for boxes), after three rapier
  patches (`third_party/README.md`): contacts beyond rapier's 127
  persistent colours are solved in parallel, large batches of new pairs
  skip a quadratic adjacency walk, and the contact workers no longer share
  one channel. Cylinders took 535 ms against 311 ms, and the sixteen piles
  of the islands stages 1.3–4× longer than Jolt: creating ~300,000 pairs
  costs rapier's narrow phase more, and it applies their begin-touch
  transitions on one thread. Since then the cylinders, spawned upright,
  get an exact contact instead of EPA (a parry patch, see
  `third_party/README.md`), which made the worst step of both cylinder
  stages 3.7× shorter in a headless run (see the table below; the GPU
  comparison with Jolt has not been run again).
* **Sleeping bodies are (almost) free in both engines.** With the 20,000
  floating boxes of the broadphase test asleep, a step costs Ember 0.01 ms
  in a headless run, like Jolt (0.03 ms in the table above; 9 ms before
  #14–#18). An idle step no longer wakes the physics thread pool. Drawing them is
  nearly free too: a frame of that stage costs Ember 0.96 ms against
  Godot's 4.6 ms (it was 8.7 ms), because the renderer extracts and prepares
  again only the entities the world's change log lists and keeps the
  view's culled lists while the camera stands still (#66).
* **The broadphase test is faster in Ember.** Its average add step is
  4.9 ms against Jolt's 8.0 ms, and the steps that move or remove 20,000
  bodies cost Ember a half and a quarter of Godot's. The floating boxes
  fall asleep after 0.5 s in both engines; Ember's median add step was
  5–6 ms until a new body stopped spending its first step looking as if it
  had jumped from the origin (now 0.06 ms against 0.01 ms).

The port found and fixed these engine problems (Ember before → after, same
benchmark):

| Problem | Before | After | Fix |
|---|--:|--:|---|
| Destroying 20,000 entities | 34 s | linear | children index in `World` (#6) |
| Spawning 20,000 prefab instances | 10.4 s | 66 ms | update only the instance's transforms (#7) |
| Adding / removing 20,000 bodies in physics | 1.6 s / 0.75 s | 39 ms / 8 ms | body → collider index (#9) |
| Physics step with 20,000 resting bodies | 28 ms | 12 ms | cheaper sync and write-back, no rapier `get_mut` for every body (#10) |
| 500 overlapping cylinders, worst step | 5.6 s | 1.1 s | rapier's parallel narrow phase and solver, still deterministic (#11) |
| Contact islands, cylinders, average step | 127 ms | 22 ms | same |
| Destroyed bodies kept colliding for the rest of the frame | 15 ms steps after removal | removed at the next step | #12 |
| Cached transforms stale after `on_start` | camera at its scene pose until the first frame ended | refreshed | #5 |
| Physics step with 20,000 sleeping bodies | 9 ms | 0.03 ms | world change log (#14); sync only edited entities (#15); inactive sets from the children index (#16); forget removed colliders without a scan (#17); step, write back and interpolate only awake bodies (#18) |
| Pile-up of 500 boxes, worst step | 854 ms | 219 ms | rapier patches: parallel overflow colours, batched pair registration, per-worker touch lists (#37) |
| Pile-up of 500 boxes, average step | 11.9 ms | 4.4 ms | same |
| 16 piles of 200 spheres, steps after the first | 176–210 ms | ~133 ms | solve separate islands whole, one worker each, bit-identical (#38) |
| ECS sync with 3,200 awake bodies | 1.02 ms | 0.01 ms | the sync skips the simulation's own writes (#35) |
| Write-back of 3,200 awake bodies | 0.77 ms | 0.57 ms | written in parallel (#36) |
| Frame with 20,000 resting boxes | 8.7 ms | 0.96 ms | the renderer keeps the draws of unchanged entities, their prepared draw data and the still view's culled lists (#66) |
| Frame that spawns, despawns, hides or deactivates one of 20,000 resting boxes (CPU: extraction and preparation, `layout_change_cost` in `crates/ember-runtime/tests/render_reuse.rs`) | 10.5 ms | 0.18–0.28 ms | entities that start or stop being drawn are spliced into the kept draw list: holes the renderer skips, refilled by later spawns (1.3–1.6 ms); the still view's culled lists, batches and cascade caster lists are patched with the changed draws instead of culled again (cull 0.72 → 0.04–0.09 ms, cascade casters 0.59 → 0.08 ms) |
| Frame that moves all of 20,000 boxes (CPU: extraction and preparation, `layout_change_cost`, loaded machine, medians of three interleaved runs, 2026-12-09) | 9.25 ms | 6.17 ms | the change log lists more than half the world, so extraction followed every entity's components; now the world's content log (edits of everything but transforms) says none changed, and each kept draw only takes its new matrix (extraction 4.05 → 0.82 ms). The idle frame stays at ~0.07 ms |
| Overlapping pairs one step after 16 sphere piles spawn | 318,400 (all) | 32,800 | rapier patch: position iterations, only in steps with a contact deeper than 2 cm (#72) |
| Average step of the pile-ups | 3.3–25.3 ms | 2.2–14.3 ms | same |
| First step of a pile-up (500 cylinders / 16 cylinder piles) | 1372 / 3518 ms | 535 / 1364 ms | a step counts the bodies it just spawned when choosing between the 4-thread small-step pool and all threads (#72) |
| Median step while 20,000 floating boxes fall asleep | 5.1 ms | 0.06 ms | a new body's sleep check starts from its spawn pose, not the origin (#72) |
| Worst step of the pile of 500 cylinders / the 16 cylinder piles (headless, loaded machine¹) | 2045 / 3465 ms | 560 / 905 ms | parry patch: an exact contact between cylinders with parallel axes instead of GJK and EPA (~40 µs a pair); one EPA per thread; no heap copies of manifold points |
| First step of 500 cylinders spawned into a 0.2 m cube (`first_steps_of_a_pile_up`, loaded machine¹) | 1356 ms | 498 ms | same; the pile's contact update fell from 750–980 ms to 46–76 ms |
| Step with 20,000 sleeping boxes (headless¹) | 0.016 ms | 0.010 ms | a step with no awake body runs on the calling thread instead of waking the 4-thread pool |
| First + second step of 500 cylinders / boxes / spheres spawned into a 0.2 m cube (`first_steps_of_a_pile_up`, quiet machine²) | 215 + 167 / 225 + 170 / 184 + 161 ms | 183 + 101 / 192 + 100 / 160 + 93 ms | rapier patches: a large batch of removed pairs finds its edges in a map instead of adjacency walks, rebuilds the solver graph when most pairs go and frees the pairs on the thread pool; the broad phase rebuilds the adjacency lists a large batch of stale pairs touched (27–64 → 9 ms); begin-touch sorts and the zero fill of the grown constraint buffers (30 → 3.5 ms) run on the thread pool |
| First step of 500 cylinders / boxes / spheres spawned into a 0.2 m cube (`first_steps_of_a_pile_up`, load ~5³) | 177 / 182 / 159 ms | 162 / 164 / 149 ms | rapier patch: SIMD contact constraints of 1,632 + 608 bytes instead of 2,448 + 720, and the relax pass runs the next substep's contact update (the cylinders' solver 99 → 78 ms), bit-identical results |
| Second step of 500 cylinders / boxes spawned into a 0.2 m cube (`first_steps_of_a_pile_up`, load ~5⁴) | 104 / 98 ms | 68 / 63 ms | rapier patches: the ~109,000 pairs that separate are removed in bulk (one pass over the contact graph instead of a swap-remove each; 75 → 24 ms), and the contact constraints are split by how the solver's passes use them (velocity resolution of the cylinders' first step 143 → 109 ms on one thread, 59 → 50 on four, 47 → 43 on twenty; the first step itself is unchanged within its noise); bit-identical results |
| First step of 500 cylinders / boxes spawned into a 0.2 m cube (`first_steps_of_a_pile_up`, quiet machine⁵) | 144 / 148 ms | 115 / 117 ms | rapier patches: a dense island is solved in blocks of body groups, 61 synchronised stages a pass instead of 553 colours (velocity resolution of the cylinders' first step 43 → 32 ms on twenty threads, 47 → 39 on four; `pile_up_profile`); a large batch of new pairs reserves the contact graph once, its pages faulted in on the thread pool (~20 → 8.5 ms); the begin-touch colouring writes the pairs in edge order |
| Worst step of the contacts stages (`benchmark_stages`⁵) | 112–173 ms | 92–150 ms | same |

¹ 2026-12-09, `cargo test --release -p ember-runtime --test physics_tests
-- --ignored benchmark_stages` and `-p ember-physics --test pileups --
--ignored first_steps_of_a_pile_up`, before and after interleaved, medians
of three (stages) and five (first step) runs, on a machine under a load of
about 20 from other work: the ratios hold, the absolute times are two to
four times the quiet machine's.

² 2026-12-09, `cargo test --release -p ember-physics --test pileups --
--ignored first_steps_of_a_pile_up` (`PILEUP_SHAPE` for the boxes and
spheres), before and after interleaved, medians of 18 (cylinders) and 12
runs at a load of about 3. The later steps are unchanged. `benchmark_stages`
(seven interleaved runs at a load of 8–20) showed no change in the stages
beyond its noise: their worst step is one sample that varies by ±40% from
run to run.

³ 2026-12-09, `first_steps_of_a_pile_up` (`PILEUP_SHAPE` for the boxes and
spheres), before and after interleaved, medians of 24 (cylinders) and 12
runs at a load of about 5. The second and third steps are unchanged.
`benchmark_stages` (eleven interleaved runs at a load of 4–9) showed the
pile-ups' worst steps 3–15% lower and no change in the other figures
beyond their noise.

⁴ 2026-12-10, `first_steps_of_a_pile_up` (`PILEUP_SHAPE=box` for the
boxes), before and after interleaved, medians of 18 (cylinders) and 12
runs at a load of about 5; the first and third steps are unchanged. The
solver figures are `pile_up_profile` in `third_party/rapier3d/tests`,
medians of 12 interleaved runs per thread count at a load of 5–8.

⁵ 2026-12-10, `first_steps_of_a_pile_up` (`PILEUP_SHAPE=box` for the
boxes), before and after interleaved, medians of 12 runs at a load of 2–5:
the second step is unchanged (62 → 60 / 58 → 59 ms), the third 19 → 14 /
10 → 9 ms. `benchmark_stages`, two sets of seven interleaved runs at a load
of 2–8: the contacts stages' worst steps 13–22% and their averages 3–7%
lower, medians unchanged; the islands stages' averages 1–2% higher and
medians 2% lower to 3% higher (the block layout's checks cost settled
piles ~0.04 ms a step), worst steps 1–4% lower; the broadphase stages
unchanged. Truck Town's `traffic_step` is unchanged.
