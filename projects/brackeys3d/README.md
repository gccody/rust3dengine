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
| `ConvexPolygonShape3D` | `mesh_collider: ConvexPoints` (Godot's hull points, stored in the prefab) | generated |
| `ConcavePolygonShape3D` (doorway frame) | `mesh_collider: TriangleList` (the faces with shared corners welded, stored in the prefab) | generated |
| `RigidBody3D` barrels (1 kg), `StaticBody3D`, `AnimatableBody3D` | `rigid_body` Dynamic (mass 1), Fixed, KinematicPosition | generated |
| `CharacterBody3D` | `character_controller` set up like a CharacterBody3D (instant velocity, no coyote time or jump buffer, no auto-step, 0.1 m floor snap) | generated |
| `WorldEnvironment` (panorama sky, ACES, exposure, SSAO, glow, colour correction) and MSAA | scene settings; the 1D colour-correction gradient becomes a 3D LUT (`assets/grading/color_correction.png`) | generated, light levels calibrated |
| `project.godot` `[input]` | `input.ron` (the same action names) | generated |
| `proto_controller.gd` (178 lines) | `scripts/proto_controller.spk` (202 lines, mostly comments) | ported by hand |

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
lights ×3, +1.74 EV exposure, and 0.57× ambient. The HDRI's sun stays in the
ambient light (`ibl_max_radiance: 65504`, as in Godot; Ember clamps it to 20
by default when a scene has a sun), and a warm ambient-only tint is applied
(`ibl_tint: (1.25, 1.0, 0.8)`). The visible sky is untouched. Across five
player positions the mean absolute difference from Godot's frames is 19.2/255.
It was 23.3 when the port clamped the sun and faked the warmth with
`sky_tint`, which also paled the sky. The plain walls and the courtyard come
close. The torch-lit wall, the beams and the view through the doorway are
still darker.

Meshes cast single-sided shadows (`double_sided_shadows: false`) wherever
Godot's `cast_shadow` is the default "on". This is Godot's rule: faces the
material culls cast nothing. The kit's meshes are closed, though, so the
frames do not change.

The remaining differences:

* **No sun under the roof, in either engine.** An earlier note said Godot lit
  the floor of the roofed rooms with direct sun, because a door-shaped shadow
  shows on it. It does not: with the sun's `light_energy` at 0, Godot's frame
  at the store-room pose (player at (14.2, 0, 20), facing −z) is identical
  pixel for pixel, and the shadow on the floor is the doorway's shadow from a
  torch (hiding the `OmniLight3D`s removes it). The ceiling tiles shadow the
  floor in both engines; under the roof at the two other poses the sun changes
  at most 4 % of Godot's lower half (the opening by the table). What differs
  there is the light that is left. Without torches the floor gets more
  ambient light in Ember (sRGB (152, 120, 96) against (76, 65, 60) at the
  middle of the floor) while the back wall matches ((40, 60, 73) against
  (37, 50, 62)), and the torches add much less to the floor in Ember (+10 red
  against +44, see the next point). Measured with the 2026-12-09 build.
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

Results (2026-12-05): RTX 3080, Linux, 1280×720, vsync off, presenting through
Xwayland. Godot 4.3-stable Forward+ with Jolt; Ember release player. Each
figure is the median of three runs. Ember's frame times were measured again
on 2026-12-10 (same machine and method, median of five runs on an otherwise
idle machine, main at 43b7bf5); Godot's are from the first run, since Godot
was not run again.

| | Godot 4.3 | Ember |
|--|--:|--:|
| average frame | 0.873 ms (1145 fps) | **0.829 ms** (1206 fps) |
| p50 / p95 / p99 | 0.86 / 1.13 / 1.32 ms | **0.84 / 1.03 / 1.16 ms** |
| max | 2.2 ms | 2.4 ms |
| same, torch shadows off | 0.772 ms | **0.732 ms** |
| launch to 121st frame | 1.04 s | **0.98 s** |
| peak memory (RSS) | 403 MB | **263 MB** |
| shipped game | not measured (needs Godot's export templates) | 39 MB (34.5 MB player + 6 MB `.pak`) |

Launch, memory and size were measured on 2026-12-04; the frame-time work since
then did not change them.

Both engines are GPU-bound here, and both pay roughly 0.15 ms per frame for
the compositor to take the frame. Ember's own GPU time (`EMBER_PROFILE`, see
`docs/profiling.md`) is about 0.69 ms per frame:

| pass group | GPU ms |
|--|--:|
| shadows (four 2048² cascades, cached torch tiles) | 0.18 |
| depth + normal prepass (4× MSAA) | 0.08 |
| SSAO (half resolution, blurred, upsampled) | 0.11 |
| opaque and transparent (4× MSAA) | 0.25 |
| bloom | 0.05 |
| tone map and output | 0.03 |

The first port ran at 1.36 ms. Profiling it with the frame profiler led to
these changes, in order:

* **Torch shadow tiles are reused** while nothing in a light's range changes,
  as Godot does. Before, all 30 point-light cube faces were rendered every
  frame.
* **SSAO runs at half resolution** from one packed normal-and-depth texture,
  and closed meshes cast shadows with front faces culled.
* **Shadow filtering stops after five taps** when they agree. Only penumbra
  pixels pay for all sixteen.
* **Per-frame CPU work got cheaper:** fast entity-id hashing, cheaper
  hierarchy passes, and cached draws for unchanged mesh renderers.
* **The port's antialiasing now matches Godot's** (4× MSAA without FXAA).
* **Shadow maps are 16-bit**, as are Godot's. Their cost is bandwidth, not
  triangles.
* **Resting physics bodies are drawn exactly where they are.** The
  interpolated pose of a barrel at rest changed in its last bits every frame,
  so every torch tile it was in was re-rendered.
* **Frames are submitted on a render thread.** The next frame is culled and
  batched while the previous one is translated and submitted.
* **Prepass normals are 10-bit.** This halves the bandwidth of the
  multisampled normal target.

Presentation also matters. Through Ember's native Wayland path the same run
averages 1.04 ms (0.83 ms through Xwayland; 2026-12-09, median of three).
The GPU work is identical; the difference is that cage offers no explicit
sync (`wp_linux_drm_syncobj_manager_v1`), so NVIDIA's driver blocks in
`vkQueuePresentKHR` until each frame has finished rendering and the next
frame reaches the GPU late (details in `docs/backlog.md`). Godot cannot
turn vsync off on wlroots' Wayland at all, which is why both engines are
measured through X11.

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
  check. `input.vector(left, right, forward, back)` is Godot's
  `Input.get_vector`.
* **Spark friction points.** `math.pi` is a function (`math.pi()`); the
  compiler error says so. `deg_to_rad` is `math.radians`. Tests read and set
  plain script variables (`look_rotation`, `freeflying`) with
  `GameState::script_global` / `set_script_global`, as Godot code sets a
  property.
* **Collision shapes are stored inline.** Godot's convex and concave
  shapes become `ConvexPoints` and `TriangleList` mesh colliders holding the
  same points and faces, so the port needs no extra collision files (an
  earlier version used the models' hulls and wrote the doorway frame out as
  a `.glb`).
* **Upstream quirk.** `Barrel5` and `Barrel8` occupy exactly the same
  position in the original scene, and the port keeps them that way.
