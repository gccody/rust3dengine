# Ember architecture

Ember is a Cargo workspace of small crates with strictly one-directional
dependencies. Lower layers never know about higher ones.

```
                ┌──────────────┐
                │ ember-editor │  egui editor, gizmos, JSON-RPC server, ember-ctl
                └──────┬───────┘
                       │
                ┌──────▼────────┐
                │ ember-runtime │  game loop, Spark bindings, animation system,
                └┬───┬───┬───┬─┬┘  scene renderer bridge, player binary, export
                 │   │   │   │ └───────────────────────┐
   ┌─────────────┘   │   │   └──────────────┐          │
   │          ┌──────┘   └──────┐           │          │
┌──▼─────┐ ┌──▼──────────┐ ┌────▼────────┐ ┌▼───────────┐ ┌▼────────────────┐
│ spark  │ │ember-physics│ │ ember-audio │ │ember-render│ │ ember-animation │
│(script)│ │  (rapier3d) │ │   (kira)    │ │  (wgpu)    │ │  (clips, poses) │
└────────┘ └──────┬──────┘ └─────────────┘ └────────────┘ └─────────────────┘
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
| `ember-runtime` | all of the above, winit | `Simulation` (the game loop), Spark bindings, `SceneRenderer`, `ember-player`, export. |
| `ember-editor` | ember-runtime, egui | `ember-editor` (GUI + headless) and `ember-ctl` (RPC client). |

## Data flow of one frame (`Simulation::frame`)

1. `Time::advance(real_dt)` (clamped, scaled).
2. Fixed steps (`FixedStepper`, default 60 Hz): global transforms →
   `Physics::sync_from_world` → `Physics::step` → `Physics::write_back` →
   physics diagnostics logged → collision events dispatched to
   `on_collision` / `on_collision_end`, impacts to `on_contact`, broken
   joints to `on_joint_break` → `on_fixed_update(dt)`.
3. Global transforms → `Physics::update_interpolation(fixed_alpha)` stores
   each body's render pose (`InterpolatedPose`) → `on_update(dt)` for every
   script instance (stable entity-id order).
4. Lifecycle: instances are created (and `on_start` runs) for new `Script`
   components; entities destroyed via `world.destroy` run `on_destroy` and are
   despawned.
5. Animation (`animation::update`): every `Animator` advances by `dt` (entity-id
   order), crossed event markers call `on_animation_event(name)`, root motion
   moves the animator entity and the blended pose is written into the bound
   entities' `Transform`s and `MorphWeights` (a lifecycle pass follows when
   events fired).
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
* **Joints** are rapier impulse joints whose frames are computed from the
  bodies' poses when the joint is (re)built; a missing body leaves the joint
  dormant, a broken one is removed from the entity.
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

## Editor ↔ AI control

The editor runs a JSON-RPC 2.0 server on `127.0.0.1` (port and per-session
token in `<project>/.ember/editor.json`). Every editor capability — scene
inspection and editing, script authoring/compilation, play mode with
deterministic stepping, simulated input, screenshots, export — is an RPC
method. `ember-editor --headless` runs the same core without a window.
See [rpc.md](rpc.md).
