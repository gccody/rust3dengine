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
| `ember-physics` | ember-core, rapier3d | Syncs ECS bodies/colliders/joints with rapier, events, layered queries, character controller, mesh colliders, render interpolation. |
| `ember-audio` | kira | Clips, voices, spatial tracks; silent fallback without a device. |
| `ember-renderer` | wgpu, gltf, image | PBR/IBL/CSM/SSAO/bloom/tonemap renderer. Knows nothing about the ECS. |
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
   despawned; a requested scene change (or a finished asynchronous load) is
   applied (see *Scenes and prefabs*).
5. Global transforms recomputed; audio listener and spatial voices follow
   their entities.
6. Input edge state is cleared.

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

## Scenes and prefabs

**Files.** Scenes (`*.scene.ron`) and prefabs (`*.prefab.ron`) are lists of
entity records (`ember_core::scene`). They are written compactly and
deterministically: every component without the fields equal to their
default (`ember_core::compact` captures the serde calls of a value and of
its `Default`, prunes equal fields and verifies by a RON round trip that the
result reads back identically, falling back to less pruning when a type
would not), one line per component, entities in id order, the leading
comment block kept. Documents carry a format version (up to 2; files are
written with the lowest version that represents them, so scenes without
newer features stay readable by older engines); older
versions go through migration functions (`SCENE_MIGRATIONS`,
`PREFAB_MIGRATIONS`), and fields the engine does not know are reported as
warnings (via `serde_ignored`) instead of being dropped silently. Files from
a newer engine load on a best-effort basis with a warning.

**Linked instances** (`ember_core::prefab`). A placed prefab keeps a
`PrefabInstance` component on its root: the prefab path, the entity used for
each prefab entity *key* (the prefab-local id, `"7/2"` for entities of a
prefab nested at entity 7), the overrides (per entity and component, a map
from a field path such as `material/base_color` to the value; objects are
only descended into when both sides have the same keys, so applying a patch
is exact), and the prefab entities the instance deleted. While editing, the
entities are the truth: `PrefabCache::sync_instance` recomputes the
overrides after every edit, `rebuild_instance` rebuilds the entities from
the prefab plus the overrides when a prefab changes (added and removed
prefab entities propagate, children the instance added are kept). Files
store an instance as its root record only; loading expands it
(`materialize_instances`). Prefabs nest the same way and are expanded
recursively with cycle detection and depth/size limits. References from a
prefab to entities outside it are cleared when a prefab is created,
migrated or instantiated (`OutsideRefs::Clear`); `World::duplicate` keeps
them (`OutsideRefs::Keep`).

**Editor.** `EditorCore` wraps every prefab operation (create, instantiate,
apply, revert, unpack, prefab edit mode) in one undo step; steps carry the
prefab files they wrote (`history::FileChange`), so undo restores the scene
and its prefabs together. Prefab files changed outside the editor update
their instances when assets are polled (and clear the undo history, whose
steps no longer match).

**Runtime scene switches** (`ember_runtime::scene_manager`) are two-phase.
*Prepare* (fallible, no side effects) parses the file, builds the world and
expands prefabs — on a worker thread for `scene.load_async`, which also
decodes the scene's textures, glTF models and sounds there. *Apply* runs
`on_destroy` once for every script that goes away, stops their sounds,
carries `Persistent` entities over with their ids, script instances and
voices (the incoming scene is renumbered above every id used so far, so
stale ids held by persistent scripts read as destroyed), swaps the world and
starts it. A failed prepare leaves the running scene untouched. Decoded
assets wait in `GameState::asset_uploads`; a host with a renderer drains
them within a per-frame byte budget (`SceneRenderer::upload_pending`)
before the switch. Additive scenes are instantiated into the running world
with fresh ids and tracked by handle.

**Asset caches and hot reload.** `SceneRenderer` remembers the modification
times of the files behind every cached model, texture and HDRI; about twice
a second while rendering it drops entries whose files changed (failed loads
included, so a fixed file is retried) and, when a different world is shown
(`World::generation` changed: another scene, play mode), frees the assets
the new world does not use. `Simulation::poll_asset_changes` reloads scripts,
sound clips, script-spawned models and prefabs; the player calls it twice a
second and the editor through `EditorCore::poll_asset_changes`. Sources
without modification times (packed games) never report changes.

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
