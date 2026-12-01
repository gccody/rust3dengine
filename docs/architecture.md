# Ember architecture

Ember is a Cargo workspace of small crates with strictly one-directional
dependencies. Lower layers never know about higher ones.

```
                ┌──────────────┐
                │ ember-editor │  egui editor, gizmos, JSON-RPC server, ember-ctl
                └──────┬───────┘
                       │
                ┌──────▼────────┐
                │ ember-runtime │  game loop, Spark bindings, scene renderer bridge,
                └┬───┬───┬───┬──┘  player binary, game export
                 │   │   │   │
   ┌─────────────┘   │   │   └──────────────┐
   │          ┌──────┘   └──────┐           │
┌──▼─────┐ ┌──▼──────────┐ ┌────▼────────┐ ┌▼───────────┐
│ spark  │ │ember-physics│ │ ember-audio │ │ember-render│
│(script)│ │  (rapier3d) │ │   (kira)    │ │  (wgpu)    │
└────────┘ └──────┬──────┘ └─────────────┘ └────────────┘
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
| `ember-renderer` | wgpu, gltf, image | PBR/IBL/CSM/SSAO/bloom/tonemap renderer. Knows nothing about the ECS. |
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
   despawned; a requested scene change is applied.
4b. Script messages (`send`/`broadcast`, queued since the last delivery) are
   delivered to `on_message` handlers in send order, within a per-frame
   budget (`ember_runtime::messages`); if any handler ran, a second lifecycle
   pass applies the spawns and destructions it caused.
5. Global transforms recomputed; audio listener and spatial voices follow
   their entities.
6. Input edge state is cleared.

The renderer is driven separately by whoever owns the window (player or
editor): `SceneRenderer` extracts draws, lights and debug lines from the
world and submits a `FrameDesc`.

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
