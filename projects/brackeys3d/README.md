# Brackeys 3D: an Ember port of "How to make a 3D game in Godot"

This is a port of the project from Brackeys' Godot 3D tutorial
([video](https://www.youtube.com/watch?v=ke5KpqcoiIU),
[repository](https://github.com/Brackeys/3d-game-in-godot)) to Ember. It exists
to compare the two engines on the same game: the look, the frame rate, and what
building it was like. The upstream project is CC0, including the models,
textures and ProtoController. The sky is Poly Haven's *Autumn Field Pure Sky*
(CC0), downsampled from 4k to 2k.

The game is a small dungeon built from a modular kit: a start room with a
doorway into a roofless hall, a closed storeroom, torches, props and stacked
barrels. You explore it with Brackeys' first-person ProtoController.

```sh
cargo run -p ember-editor -- --project projects/brackeys3d           # editor
cargo run -p ember-runtime --bin ember-player -- --project projects/brackeys3d
cargo test -p ember-runtime --test brackeys3d                        # plays it headless
```

The controls match the original: click to capture the mouse and Escape to
release it. WASD moves, Space jumps and Shift sprints. The backquote key
toggles freefly (noclip).

## How it was ported

| Godot | Ember | How |
|-------|-------|-----|
| `main.tscn` (192 nodes, 29 instanced scenes) | `scenes/main.scene.ron` (190 records, 625 entities once the prefabs expand) | generated |
| `scenes/*.tscn`, the ProtoController scene | `prefabs/*.prefab.ron` (linked instances, same names) | generated |
| editable-children override (the opened door of `WallDoorway2`, its extra collision shape) | prefab instance override plus a child added to the instance | generated |
| `.import` material remaps, `mat_*.tres` | `material_asset` and `assets/materials/*.material.ron` | generated |
| `CollisionShape3D` box, cylinder, capsule | `collider` (on the body, or on child entities for compound bodies) | generated |
| `ConvexPolygonShape3D` | `mesh_collider: ConvexHull` of the model | generated |
| `ConcavePolygonShape3D` (doorway frame) | `mesh_collider: TriMesh` of `assets/collision/wall_doorway.glb` | generated |
| `RigidBody3D` barrels (1 kg), `StaticBody3D`, `AnimatableBody3D` | `rigid_body` Dynamic (mass 1), Fixed, KinematicPosition | generated |
| `CharacterBody3D` | `character_controller` set up like a CharacterBody3D (instant velocity, no coyote time or jump buffer, no auto-step, 0.1 m floor snap) | generated |
| `WorldEnvironment` (panorama sky, ACES, exposure, SSAO, glow, colour correction) and MSAA | scene settings; the 1D colour-correction gradient becomes a 3D LUT (`assets/grading/color_correction.png`) | generated, light levels calibrated |
| `project.godot` `[input]` | `input.ron` (the same action names) | generated |
| `proto_controller.gd` (178 lines) | `scripts/proto_controller.spk` (213 lines, mostly comments) | ported by hand |

Everything except the controller script comes from `tools/godot_to_ember.py`.
It is a small, general `.tscn`/`.tres` converter for the node types this
project uses. Re-run it instead of editing generated files:

```sh
git clone https://github.com/Brackeys/3d-game-in-godot /tmp/brackeys
python3 projects/brackeys3d/tools/godot_to_ember.py /tmp/brackeys/3d_game
```

### Matching the look

Godot's light energies are not physical, and Ember's are (see
`docs/renderer.md`, "Light units and exposure"). I rendered both engines from
the same cameras and compared the average colour of walls, floor, beams and
props. Then I set the converter's factors so the regions match: sun ×3.2, omni
lights ×3, +1.74 EV exposure and 1.15× ambient. The plain walls, floor and
ceiling now land within about 10/255 of Godot's. The torch-lit wall, the
beams and the view through the doorway stay 20–40/255 darker.

Those remaining differences each have a cause:

* **Ambient colour.** If a scene has a directional light, Ember clamps the
  HDRI's own sun out of the image-based lighting so the sun is not counted
  twice. Godot keeps it, which makes its ambient light warm. The port adds a
  warm `sky_tint` to compensate. As a side effect, the visible sky is a little
  paler than in Godot.
* **Sun through the roof.** The ceiling tiles are open on top. In Godot,
  shadow casting follows the material's back-face culling, so the roof casts
  no sun shadow and sunlight falls on the floor beneath it. Ember's shadow
  pass sees the roof and shades the floor, which is physically right but
  looks darker there than the original.
* **Torch falloff.** Godot's omni attenuation spreads the torch light a bit
  wider.
* **Tonemapping.** Godot's ACES has a "white" parameter (6 here); Ember's
  fitted ACES does not.

## Benchmark

`scenes/benchmark.scene.ron` loads the level, switches the player off and flies
a camera along a fixed loop through both rooms, one step per frame. It skips
120 warm-up frames, then prints average, percentile and max frame times for
1200 frames. `tools/godot/bench.gd` does exactly the same in the original
project. `tools/bench.sh` runs both engines on the GPU inside a private
headless compositor (cage), so nothing opens on your desktop:

```sh
cargo build --release -p ember-runtime --bin ember-player
projects/brackeys3d/tools/bench.sh path/to/Godot_v4.3-stable_linux.x86_64 /tmp/brackeys/3d_game 3
```

Results (2026-12-04): RTX 3080, Linux, 1280×720, vsync off, presenting through
Xwayland. Godot 4.3-stable Forward+ with Jolt; Ember release player. Each
figure is the median of three runs.

| | Godot 4.3 | Ember |
|--|--:|--:|
| average frame | **0.89 ms** (1120 fps) | 1.36 ms (735 fps) |
| p50 / p95 / p99 | 0.87 / 1.17 / 1.53 ms | 1.36 / 1.57 / 2.12 ms |
| max | 2.6 ms | 2.9 ms |
| same, torch shadows off | 0.78 ms | 1.00 ms |
| launch to 121st frame | 1.04 s | **0.98 s** |
| peak memory (RSS) | 403 MB | **263 MB** |
| shipped game | not measured (needs Godot's export templates) | 39 MB (34.5 MB player + 6 MB `.pak`) |

Ember's frame is GPU-bound. `render.stats` from the start camera reports
1.39 ms of GPU time: shadows 0.51 ms, opaque 0.38 ms, SSAO 0.27 ms and depth
prepass 0.12 ms. That covers 474 draws and 640k triangles, most of them shadow
passes.

Most of the gap is shadows. Turning the five torch shadows off saves Ember
0.36 ms but Godot only 0.11 ms. Ember renders the 30 point-light cube faces
every frame. Godot keeps a positional light's shadow until something in its
range changes, and nothing here moves.

Presentation also matters. Through Ember's native Wayland path the same run
averages 2.2 ms. Godot cannot turn vsync off on wlroots' Wayland at all, which
is why both engines are measured through X11.

## What porting it was like

These are notes from doing the port.

* **No GUI needed.** I built, checked and tuned the whole port against a
  headless editor over JSON-RPC: scene checks, screenshots from the game
  camera, play mode with simulated input, and undoable edits. The gameplay
  checks are ordinary `cargo test`s (`crates/ember-runtime/tests/brackeys3d.rs`).
  Godot can run headless, but rendering it needed a GPU-backed compositor.
  Godot's `--import` also did not finish within five minutes here; opening
  the editor headless did the import.
* **No import step.** Ember loads `.glb` files directly. Godot needs its
  import cache (`.godot/`) and `.import` files, and the material remaps live
  in those `.import` files.
* **Instanced scenes map cleanly.** Linked prefabs with overrides behave like
  Godot's instanced scenes and editable children. Godot's instance names
  become name overrides, and the door that `main.tscn` swings open is a
  transform override.
* **Less controller code.** Ember's character motor replaces the hand-written
  velocity, gravity and floor logic. Configured like a CharacterBody3D it
  walks at exactly 7 m/s, sprints at 10 m/s and jumps 1.03 m, which the tests
  check. The Spark port is still longer than the GDScript, because Ember has
  no `Input.get_vector` over four actions.
* **Spark friction points.** `math.pi` is a function (`math.pi()`); the
  compiler error says so. `deg_to_rad` is `math.radians`. A test can only set
  *exported* script variables, so `look_rotation` became `export var` (Godot
  would just set the property).
* **Collision shapes need meshes.** Ember has no inline convex-point or
  triangle-soup shapes. Convex shapes use the model's hull, and the doorway's
  concave shape is written out as a small `.glb`.
* **Upstream quirk.** `Barrel5` and `Barrel8` occupy exactly the same
  position in the original scene, and the port keeps them that way.
