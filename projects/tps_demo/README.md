# TPS Demo: an Ember port of Godot's third-person shooter demo

This is a port of Godot's [TPS demo](https://github.com/godotengine/tps-demo)
to Ember. It exists to compare the two engines on a large lit level with
skinned characters, layered animation, character physics and effects. The
demo's code is MIT. Its models, textures and sounds are CC-BY 3.0 (Juan
Linietsky, Fernando Miguel Calabró) and its music is CC-BY 3.0 (Christian
Fernando Perucchi). See `LICENSE.md`.

```sh
cargo run -p ember-editor -- --project projects/tps_demo          # editor
cargo run --release -p ember-runtime --bin ember-player -- --project projects/tps_demo
cargo test -p ember-runtime --test tps_demo                       # plays it headless
```

You land on a gantry of the reactor hall, and four red robots guard the
level. When you come within 20 m, a robot turns towards you and walks
closer. It aims, charges for two seconds and fires its laser. Five bullets
destroy a robot: its head and shield fly off, and 15 s later a new robot
stands at its spawn point. Two flying forklifts circle the hall.

| Key | Action |
|-----|--------|
| W A S D / arrows | Walk (the camera's frame) |
| Mouse | Look |
| Right mouse (hold or tap) | Aim. Holding it aims while held; a short tap toggles aiming |
| Left mouse | Shoot (while aiming) |
| Space | Jump |
| Escape | Release the mouse (click to capture it again) |

Gamepads work too: the left stick walks, the right stick looks, LT aims,
RT shoots and A jumps.

## How it was ported

Godot's importer decides how the models look and collide: it applies
external materials, texture settings and the collision scenes built around
the meshes. So Godot exports the imported scenes itself
(`tools/godot/export.gd`, headless): one glTF per scene, plus a JSON dump of
every node. `tools/make_assets.py` turns those into Ember assets.
`tools/make_scene.py` transcribes the scenes.

| Godot | Ember | How |
|-------|-------|-----|
| `level/level.tscn` and its pieces (core, structure, props, light fixtures) | `assets/models/{core,structure,props,lights}.glb`; the collision trimeshes are in `collision.glb` | `tools/make_assets.py` |
| The mesh LODs Godot's importer generates | Import settings `assets/models/{core,structure,props}.glb.import.ron` (`lod_count: 2`, vertex-cache optimisation) and a `lod` on every mesh entity of at least 1,000 triangles (screen sizes 0.5 and 0.25, no cross-fade, like Godot's mesh LOD) | `tools/make_assets.py`, `tools/make_scene.py` |
| VoxelGI, ReflectionProbes, WorldEnvironment (SSAO, bloom, fog, ACES) | A baked irradiance volume (`scenes/level.irradiance`), reflection probes and the scene environment | `tools/make_scene.py` |
| The plasma and light-shaft `ShaderMaterial`s | `shaders/plasma.wgsl` and `light_shaft.wgsl` (Ember surface shaders) | by hand |
| `player/player.tscn`, `player.gd`, `player_input.gd`: CharacterBody3D, AnimationTree (walk and strafe blend spaces, aim layers), SpringArm3D camera, shake | `prefabs/player.prefab.ron` and `scripts/player.spk`: kinematic character, root motion through 1D/2D blend spaces, additive aim layers, the spring arm and its "shoot"/"far" offsets | by hand |
| `enemies/red_robot/red_robot.gd`, `part.gd`, its AnimationTree | `prefabs/red_robot.prefab.ron` and `scripts/robot.spk` | by hand |
| `player/bullet/bullet.gd` and its explosion | `prefabs/bullet.prefab.ron` and `scripts/bullet.spk` | by hand |
| `level/level.gd` (spawning, respawns) | `scripts/level.spk` | by hand |
| Flying forklifts (`CPUParticles3D` thrusters, spot light) | `prefabs/flying_forklift.prefab.ron`, `scripts/spin.spk` and `forklift.spk` | `tools/make_scene.py` |

The port keeps Godot's conventions where gameplay depends on them:

* **The camera rig.** Godot's SpringArm3D is yawed by 180° and tilted down
  by 20°, so the camera rides the arm's +Z behind the player. Aiming moves
  the arm to (-0.6, -0.3, 1.1) in 0.5 s. The arm's ray ignores the shape it
  starts inside, as Godot's does.
* **The player's orientation.** It turns its -Z towards the input
  direction, and the model walks along its +Z.
* **Collision layers.** Godot lets two bodies touch when either one's mask
  covers the other's layer; Ember needs both. The generator gives the
  level's statics the layers of the actors that collide with them.

To regenerate the assets and scenes from a checkout of the demo, run:

```sh
git clone https://github.com/godotengine/tps-demo /tmp/tps-demo
python3 projects/tps_demo/tools/make_assets.py path/to/Godot_v4.7.2 /tmp/tps-demo
python3 projects/tps_demo/tools/make_scene.py
```

Known differences:

* Godot's VoxelGI lights some emissive trims (the cyan floor panels, the
  orange backdrop behind the first gantry) more strongly than Ember's
  irradiance volume does.
* The forklifts' projector texture is not supported.
* The robot's laser skips Godot's noise cut-off.
* There is no impact flash where the laser hits.

## Benchmark

`scenes/benchmark.scene.ron` (`scripts/bench.spk`) runs the level as in the
game: the player and four robots are spawned and the forklifts circle. A
camera flies a closed loop through the six reference views of
`scripts/view_camera.spk`, one step per rendered frame. After 180 warm-up
frames it times 1800 frames and prints one `BENCH` line.
`tools/godot/bench.gd` does the same in Godot, with the demo's default
settings (VoxelGI, SSAO, bloom, volumetric fog, shadows).

```sh
cargo build --release -p ember-runtime --bin ember-player
projects/tps_demo/tools/bench.sh path/to/Godot_v4.7.2-stable_linux.x86_64 /tmp/tps-demo 3
```

The runs use the GPU in a private headless compositor (cage), with vsync
off, at 1280x720. Each engine imports first: Godot with `--import`, Ember
with one untimed run that fills its geometry cache (the generated levels
of detail).

### Results

Three runs each on an RTX 3080 and an i9-10900KF (Linux, Godot 4.7.2,
Forward+), averaged. Frame times in milliseconds, vsync off. Ember's row was
measured again on 2026-12-10 (median of five runs on an otherwise idle
machine, main at 43b7bf5); Godot's is from its earlier run, since Godot was
not run again.

| Engine | Avg | p50 | p95 | p99 | Max | FPS |
|--------|----:|----:|----:|----:|----:|----:|
| Godot | 2.385 | 2.340 | 3.060 | 3.643 | 4.648 | 419 |
| Ember | **1.227** | **1.140** | **1.780** | **2.000** | **2.913** | **815** |

Ember renders the level with 49% less frame time (95% more frames per
second) and steadier frames (it was 1.261 ms in four runs on 2026-12-09).
When the port landed, Ember trailed at 2.747 ms average against Godot's
2.459. The level has 1,150 unique meshes and about
3,400 draw calls a frame, and the draw path was CPU-bound on the render and
submit threads (the GPU needs about 1.3 ms).

Porting the demo drove these engine changes (each its own pull request):

* 1D and 2D animation blend spaces (#55) for the walk, strafe and aim
  graphs.
* Root-motion settings (#56): the root bone, and which axes go to the body.
* The glTF importer reads `KHR_node_visibility` and skips
  `KHR_animation_pointer` channels (#57). Godot 4.7 writes both.
* Characters fall along the walls they touch (#58). The player no longer
  hangs in corners.
* Acquired frames keep their window surface alive (#59). A game quitting
  while its last frame was presented on the render thread could crash.
* Cheaper draw collection for levels of rigid meshes (#61). The skinning
  cull no longer wakes the thread pool for rigid draws, and material keys
  use a fast hash: collect draws 1.10 -> 0.70 ms.
* Rigid meshes share pooled vertex and index buffers (#62), so a draw no
  longer rebinds two buffers: submit 1.68 -> 0.74 ms, frame 2.52 -> 1.89 ms.
* Animated skeletons no longer force a full scene extraction every frame
  (the limit on edits for the incremental path counts the whole world, not
  the drawn entities; the level's few hundred bone edits a frame went over
  it): frame 2.22 -> 1.57 ms. Reflection probe captures keep their own
  prepared draws and shadow maps between faces: with the level's first probe
  set to `Realtime`, 5.6-6.3 -> 3.3-4.1 ms; with all three, 11.4-12.2 ->
  7.4-8.1 ms.
* Generated levels of detail for the level's three heavy models, as
  Godot's importer makes them, and captures that choose levels from their
  own position (reflection probe faces, irradiance bakes, dynamic GI
  surface captures): triangles a frame 2.88 M -> 1.80 M, GPU time
  1.50 -> 1.06 ms, frame 1.61 -> 1.26 ms (same player, interleaved runs);
  a dynamic GI surface capture 0.75 -> 0.43 ms per probe. The simplifier
  stops near 40% of the triangles on these hard-edged meshes (their UV
  seams), so they get two levels.
* Capture faces list the draws in range of their capture point once per
  probe, and bakes reuse prepared draws across probes: the 6 x 3 x 6
  irradiance bake 326-340 -> 288-296 ms (291-306 before the levels of
  detail), a reflection probe face's draw loop 41-53 us (63-67 before the
  levels). The camera's level choice is kept while the camera stays within
  the distance band where it stands: 0.11-0.22 -> 0.01 us per `Lod`
  entity. Skinned and morphed `Lod` objects send every level to captures
  too, sharing one joint palette. The benchmark frame is unchanged (1.238
  -> 1.231 ms average, three interleaved runs).
