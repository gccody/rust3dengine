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
keeping the draws of unchanged entities between frames (#66).

| Stage | bodies | step avg Godot | Ember | step p50 Godot | Ember | worst step Godot | Ember | frame avg Godot | Ember | spawn/edit Godot | Ember |
|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| contacts/box | 502 | **3.81** | 4.36 | 1.40 | **1.00** | 480 | **219** | 0.80 | **0.64** | 9.24 | **1.95** |
| contacts/capsule | 502 | **2.79** | 3.13 | 1.14 | **1.06** | 224 | **115** | 1.13 | **0.91** | 8.36 | **1.76** |
| contacts/cylinder | 502 | **4.52** | 6.03 | 1.83 | **1.43** | **311** | 526 | 0.87 | **0.70** | 8.21 | **1.77** |
| contacts/convex | 502 | 4.28 | 4.25 | 1.89 | **1.18** | 364 | **189** | 0.83 | **0.65** | 8.52 | **1.94** |
| contacts/sphere | 502 | **1.78** | 3.20 | **0.67** | 0.96 | 222 | **123** | 1.21 | **1.06** | 7.16 | **1.77** |
| contact_islands/box | 3202 | **7.49** | 13.03 | 4.81 | **4.40** | **350** | 458 | 5.80 | **4.24** | 56.08 | **15.85** |
| contact_islands/capsule | 3202 | **6.78** | 10.37 | 5.21 | **4.89** | **165** | 296 | 6.36 | **4.56** | 51.84 | **10.30** |
| contact_islands/cylinder | 3202 | **13.55** | 18.06 | 10.02 | **5.00** | **330** | 1345 | 13.55 | **4.82** | 51.84 | **10.35** |
| contact_islands/convex | 3202 | **9.62** | 12.25 | 6.26 | **4.46** | **317** | 475 | 7.34 | **4.33** | 53.01 | **11.37** |
| contact_islands/sphere | 3202 | **5.16** | 10.08 | **4.08** | 4.56 | **126** | 289 | 5.95 | **4.68** | 43.54 | **10.25** |
| broadphase/add | 20000 | 7.97 | **5.25** | **0.01** | 5.97 | **70.33** | 78.25 | 10.55 | **1.43** | 362 | **67.38** |
| broadphase/asleep | 20000 | **0.01** | 0.03 | **0.01** | 0.03 | **0.02** | 0.06 | 4.58 | **0.96** | – | – |
| broadphase/move | 20000 | 22.93 | **12.26** | 16.54 | **8.60** | 40.08 | **31.09** | 32.32 | **5.54** | 10.11 | **3.46** |
| broadphase/remove | 0 | 18.79 | **4.28** | **0.01** | 0.01 | 113 | **25.63** | 99.81 | **0.56** | 43.59 | **2.08** |

What it shows (45 of the 69 figures are better in Ember, 23 in Godot):

* **Typical steps are faster in Ember.** The median step is lower in 8 of
  the 10 contact stages (5.0 ms against 10.0 ms for the cylinder islands),
  and the step that moves 20,000 bodies at once takes 8.6 ms against
  16.5 ms.
* **Frames are faster in every stage**, and spawning, moving and
  removing bodies is 3–21× faster (ECS instantiation and rapier's insertion
  against Godot's scene tree).
* **The worst step of a 500-body pile-up is now lower than Jolt's** for
  four of the five shapes (219 ms against 480 ms for boxes), after three
  rapier patches (`third_party/README.md`): contacts beyond rapier's 127
  persistent colours are solved in parallel, large batches of new pairs
  skip a quadratic adjacency walk, and the contact workers no longer share
  one channel. Cylinders (EPA-heavy) still take 526 ms against 311 ms, and
  the sixteen piles of the islands stages 1.3–4× longer than Jolt.
* **Pile-up averages stay 1.1–2× higher because the engines separate
  overlaps differently.** One step after the sixteen sphere piles spawn,
  Jolt has pushed them apart to 88,500 of their 318,400 overlapping pairs
  (Jolt moves bodies out of each other with position iterations). rapier
  pushes them apart through velocity, capped at 3 m/s, so all of them stay
  overlapped for three steps and take a dozen to separate. Each of those steps solves
  ~300,000 contacts (130–160 ms against Jolt's 20 ms). Loosening Ember's
  contacts until piles separate as fast throws boxes of the contacts pile
  off the 100 m plane, which Jolt does not, so the benchmark keeps the
  defaults.
* **Sleeping bodies are (almost) free in both engines.** With the 20,000
  floating boxes of the broadphase test asleep, a step costs Ember 0.03 ms
  and Jolt 0.01 ms (it was 9 ms in Ember before #14–#18). Drawing them is
  nearly free too: a frame of that stage costs Ember 0.96 ms against
  Godot's 4.6 ms (it was 8.7 ms), because the renderer extracts and prepares
  again only the entities the world's change log lists and keeps the
  view's culled lists while the camera stands still (#66).
* **The broadphase test is faster in Ember on average.** Jolt puts the
  floating boxes to sleep sooner, so its median add step is 0.01 ms against
  Ember's 6.0 ms, but its average is higher (8.0 ms against 5.3 ms), and
  the steps that move or remove 20,000 bodies cost Ember a half and a
  quarter of Godot's.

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
