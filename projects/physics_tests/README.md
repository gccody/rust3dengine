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
release player, rapier 0.36 with its `parallel` feature. Each figure is the
median of three runs, in milliseconds; the better figure (by more than 5%)
is bold. "step" is one physics step as each engine reports it (Godot:
`Performance.TIME_PHYSICS_PROCESS`, Ember: `physics.step_ms()`, which
includes the ECS sync and write-back); "spawn/edit" is the script time to
add, move or remove the bodies.

| Stage | bodies | step avg Godot | Ember | step p50 Godot | Ember | worst step Godot | Ember | frame avg Godot | Ember | spawn/edit Godot | Ember |
|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| contacts/box | 502 | **3.76** | 11.72 | 1.41 | **0.87** | **477** | 850 | **0.79** | 0.84 | 8.86 | **1.89** |
| contacts/capsule | 502 | **2.77** | 7.92 | 1.14 | **0.97** | **224** | 639 | 1.12 | **0.98** | 8.61 | **1.80** |
| contacts/cylinder | 502 | **4.51** | 10.34 | 1.82 | **1.24** | **309** | 1107 | 0.86 | 0.86 | 8.27 | **1.81** |
| contacts/convex | 502 | **4.24** | 8.82 | 1.88 | **1.06** | **361** | 765 | 0.82 | 0.86 | 8.72 | **2.24** |
| contacts/sphere | 502 | **1.77** | 7.94 | **0.66** | 0.85 | **221** | 618 | 1.20 | 1.15 | 6.90 | **1.84** |
| contact_islands/box | 3202 | **7.54** | 19.28 | **4.83** | 5.16 | **349** | 776 | **5.86** | 7.10 | 57.27 | **15.66** |
| contact_islands/capsule | 3202 | **6.84** | 14.46 | 5.18 | 5.12 | **165** | 597 | **6.42** | 7.46 | 52.45 | **10.22** |
| contact_islands/cylinder | 3202 | **13.58** | 22.53 | 10.00 | **6.04** | **329** | 1666 | 13.52 | **8.23** | 50.94 | **10.23** |
| contact_islands/convex | 3202 | **9.58** | 17.54 | 6.26 | **5.77** | **316** | 818 | 7.31 | 7.56 | 54.56 | **11.22** |
| contact_islands/sphere | 3202 | **5.15** | 14.58 | **4.07** | 5.12 | **124** | 601 | **5.96** | 7.40 | 42.47 | **10.20** |
| broadphase/add | 20000 | 7.92 | **4.82** | **0.01** | 4.45 | **69.42** | 74.99 | **11.01** | 17.78 | 353 | **66.73** |
| broadphase/asleep | 20000 | **0.01** | 0.03 | **0.01** | 0.03 | **0.02** | 0.05 | **4.50** | 11.53 | – | – |
| broadphase/move | 20000 | 22.38 | **11.13** | 15.83 | **7.66** | 39.40 | **30.55** | 31.89 | **30.12** | 9.99 | **3.31** |
| broadphase/remove | 0 | 18.64 | **4.13** | **0.01** | 0.01 | 112 | **24.75** | 99.06 | **1.88** | 42.38 | **2.01** |

What it shows:

* **Typical steps are on par.** The median step is lower in Ember in 7 of
  the 10 contact stages, and the step that moves 20,000 bodies at once
  takes Ember 7.7 ms against Godot's 15.8 ms.
* **Spawning, moving and removing bodies is 3–21× faster in Ember** (ECS
  instantiation and rapier's insertion against Godot's scene tree).
* **The first steps of a pile-up cost Ember about 2–5× more.** 500 bodies
  dropped into one 0.2 m cube overlap almost completely: about 125,000
  touching pairs in the first step. rapier's narrow phase (EPA, slowest on
  round shapes) and solver take 0.6–1.7 s there against Jolt's 0.1–0.5 s, and
  those few steps dominate the averages.
* **Sleeping bodies are (almost) free in both engines.** With the 20,000
  floating boxes of the broadphase test asleep, a step costs Ember 0.03 ms
  and Jolt 0.01 ms (it was 9 ms in Ember before #14–#18: the ECS sync and
  write-back visited every body each step). Ember's sync now reads only the
  entities edited since the last step, and the step, write-back and
  interpolation visit only rapier's awake bodies. The remaining frame-time
  gap in that stage (11.5 ms against 4.5 ms) is rendering 20,000 meshes,
  not physics.
* **The broadphase test is now faster in Ember on average.** Bodies fall
  asleep halfway through the add stage, so its median (4.45 ms against
  0.01 ms) only reflects the awake half; average and worst steps are on par
  or better, and moving or removing 20,000 bodies costs about half as much
  as in Godot.

* **Pile-ups look different.** Jolt pushes the 500 overlapping bodies
  apart gently, while rapier flings them across the floor (up to 18 m/s in
  the first second; they spread over a 40 m radius instead of a few
  metres). Lowering rapier's `normalized_max_corrective_velocity` (3 m/s by
  default) only keeps them overlapped longer: at 0.3 m/s they still reach
  11 m/s, and the stage costs 6.5× more.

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
