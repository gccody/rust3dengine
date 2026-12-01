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
| `ember-physics` | ember-core, rapier3d | Syncs ECS bodies/colliders with rapier, events, queries. |
| `ember-audio` | kira | Clips, voices, spatial tracks; silent fallback without a device. |
| `ember-renderer` | wgpu, gltf, image | PBR/IBL/CSM/SSAO/bloom/tonemap renderer with GPU skinning and morph targets; glTF import (meshes, skins, raw animation keyframes). Knows nothing about the ECS. |
| `ember-animation` | glam | Engine-agnostic animation: validated clips and sampling, layered players with crossfades, override/additive pose blending, animation events, root motion, joint palettes, easing curves. Knows nothing about entities, files or GPUs. |
| `ember-runtime` | all of the above, winit | `Simulation` (the game loop), Spark bindings, `SceneRenderer`, `ember-player`, export. |
| `ember-editor` | ember-runtime, egui | `ember-editor` (GUI + headless) and `ember-ctl` (RPC client). |

## Data flow of one frame (`Simulation::frame`)

1. `Time::advance(real_dt)` (clamped, scaled).
2. Fixed steps (`FixedStepper`, default 60 Hz): global transforms →
   `Physics::sync_from_world` → `Physics::step` → `Physics::write_back` →
   collision events dispatched to `on_collision` / `on_collision_end` →
   `on_fixed_update(dt)`.
3. `on_update(dt)` for every script instance (stable entity-id order).
4. Lifecycle: instances are created (and `on_start` runs) for new `Script`
   components; entities destroyed via `world.destroy` run `on_destroy` and are
   despawned.
5. Animation (`animation::update`): every `Animator` advances by `dt` (entity-id
   order), crossed event markers call `on_animation_event(name)`, root motion
   moves the animator entity (unless manual) and the blended pose is written
   into the bound entities' `Transform`s and `MorphWeights`; then
   `on_late_update(dt)` runs for every script and a lifecycle pass settles
   entities spawned or destroyed by those hooks.
6. Global transforms recomputed; audio listener and spatial voices follow
   their entities.
7. Input edge state is cleared; a requested scene change is applied.

The renderer is driven separately by whoever owns the window (player or
editor): `SceneRenderer` extracts draws, lights and debug lines from the
world and submits a `FrameDesc`. For skinned meshes (`Skin` component) it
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
* Physics uses ordered maps for all body/collider bookkeeping; identical
  inputs produce bit-identical simulations (tested).
* Spark's `math.random` is a seeded xorshift owned by the VM.

## Editor ↔ AI control

The editor runs a JSON-RPC 2.0 server on `127.0.0.1` (port and per-session
token in `<project>/.ember/editor.json`). Every editor capability — scene
inspection and editing, script authoring/compilation, play mode with
deterministic stepping, simulated input, screenshots, export — is an RPC
method. `ember-editor --headless` runs the same core without a window.
See [rpc.md](rpc.md).
