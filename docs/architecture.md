# Ember architecture

Ember is a Cargo workspace of small crates with strictly one-directional
dependencies. Lower layers never know about higher ones.

```
                ┌──────────────┐
                │ ember-editor │  egui editor, gizmos, JSON-RPC server, ember-ctl
                └──────┬───────┘
                       │
                ┌──────▼────────┐
                │ ember-runtime │  game loop, Spark bindings, animation and
                └┬───┬───┬───┬─┬┘  navigation systems, scene renderer bridge,
                 │   │   │   │ │   player binary, export
                 │   │   │   │ └───────────────────────┬────────────────────┐
   ┌─────────────┘   │   │   └──────────────┐          │                    │
   │          ┌──────┘   └──────┐           │          │                    │
┌──▼─────┐ ┌──▼──────────┐ ┌────▼────────┐ ┌▼───────────┐ ┌▼────────────────┐ ┌▼─────────────────┐
│ spark  │ │ember-physics│ │ ember-audio │ │ember-render│ │ ember-animation │ │ ember-navigation │
│(script)│ │  (rapier3d) │ │   (kira)    │ │  (wgpu)    │ │  (clips, poses) │ │ (navmesh, crowd) │
└────────┘ └──────┬──────┘ └─────────────┘ └────────────┘ └─────────────────┘ └──────────────────┘
                  │
            ┌─────▼──────┐
            │ ember-core │  ECS world, components, scenes, prefabs, input,
            └────────────┘  time, project manifest, asset sources, .pak
```

| Crate | Depends on | Responsibility |
|-------|-----------|----------------|
| `ember-core` | glam, hecs, serde, ron | Data model. No GPU/audio/physics. |
| `spark` (`spark-lang`) | glam | Spark compiler + VM. Engine-agnostic: the host registers bindings. |
| `ember-physics` | ember-core, rapier3d | Syncs ECS bodies/colliders/joints with rapier, events, layered queries, character controller, mesh colliders, render interpolation. |
| `ember-audio` | kira | Clip cache (decoded or streamed), mixer buses and effects, voices with priorities and stealing, 3D attenuation/cones/doppler; silent fallback without a device. See `audio.md`. |
| `ember-renderer` | wgpu, gltf, image | PBR/IBL/CSM/SSAO/bloom/tonemap renderer with GPU skinning and morph targets; glTF import (meshes, skins, raw animation keyframes). Knows nothing about the ECS. |
| `ember-animation` | glam | Engine-agnostic animation: validated clips and sampling, layered players with crossfades, override/additive pose blending, animation events, root motion, joint palettes, easing curves. Knows nothing about entities, files or GPUs. |
| `ember-navigation` | glam | Engine-agnostic navigation: tiled Recast-style navmesh baking, A* with funnel smoothing, partial paths, raycasts, area costs, off-mesh links, carving obstacles, ORCA crowds, validated binary format. Knows nothing about entities, files or physics. See `navigation.md`. |
| `ember-runtime` | all of the above, winit | `Simulation` (the game loop), Spark bindings, `SceneRenderer`, `ember-player`, export. |
| `ember-editor` | ember-runtime, egui | `ember-editor` (GUI + headless) and `ember-ctl` (RPC client). |

## Data flow of one frame (`Simulation::frame`)

1. `Time::advance(real_dt)` (clamped, scaled).
2. Fixed steps (`FixedStepper`, default 60 Hz): `on_fixed_update(dt)` →
   navigation (`navigation::fixed_update`: links and carving obstacles
   updated, nav agents synced, crowd stepped, agents moved through their
   character controller, velocity or transform, `on_destination_reached()`)
   → global transforms → `Physics::sync_from_world` (pose/velocity edits, then
   queued forces and impulses) → `Physics::step` → `Physics::write_back` →
   physics diagnostics logged → collision events dispatched to
   `on_collision` / `on_collision_end`, impacts to `on_contact`, broken
   joints to `on_joint_break`. Scripts run *before* the step they drive (as
   in Unity), so the write-back is the last word on every pose and kinematic
   bodies and characters moved in `on_fixed_update` are interpolated like
   dynamic ones.
3. Global transforms → `Physics::update_interpolation(fixed_alpha)` stores
   each body's render pose (`InterpolatedPose`) → `on_update(dt)` for every
   script instance (stable entity-id order).
4. Lifecycle: instances are created (and `on_start` runs) for new `Script`
   components; entities destroyed via `world.destroy` run `on_destroy` and are
   despawned.
4b. Script messages (`send`/`broadcast`, queued since the last delivery) are
   delivered to `on_message` handlers in send order, within a per-frame
   budget (`ember_runtime::messages`); if any handler ran, a second lifecycle
   pass applies the spawns and destructions it caused.
5. Animation (`animation::update`): every `Animator` advances by `dt` (entity-id
   order), crossed event markers call `on_animation_event(name)`, root motion
   moves the animator entity (unless manual) and the blended pose is written
   into the bound entities' `Transform`s and `MorphWeights`; then
   `on_late_update(dt)` runs for every script and a lifecycle pass settles
   entities spawned or destroyed by those hooks.
6. Global transforms recomputed; audio listener and entity voices follow
   their entities, pausable buses pause when the time scale is 0 (or the
   host pauses), and the audio system advances by real time.
7. Input edge state is cleared; a requested scene change is applied.

The renderer is driven separately by whoever owns the window (player or
editor): `SceneRenderer` extracts draws, lights and debug lines from the
world and submits a `FrameDesc`. Transforms are taken from
`ember_core::physics::render_transform`, which applies a body's
interpolated pose to it and its descendants as long as the body's global
transform still equals the simulated one — so teleports and script edits
show immediately and are never interpolated, and scripts keep reading the
real simulated `Transform`.

## Physics details

* **Edit detection.** After each write-back the physics snapshots the exact
  local pose (and parent frame) it stored; any difference at the next sync
  is an edit by a script or the editor (kinematic bodies move there, others
  teleport). There is no tolerance, so arbitrarily slow scripted motion is
  exact, and untouched bodies are never re-teleported.
* **Collision layers.** `Collider::layers`/`mask` become rapier interaction
  groups (contacts and sensors); names live in the project manifest
  (`simulation.collision_layers`). Queries take a mask that selects
  colliders by layer.
* **Mesh colliders.** `ember-physics` cannot depend on the renderer, so it
  asks a `MeshProvider` for triangle data; the runtime implements it with the
  CPU glTF importer (`physics_meshes.rs`). Built shapes are cached by (mesh,
  kind, exact scale) and shared by every collider using them. Invalid data
  never panics: the collider is left out and a diagnostic is logged once.
* **In-place edits.** Authored changes to a body or collider are applied
  with rapier setters (only the fields that changed); a collider is only
  re-created when it moves to another body. Contacts and sensor overlaps
  therefore survive edits without spurious events. Mesh shapes are built at
  the scale rounded to 1% steps and cached in an LRU cache bounded by
  `MAX_CACHED_MESH_ELEMENTS` (shapes in use are never evicted); the cache
  and the provider's geometry are dropped on scene changes.
* **Joints** are rapier impulse joints whose frames are computed once, from
  the bodies' poses when the joint first appears, and stored; motor, limit,
  spring and break edits update the running joint in place. A missing body
  leaves the joint dormant (it resumes with the same frames), a broken one
  is removed from the entity. Break checks use the last substep's impulses
  divided by the substep length.
* **Character controller.** `move_and_slide` resolves the motion
  immediately against the current collision world (walk, then fall, then
  slide down steep slopes) and writes the entity's `Transform`; its
  kinematic body follows at the next sync and pushes dynamic bodies.

For skinned meshes (`Skin` component) `SceneRenderer`
builds the joint palette from the joint entities' world transforms and the
asset's inverse bind matrices; morphed meshes pass their `MorphWeights`.

## Animation

Clips stay in the glTF asset: an `Animator` references its `source` and binds
each glTF node index to an entity (`nodes`), a `Skin` lists its joint
entities. Model instantiation fills both in. Playback state (clip times,
layers, crossfades) is owned by the running game (`GameState::animation`), so
saving a scene never captures a half-played clip and script hot reload never
resets one. Clip math lives in `ember-animation` and is unit-tested in
isolation; `ember-renderer` imports raw keyframes and deforms vertices but
never sees clips, and the runtime glues the two together.

The per-frame animation update does not allocate once warmed up (each
animator keeps its pose buffer, prepared event markers and bindings; a
counting-allocator test enforces it). Known limits:

* Root-motion pinning and extraction use the base layer only; yaw extraction
  wraps each sampled segment to ±180°, so a clip must not turn half a
  revolution between two frames (or across its loop seam).
* There are no blend trees: blend walk and run by crossfading or by layer
  weights with `set_animation_clip_speed` for phase matching.
* A channel whose first key is late holds that key's value from time 0 (glTF
  clips start at 0 in Ember).
* A running game loads each clip library once; edited models are picked up on
  the next play session (`Animations::reload_assets` drops the cache), while
  the editor's preview cache reloads when the file changes. A model is parsed
  separately by the renderer, the clip library and model instantiation.

## Navigation

The navmesh algorithms live in `ember-navigation` (only `glam`), the glue in
`ember-runtime/src/navigation.rs`. The scene's lowest-id `nav_mesh_surface`
defines the navmesh; the editor bakes it into a `.navmesh` asset, the game
loads it at start or, without one, bakes at start when `bake_at_runtime` is
set (logged either way). Geometry comes from static colliders by default
(see `navigation.md` for the exact rule). Baking is tiled and parallel with a
deterministic result; carving obstacles rebake only the tiles they touch, and
tile salts in polygon references make agents re-plan through changed tiles.
Navigation state (crowd, carved obstacles, pending requests) lives in
`GameState::navigation`, so scene saves never capture it. Status of the parity
checklist item "navigation/pathfinding": done (baking, queries, partial paths,
areas, links, carving, crowds, serialisation, editor RPC, Spark API; see
`navigation.md` for limitations).

## Ownership & borrowing model

`GameState` owns everything a running game needs (world, physics, audio,
input, time, log, assets, script instance slots). It is the Spark host
context: every host function receives `&mut GameState`. The Spark VM, the
host registry and compiled modules live in `ScriptRuntime`, *outside*
`GameState`, so a running hook can freely mutate the game. While a hook runs,
its own instance is temporarily taken out of its slot.

## Determinism

* Entities are iterated in ascending `EntityId` order everywhere
  (scripts, physics insertion, rendering extraction).
* Physics uses ordered maps for all body/collider/joint bookkeeping;
  identical inputs produce bit-identical simulations, including joints,
  characters, mesh colliders and layers (tested).
* Spark's `math.random` is a seeded xorshift owned by the VM.
* Navmesh bakes are byte-identical for the same input regardless of thread
  count; crowds update agents in entity-id order from a snapshot of the
  previous state; `nav.random_point` uses a seeded generator.

## Editor ↔ AI control

The editor runs a JSON-RPC 2.0 server on `127.0.0.1` (port and per-session
token in `<project>/.ember/editor.json`). Every editor capability — scene
inspection and editing, script authoring/compilation, play mode with
deterministic stepping, simulated input, screenshots, export — is an RPC
method. `ember-editor --headless` runs the same core without a window.
See [rpc.md](rpc.md).
