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
| `ember-core` | glam, hecs, serde, ron | Data model: ECS, components, scenes, input state and actions, save games, atomic file writes. No GPU/audio/physics. |
| `spark` (`spark-lang`) | glam | Spark compiler + VM. Engine-agnostic: the host registers bindings. |
| `ember-physics` | ember-core, rapier3d | Syncs ECS bodies/colliders with rapier, events, queries. |
| `ember-audio` | kira | Clips, voices, spatial tracks; silent fallback without a device. |
| `ember-renderer` | wgpu, gltf, image | PBR/IBL/CSM/SSAO/bloom/tonemap renderer. Knows nothing about the ECS. |
| `ember-runtime` | all of the above, winit, gilrs | `Simulation` (the game loop), Spark bindings, `SceneRenderer`, gamepads, `ember-player` (logs, crash reports, surface recovery), export. |
| `ember-editor` | ember-runtime, egui | `ember-editor` (GUI + headless) and `ember-ctl` (RPC client). |

## Data flow of one frame (`Simulation::frame`)

1. `Time::advance(real_dt)` (clamped; scaled and unscaled clocks).
2. Input actions are evaluated in the frame context
   (`ActionSet::update`).
3. Fixed steps (`FixedStepper`, default 60 Hz): global transforms →
   `Physics::sync_from_world` → `Physics::step` → `Physics::write_back` →
   input switches to its fixed context and actions are re-evaluated →
   collision events dispatched to `on_collision` / `on_collision_end` →
   `on_fixed_update(dt)` → fixed-step input edges are cleared.
4. `on_update(dt)` for every active script instance (stable entity-id order).
5. Lifecycle: instances are created (and `on_start` runs) for new `Script`
   components of active entities; entities destroyed via `world.destroy` run
   `on_destroy` and are despawned; a requested scene change is applied.
6. Global transforms recomputed; audio listener and spatial voices follow
   their entities.
7. Frame input edges, mouse motion and typed text are cleared.

The window host (player) runs around `Simulation::frame`: before it, it
polls gamepads and sets the logical `screen_size` and `scale_factor`; after
it, it applies rumble and window requests (`state.rumble_requests`,
`state.window`), mirrors the cursor state and presents.

## Input

`InputState` (ember-core) holds keyboard, mouse, gamepad (up to 8 pads with
stable ids) and typed-text state. Window and gamepad events from winit and
gilrs (`gamepad::GamepadBackend`, player only), simulated input from the RPC
server and test code all use the same API. Edges are recorded in two layers
consumed at different rates: the frame layer (cleared after `on_update`) and
the fixed-step layer (cleared after each fixed step), so every press is seen
by exactly one `on_update` and one `on_fixed_update`. While gameplay time is
stopped the fixed layer is discarded each frame instead of accumulating.
Input actions (`actions.rs`, loaded from `input.ron`) are evaluated on top of
`InputState` once per frame and once per fixed step, with the same edge
semantics. Focus loss and gamepad disconnects release everything held.

## Activation

The `Inactive` component switches an entity and its subtree off. Systems
honour it through `World::inactive_entities()` (cheap when nothing is
inactive) or `World::is_active`: rendering skips inactive meshes, lights and
cameras; physics removes their bodies and colliders and rebuilds them on
reactivation from the current transform and `Velocity`; scripts receive no
hooks and resume without a second `on_start`.

## Persistent data and shipping

* **Saves** (`save.rs`): typed key/value documents in named slots plus a
  preferences document, behind a `SaveBackend`: files in the per-user data
  directory (`userdata.rs`, keyed by the manifest's `identifier`/`name`) for
  the player, an in-memory store for tests and editor play mode. Files carry
  a version, length and checksum; older versions are migrated on load.
* **Atomic writes** (`fsutil.rs`): every file the engine saves — scenes,
  scripts and assets written by the editor, the project manifest, `.pak`
  bundles, saves, crash reports — is written to a temporary file in the same
  directory, `fsync`ed and renamed over the target.
* **Player hygiene**: no console window on Windows release builds; logs go
  to stderr and to a rotating `logs/player.log` (last 5 runs); a panic hook
  writes `crashes/crash-<time>-<pid>.txt` with the message, location,
  backtrace and versions; `surface_recovery::SurfaceRecovery` escalates from
  reconfiguring a lost swapchain to recreating the surface and finally the
  GPU device, and wgpu errors are logged instead of panicking.
* **HiDPI**: HUD coordinates, `ui.screen_size()` and the mouse position are
  logical pixels; the player scales HUD commands by the window's scale
  factor when rendering.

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
