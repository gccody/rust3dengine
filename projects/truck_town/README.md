# Truck Town: an Ember port of Godot's "Truck Town" demo

This is a port of the
[Truck Town](https://github.com/godotengine/godot-demo-projects/tree/master/3d/truck_town)
vehicle demo from the Godot demo projects (MIT) to Ember. It exists to
compare Ember's raycast vehicles, joints and renderer with Godot's (Jolt
physics at 120 Hz, the Forward+ renderer) in the same small town. The tree
is "tree low-poly" by Ricardo Sanchez and the lamp "Lowpoly lamp" by
RitiWox, both CC-BY-4.0 (see `assets/models/*_LICENSE.txt`).

```sh
cargo run -p ember-editor -- --project projects/truck_town          # editor
cargo run -p ember-runtime --bin ember-player -- --project projects/truck_town
cargo test -p ember-runtime --test truck_town                       # plays it headless
```

Pick a vehicle on the menu (click it, or press 1, 2 or 3): the minivan, the
trailer truck or the tow truck with the impounded van on its chain.

| Key | Action |
|-----|--------|
| W / Up, S / Down / Space | Accelerate, brake and reverse |
| A / Left, D / Right | Steer |
| Shift | Turbo (the meter refills while you let go) |
| H / Enter | Honk |
| L | Headlights |
| C | Exterior, interior and top-down camera |
| M | Sunrise, day, sunset and night |
| U | Speed in m/s, km/h or mph |
| F1 | Show the controls |
| Escape | Back to the menu |

Gamepads work too (triggers drive, the left stick steers).

## How it was ported

| Godot | Ember | How |
|-------|-------|-----|
| `town/model/town_model.gltf` (WebP textures, `OMI_physics_shape` trimeshes) | `assets/models/town.glb` (JPEG textures) and `town_collision.glb` (one node per collider), `TriMesh` mesh colliders | `tools/make_assets.py` |
| `town/town_scene.tscn`: trees, lamps (shadowed omni lights at night), the sun, `WorldEnvironment` (AgX, fog, procedural sky), the HUD | `scenes/main.scene.ron` (the sky is an Ember `sky_gradient` with Godot's colours) | `tools/make_scene.py` |
| `vehicles/car_base.tscn`, `trailer_truck.tscn`, `tow_truck.tscn` (`VehicleBody3D`, `VehicleWheel3D`, exhaust `CPUParticles3D`, blob shadow `Decal`, headlights, engine sound, follow camera) | `prefabs/*.prefab.ron` with `vehicle`, `vehicle_wheel`, `particle_emitter`, `decal`, `spot_light`, `audio_source`; the trailer hitch (`Generic6DOFJoint3D`) is a `LimitedBall` joint, the tow chain five capsules on `Ball` joints | `tools/make_scene.py` |
| `vehicles/vehicle.gd`, `follow_camera.gd` | `scripts/vehicle.spk`, `follow_camera.spk` | by hand |
| `car_select/car_select.gd`, `town/town_scene.gd`, `speedometer.gd` | `scripts/town.spk` | by hand |

Godot gives a `VehicleBody3D` 40 kg unless set, and every body the
project's default damping of 0.1; the prefabs say so explicitly. The demo
puts the vehicle meshes on render layer 2 and gives the blob shadow decals
a cull mask without it; the port does the same with decal layers (the
vehicles' `decal_layers: 2`, the decals' `cull_mask: 253`), so a car's
shadow never darkens the car itself. Light
energies are converted with the factors of the Brackeys port; exposure and
ambient light were calibrated against Godot frames of the same moment (the
sunlit road, the grass, the sky and the shadowed walls match within a few
levels of 255).

Regenerate the assets and scenes from a checkout of the demo projects:

```sh
git clone https://github.com/godotengine/godot-demo-projects /tmp/gdp
python3 projects/truck_town/tools/make_assets.py /tmp/gdp/3d/truck_town
python3 projects/truck_town/tools/make_scene.py
```

## Benchmark

`scenes/benchmark.scene.ron` (`scripts/bench.spk`) plays four stages back to
back, 3600 physics ticks (30 s) each, and prints one `BENCH` line per stage:
the minivan, the trailer truck and the tow truck driving a loop of the town
on an autopilot, then `traffic`, 64 minivans on the loop at once. The
autopilot (in `scripts/vehicle.spk` and Godot's `tools/godot/bench_vehicle.gd`)
replaces the player's input only: it steers at a point 5 m ahead on the
route and slows down for corners, and the cars drive with the demo's engine
force curve, steering speed and sounds. `tools/godot/bench.gd` does the
same in Godot.

Both engines measure the same two spans: the physics step (Ember's
`physics.step_ms()`: syncing the world into the simulation, the step with
its vehicle updates, writing poses back; Godot: from the end of the scripts'
`_physics_process` to the next tick or frame) and the scripts' fixed update
(`time.fixed_update_ms()`; Godot: the first to the last `_physics_process`).

```sh
cargo build --release -p ember-runtime --bin ember-player
projects/truck_town/tools/bench.sh path/to/Godot_v4.7.2-stable_linux.x86_64 /tmp/gdp/3d/truck_town 3
```

The runs happen on the GPU in a private headless compositor (cage), vsync
off, at 1152x648.

### Results

Three runs each on an RTX 3080 and an i9-10900KF (10 cores, 20 threads; Linux,
Godot 4.7.2 with Jolt). Times in milliseconds; "step" is the
physics step per 120 Hz tick, "frame" the whole frame with vsync off.
Ember's rows were measured again on 2026-12-10 (medians of three runs on an
otherwise idle machine, main at 43b7bf5 plus the small-step fix below);
Godot's are the averages of its first run (2026-12-08), since Godot was not
run again.

| Stage | Engine | Step avg | Step p50 | Step max | Scripts | Frame avg | Frame p99 | Spawn | Distance |
|-------|--------|---------:|---------:|---------:|--------:|----------:|----------:|------:|---------:|
| van | Godot | 0.157 | 0.147 | 30.6 | 0.021 | 0.769 | 1.27 | 5.92 | 184.8 m |
| van | Ember | **0.063** | **0.057** | **0.13** | **0.013** | **0.472** | **0.67** | **0.11** | 187.3 m |
| trailer | Godot | 0.154 | 0.151 | 6.54 | 0.021 | 0.774 | 1.29 | 0.36 | 144.4 m |
| trailer | Ember | **0.086** | **0.083** | **0.20** | **0.014** | **0.479** | **0.68** | **0.13** | 143.5 m |
| tow | Godot | 0.158 | 0.154 | 6.45 | 0.021 | 0.772 | 1.30 | 0.42 | 167.0 m |
| tow | Ember | **0.113** | **0.108** | **0.25** | **0.014** | **0.475** | **0.68** | **0.14** | 172.6 m |
| traffic (64 vans) | Godot | 0.499 | **0.372** | 19.4 | 0.325 | 11.96 | 16.45 | 10.38 | 163.3 m |
| traffic (64 vans) | Ember | **0.451** | 0.449 | **0.81** | **0.169** | **1.01** | **1.54** | **2.31** | 151.7 m |

The cars drive the same distances in both engines (the vehicle model is
Godot's, see `docs/scripting-api.md`). Ember renders 12x faster in the
traffic stage (64 vans with exhaust particles, headlights off) and is ahead
on everything else except Godot's median traffic step.

Against Ember's first run (2026-12-08): the traffic step fell from 0.494 to
0.451 ms (median 0.490 -> 0.449) and its frame from 1.19 to 1.01 ms; the
trailer's and tow truck's steps from 0.093 and 0.118 to 0.086 and 0.113 ms;
the frame of the single-vehicle stages rose from ~0.46 to ~0.47-0.48 ms.
Spawns fell after the prefabs a scene's scripts name were loaded with the
scene (van 0.46 -> 0.11 ms, trailer 0.62 -> 0.13 ms, tow 0.73 -> 0.14 ms):
a first spawn used to read, parse and expand the 12-14 KB prefab; now it
only copies the cached records into the world. Godot's first spawn
includes loading its scenes.

Porting the demo drove these engine changes (each its own pull request):

* Raycast vehicles follow Godot's `VehicleBody3D` model (#44); the
  minivan rested, accelerated and turned within a few percent of Godot.
* Edited transform subtrees are updated in one pass (#45): 3.9x faster.
* Edits of local components (vehicle controls, velocities, lights, sounds,
  particles) move nothing (#46): the transform refresh and the physics sync
  no longer revisit the thousand entities below 64 cars every tick.
* The physics sync follows only moves, `sync_vehicles` skips unchanged
  wheels, the write-back refreshes transforms once (#47).
* Small steps run on a 4-thread pool with the vehicles' wheel casts in
  parallel (#48).
* The player keeps one render thread instead of starting one per frame:
  after the benchmark's 220,000 frames NVIDIA's driver spun for minutes in
  its teardown when the game quit (still spinning 400 s later); the player
  now exits right after the last stage.

* A vehicle casts its wheels together: one scene query for the box around
  its four rays and one walk of each town mesh's tree below it, instead of
  one of each per wheel (a ray into the town cost about 1.3 µs, mostly
  walking the meshes' trees). Rapier's parallel contact update now gives
  each of the pool's four workers a share of a small step's ~190 pairs
  (it handed them out in blocks of 64).

Traffic physics step over these changes: 1.07 -> 0.80 -> 0.76 -> 0.49 ms
(worst step 3.4 -> 0.7 ms). The last change was measured headless, without
Godot (`cargo test --release -p ember-runtime --test truck_town -- --ignored
--nocapture traffic_step`, which prints the stage's BENCH line and the
profiler's breakdown; medians of three interleaved runs): the vehicle
update 0.137 -> 0.077 ms, rapier 0.196 -> 0.176 ms, the step's median
0.473 -> 0.41 ms.

That change also sent steps with 9 to 64 contact pairs to rapier's thread
pool (a single vehicle on the town), where they had run on the calling
thread; waking the pool cost more than the pairs. The clean benchmark of
2026-12-10 found the trailer's step 0.089 -> ~0.10 ms (median) since #109;
such steps stay on the calling thread again (`third_party/README.md`):
trailer 0.097 -> 0.083 ms, tow 0.119 -> 0.108 ms median, traffic unchanged
(three interleaved runs each).
