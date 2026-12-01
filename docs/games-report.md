# Four games built with Ember: what worked, what it cost, what was fixed

Four games were built to stress the engine and the editor from opposite ends
of the 3D space. Two are *genre benchmarks* (the mechanics of a well-known
genre, with original names, art and levels) used to compare against what a
mainstream engine offers; two are original designs. Each is a complete
project under `projects/`, played end-to-end by headless tests with simulated
input, exported as a standalone game, and was run on a real desktop
(Wayland, RTX 3080) with real mouse/keyboard input.

| Game | Kind | Project | Test |
|------|------|---------|------|
| **Cinderfall Arena** | Genre benchmark: fast arena first-person shooter | `projects/arena` | `crates/ember-runtime/tests/arena.rs` (21 + 2 ignored) |
| **Apex Drift** | Genre benchmark: arcade kart/vehicle racer | `projects/racer` | `crates/ember-runtime/tests/racer.rs` (13 + perf) |
| **Seedfall Orbit** | Original: orbital-mechanics gardening puzzle | `projects/orbit` | `crates/ember-runtime/tests/orbit.rs` (9 + perf) |
| **Lumen Swarm** | Original: real-time swarm defense strategy | `projects/swarm` | `crates/ember-runtime/tests/swarm.rs` (11 + 2 ignored) |

## What each game exercises

**Cinderfall Arena.** Quake-style movement on a dynamic capsule
(acceleration/friction, air control, strafe-jumping, bunny-hopping),
mouse-look with cursor lock and raw device motion, three weapons (hitscan
rifle, 10-pellet scattergun, rigid-body rockets with line-of-sight splash,
falloff knockback and rocket-jumping), melee "husks" steering with whisker
raycasts and ledge probes, ranged drones that keep distance, strafe and lead
their aim, waves from off-screen spawn points, pickups with respawn timers,
jump pads, lava, chain-reacting barrels, full HUD (crosshair, bars, hit/kill
markers, directional damage vignette). An aim-bot driven by real mouse input
clears waves in the test suite.

**Apex Drift.** Raycast-suspension vehicles (spring/damper per wheel through
`apply_force_at_point`/`velocity_at_point`, anti-roll, downforce, tire grip
limits per surface), closed-loop drifting that charges a two-level
mini-turbo, a ~1.1 km circuit generated from a spline at play time (banking,
a crest jump, hairpin, chicane, dirt shortcut, boost pads), checkpoint-order
validation, three AI rivals on the same physics with rubber-banding and
recovery, speed-FOV chase camera, engine sound whose pitch follows the RPM,
HUD with minimap and standings.

**Seedfall Orbit.** Softened N-body gravity in Spark on every free body,
planets and moons on analytic rails, a 600-step trajectory preview that
integrates exactly like the physics step (verified to 1e-5 units), seeds that
root on collision aligned to the surface normal and grow recursive branching
trees parented to the moving planet, four hand-designed systems plus a title
screen with `scene.load` progression. A test plays the whole game using aims
found by the game's own predictor.

**Lumen Swarm.** 240–400 fireflies owned by one manager script: separation /
alignment / cohesion with a spatial hash grid in Spark arrays, minimum spacing
guarantee, gather/spread modes; creatures path-find around a procedural map
toward lantern towers; an economy where relit towers spawn fireflies;
day/night cycle driving sun, sky, ambient and fog; HUD bars projected above
towers with `camera.world_to_screen`, minimap, wave banners. A hunting bot
wins all five nights in an ignored test.

## Performance (release build, simulation only, main branch after merging)

| Game | Scenario | Avg ms/frame | Notes |
|------|----------|--------------|-------|
| Arena | heavy wave: 60 enemies, 1,104 entities, 151 bodies, continuous fire | 0.99 (worst 2.7) | was 27 ms before the engine fixes below |
| Racer | 60 s race, 4 cars, 2,338 entities, 1,259 colliders | 1.07 (worst 1.4) | physics sync of static colliders is the largest stage (0.39 ms) |
| Orbit | 1,000 free bodies + 600-step trajectory preview | 3.9 aiming / 2.7 idle | preview ≈ 1.2 ms ≈ 2 µs per integration step in Spark |
| Swarm | 400 boids + 38-creature wave, 1,625 entities | 1.74 | ≈ 227 K script instructions/frame, ≈ 6–7 ns each incl. host calls |

All four sit far inside a 16.6 ms (60 fps) budget for simulation; rendering
runs on the GPU in parallel and was smooth on the test machine.

## Engine fixes and features the games forced

Found by building, measured, fixed with tests (all on `main`):

* **World transforms were the top hotspot in every game.** Script queries
  (`world_position`, `forward`, `camera.*`) rebuilt the transform of every
  entity per call (arena: 27 ms/frame). Fixed with O(depth)
  `World::compute_global_transform`, a rewritten O(n) single-pass
  `update_global_transforms` (3.9–5× faster), in-place setters, and
  `set_parent_keep_world` without full rebuilds.
* **Script-driven orbits gained energy** because rapier integrates constant
  forces over 4 substeps; `SimulationSettings::physics_substeps` +
  `physics.substeps()` let a game choose an energy-conserving integrator.
* **Characters stuck to walls mid-air** (average friction combine):
  `Collider::friction_combine` (Average/Min/Multiply/Max) with inspector UI.
* **Sounds turned into script errors** once 128 voices were playing, and
  silent/headless audio never freed voices: 256-voice cap, overflow plays
  silently, silent mode frees resources.
* **Camera judder at high refresh rates**: `time.fixed_alpha()` for
  interpolating physics-driven cameras.
* **Spark `let` constants** are now inlined and constant arithmetic folded.
* **New script API**: HUD (`ui.*`), cursor lock + raw mouse motion,
  `camera.screen_ray / world_to_screen / is_visible`, forces at a point,
  `audio.set_pitch / set_position / play_looped_at`, camera `fov`,
  `cast_shadows`, `light_range`, `env.*` (background, ambient, exposure,
  bloom), `physics.substeps`, `time.fixed_alpha`.
* **New tooling**: RPC `script.set_field`, `script.stats` (per-script
  instruction/time counters), `input.mouse_motion`, `input.scroll`,
  `input.mouse_scroll`; exports exclude `tools/` and scripts.
* **Desktop launch**: the editor and player find the user's Wayland/X11
  session, audio server and D-Bus themselves; the HUD draws correctly on
  gamma-space surfaces.
* **Transparency** (alpha-blended and alpha-masked materials) — the gap all
  four games reported — added to the renderer, scene format, scripts and
  inspector.

## How easy was development? (versus a mainstream engine)

What was **faster or better** than in a typical mainstream engine:

* **Testing.** Frame-exact headless simulation with simulated input made it
  routine to assert gameplay outcomes (a rocket jump reaches 3.5× jump
  height, an AI finishes a lap in 25–60 s, the predictor matches the physics
  to 1e-5). Mainstream engines rarely make this practical; here every game
  ships with such tests.
* **Automation.** The JSON-RPC editor API (deterministic `play.step`,
  simulated input, screenshots) let every game be built, played and visually
  verified without a human at the keyboard.
* **Iteration.** Sub-millisecond script compiles and hot reload with state
  preserved; scripts are small, statically typed and give located errors.
* **Performance headroom.** 1–2 ms of simulation for full games.

What **cost more time** than in a mainstream engine (in order of pain):

1. **Content tools.** Everything is primitives: no mesh generation or mesh
   colliders (the racer's road is ~1,000 boxes and needed careful pivoting to
   avoid seams), no particle system (sparks, gibs and fireflies are full
   entities), no navmesh (enemies steer reactively), no animation system.
2. **Spark's missing structure.** No structs (parallel arrays everywhere), no
   modules/imports or code sharing between scripts (1,300-line single-file
   managers; scripts talk through exported scalar fields used as
   mailboxes), no array exports, `break` exits only the innermost loop.
3. **Physics knobs.** No collision layers/filters, no center-of-mass or
   inertia control, no interpolation of non-camera bodies.
4. **Rendering niceties.** No weapon/overlay render layer, 1-px opaque debug
   lines, no decals.

Rough effort comparison: the core loops (movement, raycasts, impulses,
prefabs, HUD, AI) took about as long as in Unity or Godot; content creation
(level geometry, effects) took clearly longer because those engines ship
spline/mesh tools, particles, navmeshes and wheel colliders. Ember was
ahead on automated testing and AI-driven development.

## Recommended next engine work

1. Procedural mesh + mesh-collider API (roads, terrain, decals).
2. A GPU particle system (sparks, smoke, swarms without one entity each).
3. Spark structs and `import` of shared script modules.
4. Collision layers and query filters; center-of-mass/inertia; body
   interpolation.
5. Navmesh generation and path queries.
6. A view-model/overlay render layer and thick, alpha-blended debug lines.
