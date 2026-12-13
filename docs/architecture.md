# Ember architecture

Ember is a Cargo workspace of small crates with strictly one-directional
dependencies. Lower layers never know about higher ones.

```
                ┌──────────────┐
                │ ember-editor │  egui editor, gizmos, JSON-RPC server, ember-ctl
                └──────┬───────┘
                       │
                ┌──────▼────────┐
                │ ember-runtime │  game loop, Spark bindings, animation,
                └┬───┬───┬───┬─┬┘  navigation and particle systems, scene
                 │   │   │   │ │   renderer bridge (LOD), player, export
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
| `ember-core` | glam, hecs, serde, ron | Data model: ECS, components, scenes, input state and actions, save games, atomic file writes. No GPU/audio/physics. |
| `spark` (`spark-lang`) | glam, cranelift (feature `jit`) | Spark compiler + VM. Engine-agnostic: the host registers bindings. Hot functions are compiled to machine code by a Cranelift JIT tier (`crates/spark/src/jit/`, see `docs/spark/jit.md`); the interpreter remains the reference and the fallback. |
| `ember-physics` | ember-core, rapier3d | Syncs ECS bodies/colliders/joints with rapier, events, layered queries, character controller, raycast vehicles, mesh colliders, render interpolation. |
| `ember-audio` | kira | Clip cache (decoded or streamed), mixer buses and effects, voices with priorities and stealing, 3D attenuation/cones/doppler; silent fallback without a device. See `audio.md`. |
| `ember-renderer` | wgpu, gltf, image | PBR/IBL renderer: directional, point and spot lights with cascaded and atlas shadows, fog, SSAO, MSAA/FXAA, bloom, eye adaptation, tonemapping and color grading with LUTs, depth of field, box-projected reflection probes, screen-space reflections, screen-space global illumination, baked irradiance volumes (L1 SH probe grids), rectangle and disc area lights, froxel volumetric fog, toon/rim/outline materials, debug views, GPU skinning and morph targets, custom material shaders (validated WGSL hooks), projected box decals, instanced soft and lit particle billboards and trail strips; glTF import (meshes, skins, raw animation keyframes). Knows nothing about the ECS. |
| `ember-animation` | glam | Engine-agnostic animation: validated clips and sampling, layered players with crossfades, override/additive pose blending, animation events, root motion, joint palettes, easing curves, retargeting between skeletons (`retarget.rs`: bone matching, world-space rotation transfer relative to the rest poses, hips motion scaled by leg length). Knows nothing about entities, files or GPUs. |
| `ember-navigation` | glam | Engine-agnostic navigation: tiled Recast-style navmesh baking, A* with funnel smoothing, partial paths, raycasts, area costs, off-mesh links, carving obstacles, ORCA crowds, validated binary format. Knows nothing about entities, files or physics. See `navigation.md`. |
| `ember-net` | renet, thiserror | Engine-agnostic online sessions: Ember's UDP handshake (cookie, game and version check, tokens), host/client peers with relaying, reliable and unreliable channels (renet), per-client rate and size limits, timeouts, a seeded bad-network conditioner and an in-process link for tests. Knows nothing about entities or scripts; the runtime's `net/` module replicates entities over it. See `multiplayer.md`. |
| `ember-runtime` | all of the above, winit, gilrs | `Simulation` (the game loop), Spark bindings, retained game UI (layout, drawing, interaction), particle simulation, online multiplayer (`net/`: replication, ownership, network messages and RPCs, Steam lobbies), `SceneRenderer` (with LOD selection), gamepads, `ember-player` (logs, crash reports, surface recovery), export. |
| `ember-editor` | ember-runtime, egui | `ember-editor` (GUI + headless) and `ember-ctl` (RPC client). |

**World units are metres**, Y is up and coordinates are right-handed (cameras
look down −Z). This is a fixed convention, not a project
setting: gravity (9.81), the character controller, audio attenuation and
doppler, the navmesh agent sizes, light intensities (inverse-square falloff)
and the depth of field's thin lens all assume it. A level authored at another
scale has to be scaled to metres (glTF files are metres by specification);
there is no unit factor.

## Data flow of one frame (`Simulation::frame`)

1. `Time::advance(real_dt)` (clamped; scaled and unscaled clocks); input
   actions are evaluated in the frame context (`ActionSet::update`), after
   the UI took what it consumed (1b).
1b. UI input (`ui::begin_frame`, before the actions): the pointer and keys
   are hit-tested against the layout drawn last frame; widgets update their
   components, input the UI consumed is hidden from `input.*` and from the
   actions (`UiSystem::unconsumed_input`), and `on_ui_*` hooks run (then a
   lifecycle pass).
2. Fixed steps (`FixedStepper`, default 60 Hz): input switches to its
   fixed-step context and actions are re-evaluated → `on_fixed_update(dt)` →
   navigation (`navigation::fixed_update`: links and carving obstacles
   updated, nav agents synced, crowd stepped, agents moved through their
   character controller, velocity or transform, `on_destination_reached()`)
   → global transforms → `Physics::sync_from_world` (pose/velocity edits, then
   queued forces and impulses) → `Physics::step` → `Physics::write_back` →
   physics diagnostics logged → collision events dispatched to
   `on_collision` / `on_collision_end`, impacts to `on_contact`, broken
   joints to `on_joint_break` → fixed-step input edges are cleared. Scripts
   run *before* the step they drive (as
   in Unity), so the write-back is the last word on every pose and kinematic
   bodies and characters moved in `on_fixed_update` are interpolated like
   dynamic ones.
3. Global transforms → `Physics::update_interpolation(fixed_alpha)` stores
   each body's render pose (`InterpolatedPose`) → `on_update(dt)` for every
   script instance (stable entity-id order) → the coroutine pass: suspended
   Spark coroutines that are due resume, entity id, script and start order
   (`scripts/coroutines.rs`; skipped for scripts without coroutines).
4. Lifecycle: instances are created (and `on_start` runs) for new `Script`
   components; entities destroyed via `world.destroy` run `on_destroy` and are
   despawned.
4b. Script messages (`send`/`broadcast`, queued since the last delivery) are
   delivered to `on_message` handlers in send order, within a per-frame
   budget (`ember_runtime::messages`); messages to inactive entities are
   dropped like every other hook; if any handler ran, a second lifecycle
   pass applies the spawns and destructions it caused.
5. Animation (`animation::update`): animators with an animation graph first
   evaluate it (`anim_graph.rs`: transitions, blend parameters), then every
   `Animator` advances by `dt` (entity-id order), crossed event markers call `on_animation_event(name)`, root motion
   moves the animator entity (unless manual) and the blended pose is written
   into the bound entities' `Transform`s and `MorphWeights`; the IK pass
   (`ik::update`: Foot IK, then Two Bone IK, then Look At IK, entity-id order,
   math in `ember_animation::ik`) adjusts those poses; sequence players
   (`sequencer::update`, entity-id order) then write their keyed transforms,
   properties, animation sections and camera cuts and call
   `on_sequence_event` / `on_sequence_finished`; then
   `on_late_update(dt)` runs for every script and a lifecycle pass settles
   entities spawned or destroyed by those hooks.
6. Global transforms recomputed; particle emitters advance
   (`particles::ParticleSystem::update`, entity-id order, active entities
   only; game time, or real time for `unscaled_time` emitters) so particles
   spawn where their emitters end the frame; audio listener and entity voices follow
   their entities, pausable buses pause when the time scale is 0 (or the
   host pauses), and the audio system advances by real time.
6b. UI output (`ui::end_frame`): the layout is recomputed from the final
   world and drawn into HUD commands around the frame's immediate-mode
   `ui.*` commands (`GameState::ui`).
7. Frame input edges, mouse motion and typed text are cleared; a requested
   scene change (or a finished asynchronous load) is applied (see *Scenes and
   prefabs*).

Entities that are not active in the hierarchy get none of these hooks and
their animators pause (see Activation below).

The frame is not a straight-line function but a queue of resumable steps
(`simulation::flow`): every step does a piece of engine work or dispatches
*one* script hook after queueing its continuation. That is what lets the
script debugger stop the game in the middle of a hook: a hook that reaches
a breakpoint returns paused (the Spark VM parks the call, see
`docs/spark/abi.md` §10), the queue stops, `Simulation::frame` does nothing
until the hook is resumed, and the remaining steps then run exactly as they
would have. Work done on behalf of the editor while paused (destroying an
entity, global initializers, hot-reload migration) runs to completion
without pausing; script reloads wait for the paused frame to finish.
Particles advance at the end of a frame, so they freeze while it is
paused, and `Simulation::absorb_paused_input` leaves a paused frame's
input alone (the rest of the frame still sees its keys and text).

The window host (player) runs around `Simulation::frame`: before it, it
polls gamepads and sets the logical `screen_size` and `scale_factor`; after
it, it applies rumble and window requests (`state.rumble_requests`,
`state.window`), mirrors the cursor state and presents.

Presenting is pipelined across three threads, like Bevy's pipelined
rendering. At the start of a frame the main thread extracts what the last
simulation step left (`SceneRenderer::extract_frame`: the draws, lights,
joint palettes and HUD, the only part that reads the world). Then, while it
runs the next simulation step, an `ember-render` thread prepares that
extraction (`SceneRenderer::prepare_extracted`: culling, batching, shadow
planning and uploads), acquires the swapchain image, records the passes
(`SceneRenderer::record`) and hands the command encoder and image to a
`submit::FrameSubmitter`, whose `ember-submit` thread finishes the encoder
(where wgpu validates and translates every pass), submits and presents it.
A frame therefore costs about extraction plus the longer of simulation and
render preparation, and shows the state one simulation step old. Queue
writes take effect before any later submission, so the renderer's per-frame
uploads must not run before the previous frame is submitted: the renderer
calls a queue gate (`Renderer::set_queue_gate`, `FrameSubmitter::gate`) right
before its first write, which blocks until then. Acquiring the next image and
changing the surface `settle` (wait until the frame is presented). New meshes
and textures need neither: nothing recorded uses them yet.

## Input

`InputState` (ember-core) holds keyboard, mouse, gamepad (up to 8 pads with
stable ids) and typed-text state. Window and gamepad events from winit and
gilrs (`gamepad::GamepadBackend`, player and editor play mode; devices that
are keyboards, mice or "System/Consumer Control" HID interfaces, or that have
no stick, d-pad or face buttons, are logged and ignored instead of becoming a
pad), simulated input from the RPC
server and test code all use the same API. Edges are recorded in two layers
consumed at different rates: the frame layer (cleared after `on_update`) and
the fixed-step layer (cleared after each fixed step), so every press is seen
by exactly one `on_update` and one `on_fixed_update`. While gameplay time is
stopped the fixed layer is discarded each frame instead of accumulating.
Input actions (`actions.rs`, loaded from `input.ron`) are evaluated on top of
`InputState` once per frame and once per fixed step, with the same edge
semantics. The merged actions read every device; local players
(`ActionSet::add_player`, joining by pressing a button) each get their own
instance of every action that reads only the devices they own, at the cost
of one more evaluation per player. Per-control press serials in
`InputState` let re-baselining tell a bounce after a binding or context
change from a press before it. Focus loss and gamepad disconnects release
everything held.

## Change tracking

Systems that mirror the world into another structure follow the world's
change log (`ember_core::changes`) instead of comparing every entity each
time. Every `World` method that hands out a component for writing (spawn,
despawn, `insert`, `remove`, `get_mut`, records, JSON edits, parent changes)
logs the entity; a reader keeps a `ChangeCursor` and
`World::changes_since(cursor)` returns the entities edited since
(`World::with_subtrees` adds their descendants, whose world transforms
follow them). `World::update_global_transforms` recomputes only those
subtrees, so a frame in which nothing moved costs nothing however large the
world is. Readers that switch to one full pass when much of the world
changed (the transform refresh past a quarter of the entities, the physics
sync past one logged edit per entity or four per body and collider,
whichever comes first) read through `World::changes_since_at_most(cursor, max)`,
which answers `Changes::All` as soon as more than `max` edits were logged,
without collecting and sorting them: a crowd of animated skeletons edits
most of the world every frame. A reader that writes into the world itself
skips its own writes with `World::changes_since_skipping(cursor, spans,
max)`, where each span runs from one `World::change_cursor` to a later one:
the physics leaves out its write-backs and render poses, so the awake bodies
it just wrote are not compared again at the next step, while any other edit
made in between is still seen. Each entry also records whether the edit was
*local*: it touched only components nothing below the entity depends on
(`World::is_local_component`: a vehicle's controls, velocities, lights,
sounds, particle emitters, animation state; a system marks its own
per-entity state local with `World::insert_local` / `World::get_mut_local`,
as the particle simulation does). `World::moves_since_skipping` leaves
those out: the transform refresh reads only the moves, and the physics sync
follows only the moves into subtrees and into its collider comparison, so
64 scripted cars setting their controls every tick do not make both revisit
the thousand entities below the cars. The transform refresh's full pass keeps its
layout (entities in depth-first order with their parent slots, so each
skeleton stays together) and buffers between frames and rebuilds the layout
only when an entity was spawned, despawned or re-parented. From 8192
entities it runs on rayon's thread pool: the entities above the first depth
with many subtrees first, then those subtrees (the characters) in parallel,
with bit-identical results (5000 animated foxes, 140,000 entities: 11.3 ms
down to 2.8 ms). Each slot's local transform is read as the walk reaches
it rather than gathered into a buffer first: the pass is memory bound, and
that buffer was written and read again for every entity (2.6 down to
2.0 ms). Each slot's id and parent link are only checked against the layout
after the world's hierarchy epoch moved (any edit that may change a parent
link, or raw ECS access, changes it); otherwise only the handle is checked
to be alive, which saves reading two components per entity, and the world
transforms wait to be stored in a buffer of 48-byte packed columns rather
than 64-byte `Affine3A`s (5000 foxes on a loaded machine: 2.23 down to
1.74 ms for the pass).

The log is bounded (a few entries per entity); a reader that falls behind,
a cleared world, or raw mutable access (`World::ecs_mut`) reads as
`Changes::All` and the reader compares everything, which is always correct.
Code that writes components through an `ecs()` query bypasses the log and
must call `World::mark_changed` (and must not write parent links or
animators that way). A parallel write of more than half the world
(`World::par_write`, a crowd's bones) turns every cursor stale instead of
logging 100,000 ids a frame. Systems that mirror one component type poll
`World::edit_epoch::<T>()` (kept for `Animator`): it changes whenever a `T`
may have been added, edited or removed, so the animation system compares
an animator's source path and events with its runtime's only after it
moved. Logging is pessimistic (a `get_mut` that
changes nothing still counts), so readers still compare, but only the
logged entities.

A second, smaller log holds only the *content* edits: spawns, despawns,
parent changes and edits of every component except the transforms
(`Transform`, `GlobalTransform`, `InterpolatedPose`) and the local ones
(`World::is_content_component`). `World::content_changes_since(cursor, max)`
returns those entities, and among them the ones whose edit reaches their
descendants (parent links, `Inactive`, `World::mark_changed`, records). A
crowd's bones turn every cursor of the main log stale but log nothing here,
so a reader that re-reads every transform anyway learns which entities
changed anything else: the renderer's kept draw list (below).

## Activation

The `Inactive` component switches an entity and its subtree off. Systems
honour it through `World::inactive_entities()` (it walks the world's
children index from the `Inactive` markers, so it costs the size of the
inactive subtrees, not of the world) or `World::is_active`: rendering skips inactive meshes, lights and
cameras; physics removes their bodies and colliders and rebuilds them on
reactivation from the current transform and `Velocity`; scripts receive no
hooks and resume without a second `on_start`.

## Persistent data and shipping

* **Saves** (`save.rs`): typed key/value documents in named slots plus a
  preferences document, behind a `SaveBackend`: files in the per-user data
  directory (`userdata.rs`, keyed by the manifest's `identifier`/`name`) for
  the player, an in-memory store for tests and editor play mode. Files carry
  a version, length and checksum; older versions are migrated on load. Slot
  names are case-insensitive; every commit keeps the previous version as a
  `.sav.bak` backup that a damaged slot falls back to; `SaveSystem`
  (`save/system.rs`) adds background commits on one writer thread (ordered,
  joined on exit), slot summaries (metadata, timestamp, schema version) for
  load screens, and the documented schema-version migration pattern.
  Values include lists and string-keyed maps (format version 3; documents
  without them are still written as version 2). Platform and cloud storage
  plug in as another `SaveBackend` (`Simulation::set_save_backend`);
  `MirroredSaveBackend` (`save/mirror.rs`) keeps a local primary
  authoritative and mirrors writes to a second store, reporting mirror
  failures as warnings instead of failed saves.
* **Atomic writes** (`fsutil.rs`): every file the engine saves — scenes,
  scripts and assets written by the editor, the project manifest, `.pak`
  bundles, saves, crash reports — is written to a temporary file in the same
  directory, `fsync`ed and renamed over the target.
* **Player hygiene**: no console window on Windows release builds; logs go
  to stderr and to a rotating `logs/player.log` (last 5 runs, 16 MiB per
  run, then errors only); a panic hook writes
  `crashes/crash-<time>-<pid>.txt` with the message, location, backtrace,
  versions and the GPU with its driver (`crash::set_gpu`), with build-machine, cargo-home, target-directory and
  home-directory paths scrubbed (`tools/build_dist.py` additionally builds
  distribution binaries with `--remap-path-prefix`); native crashes (a
  segfault in a driver, an abort, a stack overflow) leave
  `crashes/crash-<time>-<pid>.dmp`, a standard minidump, plus the same
  text report, written by an out-of-process monitor (`crash::monitor`: the
  player re-executed with `--ember-crash-monitor`, connected over a socket
  in a private directory, exits with the game; ~4 ms at start-up, idle
  otherwise) after the in-process handler (`crash/signal.rs`, the only
  `unsafe` there) hands it the crash; the editor does the same in
  `<config dir>/crashes`. Open dumps with `minidump-stackwalk`
  (rust-minidump), Breakpad/Crashpad tools, WinDbg or Visual Studio;
  symbols come from the shipped binary's symbol table (`dump_syms`), or on
  Windows from the build's PDB (`minidump-stackwalk --use-local-debuginfo`).
  Tested on Linux, macOS and Windows (where `abort` is a fail-fast that no
  handler sees, so aborts leave no minidump);
  `surface_recovery::SurfaceRecovery` escalates on wall-clock time with
  exponential backoff from reconfiguring a lost swapchain to recreating the
  surface and the GPU device (retried while the window stays open) and gives
  up only after 20 s spent actually retrying (gaps such as sleep or a
  minimized window do not count) and enough recovery steps; device losses
  are limited per 10 minutes; wgpu errors are logged
  instead of panicking. Frames are paced (`frame_pacing`: the game's frame
  cap, a background rate while unfocused, 10 fps while minimized, occluded
  or after several acquires in a row without a frame) by
  sleeping until the next deadline, and the input method (IME) is enabled
  only while text is typed (`text_input`). Exporting writes a missing
  save `identifier` into the manifest so renaming the game keeps saves.
* **HiDPI**: HUD coordinates, `ui.screen_size()` and the mouse position are
  logical pixels; the player scales HUD commands by the window's scale
  factor when rendering.

The renderer is driven separately by whoever owns the window (player or
editor): `SceneRenderer` extracts draws, lights and debug lines from the
world (resolving `.material.ron` material assets, which it hot-reloads) and
submits a `FrameDesc`. Transforms are taken from
`ember_core::physics::render_transform`, which applies a body's
interpolated pose to it and its descendants as long as the body's global
transform still equals the simulated one — so teleports and script edits
show immediately and are never interpolated, and scripts keep reading the
real simulated `Transform`.

Extraction is retained where it can be: each static mesh renderer's resolved
draws (meshes and complete material parameters, the expensive part: material
layering, asset and texture lookups) are cached per entity and reused while
the component compares equal and no asset cache entry was dropped or
replaced since (`draw_epoch`, bumped by hot reload, eviction and cache
clears; a different world clears the cache). Only the transform is filled in
each frame. Entities with a `Lod`, `Skin` or `MorphWeights` component, or
with a custom shader, resolve every frame. Interpolated transforms are looked
up only for entities that have a pose on themselves or an ancestor.

The draw list itself is kept between frames too (`RetainedDraws`). The next
extraction of the same view reads the change log through
`World::changes_since_for_globals` (whose cursor never passes the last
`World::update_global_transforms`, so an edit drawn before its world
transform was recomputed is read again once it is) and extracts again only
the edited entities with their subtrees, plus the volatile ones (levels of
detail, deformed meshes, custom shaders), rewriting their draws in place.
Layout changes are spliced in place as well: an entity that stops being
drawn (despawned, hidden, deactivated) leaves a hole (its draws become draws
of `MeshHandle::NONE`, which the renderer skips, and the range goes on a free
list by length), and one that starts being drawn, or now draws a different
number of primitives, takes a free range of exactly its size or is appended.
Entities spawned and despawned every frame reuse the same slots. Draws keep
their slots, so the list is no longer in entity order (draws with equal sort
keys, e.g. coplanar overlapping faces, may resolve in a different order than
after a full extraction). A different world, a dropped asset, edits of more
than half the world's entities (counted against the whole world: an animated
skeleton's bones are edits too, and the TPS demo's few hundred a frame made
every one of its frames a full extraction until 2026-12-09), or holes making
up more than a quarter of the list extract everything as before (which packs
the list). When the change log cannot tell (a crowd's bones turned it stale,
or a moved root edits more than half the world), the list is still kept if
the content log can: the entities it lists (with the subtrees of those whose
edit reaches them) and the volatile ones are extracted again, and every other
kept entity only takes its new world matrix, read through the ECS handle kept
with it, with no draw cache lookup or `MeshRenderer` comparison (5000 foxes:
1.30 ms of finding, checking and copying the draws down to 0.26 ms; a
frame that moves all of 20,000 boxes extracts in 0.82 ms instead of
4.05 ms). Deformed draws keep their palette and weight reservations too: their slices stay where
they were, each skin only takes its mesh's new matrix and the kept morph
weights are read again in place, so the serial reservation (~60 ns an entity)
is gone; entities extracted again reserve behind the kept slices and release
theirs, and once released slices make up a quarter of them, or a volatile
entity (a skinned level of detail) reserves, the next extraction makes them
all again in order. The frame tells the renderer which draws differ from
the previous list (`FrameDesc::draw_changes`, an `ember_renderer::DrawChanges`):
it keeps each unchanged draw's packed data, bounds, sort keys and its part of
the GPU draw buffer, and for a still camera over an idle scene also the culled
lists and batches; when a few draws changed under a still camera, it patches
those lists and the sun cascades' caster lists with only the changed draws.
20,000 resting boxes (`projects/physics_tests`, broadphase test) cost 8.8 ms
a frame before and 0.96 ms after (now GPU-bound); a frame that spawns,
despawns, hides or deactivates one of them costs 0.18–0.28 ms of CPU instead
of 10.5 ms (`layout_change_cost` in
`crates/ember-runtime/tests/render_reuse.rs`).

## Physics details

* **Edit detection.** After each write-back the physics snapshots the exact
  local pose (and parent frame) it stored; any difference at the next sync
  is an edit by a script or the editor (kinematic bodies move there, others
  teleport). There is no tolerance, so arbitrarily slow scripted motion is
  exact, and untouched bodies are never re-teleported. The sync only
  compares the entities edited since the last one (and the subtrees of
  those that moved: an edit of local components only, such as a vehicle's
  controls, concerns the body itself, and a vehicle's wheels are only
  re-read when something below it moved, was retuned, added or removed),
  read from the world's change log (see "Change tracking"), leaving out its
  own write-backs and render poses (a fixed body below a written one is
  logged again, since its world pose followed), so neither 20,000 resting
  bodies nor 3200 awake ones cost a millisecond of sync per step; when the
  log cannot
  tell (first sync, raw ECS access) everything is compared, with the same
  result.
* **Sleeping bodies are free.** `Physics::step` reads back only the bodies
  rapier keeps awake, the ones the sync moved and the ones that moved in the
  last step; `write_back` writes only those (and child bodies below a
  written one), with two parallel passes over the ECS (`World::par_write`)
  when hundreds of root bodies are awake, and refreshes the world
  transforms once, after the bodies and the vehicles' wheels (through a
  `ComponentWriter` with cached handles) are written: a child body is
  converted against its parent's world transform computed from the current
  local transforms; `update_interpolation` gives render poses only to bodies
  that moved (a resting body is drawn where it is). When most bodies are
  awake one walk over all of them replaces the sorted lists. Together with
  the change-log sync, a step with 20,000 sleeping bodies costs about
  0.03 ms, barely more than rapier's own step.
* **Parallel steps.** rapier is built with its `parallel` feature: the
  narrow phase and the solver run on rayon's thread pool. Results are
  bit-identical to a serial step for any number of threads
  (`tests/parallel.rs`), so simulations stay deterministic. Heavy contact
  scenes benefit most: 500 overlapping cylinders went from 5.6 s to 1.2 s
  for the first step on 20 threads. Small steps go the other way: rapier
  synchronises its workers several times per step, and with a few dozen
  bodies waiting for twenty hardware threads (ten cores) costs more than
  the work.
  A step with at most 256 awake bodies (counting the bodies the sync just
  created, moved or woke, so a pile spawned at once uses the full pool)
  therefore runs on a dedicated
  4-thread pool (`small_step_pool`, one step at a time; others use their
  own pool), together with the vehicles' update, whose wheel casts run in
  parallel there (`vehicle_model::cast` only reads the scene; the impulses
  follow in entity order, so results are bit-identical). Truck Town's 64-car
  traffic: vehicles 0.28 → 0.13 ms, rapier 0.25 → 0.19 ms, worst step
  2.7 → 0.7 ms. A vehicle casts its wheels together (`vehicle_model::cast_rays`):
  one scene query for the box around its rays and, for each triangle mesh
  below it, one walk of the mesh's tree collecting the few triangles there,
  which every ray is then tested against with parry's own ray–triangle test
  (rays over a finely tessellated mesh walk its tree one by one). A ray into
  the town's meshes cost about 1 µs, mostly walking each mesh's tree; the
  traffic's vehicle update fell from 0.13 to 0.08 ms.
* **Patched rapier.** Ember builds rapier from `third_party/rapier3d`
  (`[patch.crates-io]` in the root `Cargo.toml`). The patches remove the
  serial parts of a pile-up step: contacts beyond the persistent graph's
  colours are coloured into extra parallel solver stages, large batches of
  new pairs skip the per-pair adjacency walk, the contact workers keep
  their own begin/end-touch lists, and many separate islands are solved
  island by island instead of colour by colour (bit-identical results).
  Bodies spawned into each other are moved apart by Jolt-style position
  iterations (two per step, only in steps where a contact is deeper than
  2 cm, so resting contacts are simulated exactly as before) instead of
  being pushed apart at the velocity solver's 3 m/s cap.
  `third_party/README.md` lists them and explains how to update rapier.
* **Collision layers.** `Collider::layers`/`mask` become rapier interaction
  groups (contacts and sensors); names live in the project manifest
  (`simulation.collision_layers`). Queries take a mask that selects
  colliders by layer.
* **Mesh colliders.** `ember-physics` cannot depend on the renderer, so it
  asks a `MeshProvider` for triangle data; the runtime implements it with the
  CPU glTF importer (`physics_meshes.rs`), by node or by glTF mesh index
  (`MeshColliderShape::GltfMesh`, what `OMI_physics_shape` refers to).
  Inline shapes (`ConvexPoints`, `TriangleList`: geometry stored in the
  scene, e.g. from Godot's convex and concave shapes) need no provider; they
  are keyed by content, so prefab instances loaded as separate copies share
  one shape. Built shapes are cached by (geometry, kind, scale bucket) and
  shared by every collider using them. Invalid data never panics: the
  collider is left out and a diagnostic is logged once
  (`MeshColliderShape::validate` checks inline data up front; the inspector
  shows its error).
* **glTF physics.** The renderer's importer reads `OMI_physics_body` and
  `OMI_physics_shape` into plain data (`ember_renderer::gltf_physics`);
  `instantiate_model` turns it into rigid bodies, colliders and triggers
  (`ember_runtime::model_physics`), so a model exported with collision is
  placed with it.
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

Animation graphs (`.animgraph.ron`, `ember_core::anim_graph`) are data the
runtime compiles once per graph and model (`ember_runtime::anim_graph`:
names become clip, state and parameter indices) and evaluates per animator in
front of its player, so the player stays unaware of state machines. The
editor's graph panel (`gui/anim_graph_ui.rs`, geometry in
`gui/anim_graph_view.rs`) edits the file through `EditorCore::write_anim_graph`
(one undo step per interaction; a running game reloads it). See
[animation.md](animation.md).

Sequences (`.sequence`, `ember_core::sequence`, [sequencer.md](sequencer.md)) are
plain data with pure sampling (`sequence::eval`), shared by three consumers so that what
the timeline shows is what the game plays and what a movie records: the runtime
(`ember_runtime::sequencer`: one `PlayerState` per Sequence Player in
`GameState::sequencer`, files cached per path and reloaded when they change, camera cuts
through one runtime "Sequence Camera"), movie mode (`movie::record_scene` with a
sequence: the recording ends with it), and the editor. The editor's timeline
(`gui/sequence_ui.rs`, geometry and pure edits in `gui/sequence_view.rs`) edits a
`SequenceDoc` copy and writes it through `EditorCore::write_sequence` (one file-change
undo step per interaction). Its viewport preview (`core/sequence.rs`, `SequencePreview`)
poses a private copy of the edit world, kept in step through the world's change
tracking and resampled only when the playhead, the sequence or the scene changes; the
viewport renders that copy while the timeline is open, so scrubbing never dirties the
scene and the inspector keeps editing the real values. File → Render Sequence…
(`gui/sequence_render.rs`) runs `record_scene` on a worker thread with its own GPU device
and a snapshot of the scene.

Crowds animate in parallel: with 64 or more playing animators, advancing the
players, finding crossed event markers and sampling the poses runs on rayon's
thread pool (each animator needs only its own state and its shared clip
library), and each animator lists the bones its pose moves (only when the
set of animated nodes changed); events and root motion follow sequentially
in entity-id order, for the animators that have any. Pose slots are 48
bytes (`NodeSlot`: values and a bit per animated property, morph weights
kept apart), half their former size: a crowd's poses are written by sampling
and read back by the pose writes. The pose evaluation's
working storage (`ember_animation::PoseScratch`: per-node weighted sums and
sampling buffers) is shared by the animators of a work item rather than
kept by each, so a crowd's per-character memory is its pose alone (5000
foxes' sums did not fit in the processor's caches), and channels keyed at
the same times share one keyframe search (`Clip::keys_at`) and are sampled
into their own types rather than through a width-generic buffer. A crowd's poses are then
written on the thread pool too, through `World::par_write`: hecs hands out
many components mutably only through a query, so the query's batches run in
parallel and each bone finds its slot in a table from ECS index to target
(built from the bone list, kept while the list stays the same, every write
checked against the entity's handle and id; the list itself is kept while
the same animators step and none of their bones changed; a bone without a `Transform` or
bound twice sends that frame down the sequential path). Each bone is written
by exactly one call, so results are bit-identical to a serial update (unit
tests compare both paths). A few animators write through one
`World::writer::<Transform>()` per frame instead, keeping their bones' ECS
handles (`HandleCache`) between frames, so a bone costs one checked write
rather than an id lookup plus a component lookup. The renderer poses skins the same
way: extraction reserves each skinned draw's slice of the joint palette
buffer, then from 64 skinned draws the palettes (the renderer's 3×4
`JointMatrix` rows of `ember_animation::joint_palette_into`'s products) are
filled on the thread pool, each
from its own joints' world transforms, read through one shared view and the
joints' ECS handles, which each skinned entity keeps between frames (checked
against the joint's id, looked up again when stale). Skinned meshes' resolved draws are
cached like static ones (only the palette slice is reserved again each
frame, in a buffer that keeps its length so reserving writes nothing), and
large scenes validate the draw cache on the thread pool. When every drawn
entity hits the cache in a full extraction, the draws are copied from it on
the thread pool once their places are reserved; a crowd that only moved
keeps its draws and reservations instead (see the kept draw list above).
Reading the joints from the transform pass's packed depth-first array
instead of the ECS was measured and dropped: 2.6% faster with 5000 foxes,
13% slower with 1000. The per-frame animation update
allocates at most three times once warmed up, whatever the crowd size (each
animator keeps its pose buffer, prepared event markers, bindings and their
handles; the view that reads the animators, then the pose writer or, for a
crowd, the list of stepping animators and the batches of the parallel write,
allocate per frame; a counting-allocator test enforces it). Scheduling the
animators walks the animator query, sorted by id with each ECS handle, and
the runtimes' id-ordered map side by side, so a frame costs no id lookups;
only animators without a matching runtime take the slow path that loads one.
Known limits:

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

## Particles and level of detail

Particles are simulated on the CPU in `ember-runtime/src/particles.rs` and
only drawn by the renderer, which receives plain `ParticleInstance` slices
(no ECS knowledge). The `particle_emitter` component is authored data; each
emitter's live particles, random generator and cycle clock live in a
runtime-only `ParticleState` ECS component that the scene format does not
know, so saves never capture particles, play mode starts clean from the
scene snapshot, and the `SceneRenderer` finds them during extraction without
any extra plumbing. Randomness is a seeded xorshift per emitter (the seed
defaults to the entity id), and emitters advance in entity-id order, so runs
are reproducible for the same sequence of frame times (fixed stepping such as
`play.step` or the editor's preview step; real-time frames vary). Each
emitter's pool grows on demand up to `max_particles` and keeps its capacity,
so the steady-state update and extraction do not allocate (a
counting-allocator test enforces it), and the work of one update is bounded
whatever the settings or the step (births older than the longest lifetime are
skipped, at most `max_particles` spawns are attempted per step). The editor
owns a second, preview `ParticleSystem` that plays every emitter in the
edited world (except sub-emitter targets).

Simulating on the CPU is a deliberate choice, not a stopgap: gameplay starts,
stops, bursts and counts particles from scripts, tests replay effects exactly
under fixed stepping, headless runs and servers need no GPU, and collisions
query the same rapier world the game uses (`particle_collisions.rs`: each
step tests the segment a particle travelled against world planes and, in the
game loop, one ray cast per particle, bounded per emitter and step and taken
round robin). A GPU tier would give up all three for effects far larger than
Ember's games use. Sub-emitter events (births, deaths, impacts) are recorded
per emitter in world space, bounded, and applied after every emitter
stepped, in ascending entity id, so the result does not depend on which
emitter a target is; what they spawn fires a frame later, so chains cannot
loop within a frame.

Trails and mesh particles reuse the same state. Trail history is a ring pool
inside `ParticleState` (`particle_trails.rs`), recorded after the particles
move and handed to the renderer as plain point strips; mesh particles
(`particle_meshes.rs`) become one `InstanceBatch` per emitter over a flat
`MeshInstance` buffer. The renderer resolves the batch's mesh, material and
pipeline once and writes each instance's draw data in one tight loop behind
the ordinary draws (`renderer/instances.rs`); the batch is culled, sorted and
shadow-cast as one item, so it is one instanced call per pass with the same
lighting, shadows and fog as any mesh. Per-particle draws cost 0.37 ms of CPU
per thousand (`mesh_particle_cpu_cost` in `tests/lod_particles.rs`, release,
10 000 particles: 3.73 ms); batches cost 0.10 ms (1.07 ms), so at most
`MAX_MESH_PARTICLES` (50 000) per emitter are drawn and the inspector warns
above `RECOMMENDED_MESH_PARTICLES` (10 000).

Level of detail is selected in `SceneRenderer::extract` from the view's
camera (`ember-runtime/src/lod.rs` measures screen size; `ember_core::Lod::select`
decides with hysteresis remembered per entity and view), so the renderer only
ever sees the chosen mesh. The editor's level preview is a transient override
handed to `SceneRenderer::set_lod_overrides`, never component data. glTF models
with `<name>_LOD<n>` siblings become one entity with a `lod` component at
import. Status of the parity checklist items "particles/VFX" and
"LOD": done (see `renderer.md` for the component fields and limitations).

The editor's local view (Shift+H) is the same kind of transient view state:
`SceneRenderer::set_isolation` limits what live frames draw (meshes, decals,
particles, trails) to a set of entities; the lights, sky and exposure stay,
so an isolated prop is seen under the scene's lighting (objects left out
neither draw nor cast shadows). `EditorCore` (`core/local_view.rs`) owns the set,
the camera to return to and its end conditions; nothing reaches the scene.

## Reflection probes, post-process volumes, stylised shading

The data lives in `ember_core::render_features` (pure, GPU-free math: volume
influence, grading blends, presets, `.grading.ron` profiles) and the mapping
in `ember-runtime/src/render_effects.rs`. Probe captures are GPU resources, so
they belong to each `SceneRenderer` (`ProbeCache`: one capture per probe
entity, made when the probe first appears, moves or changes resolution, or
when a bake is requested), not to the world or the editor model: the editor
only counts bake requests (`EditorCore::probe_bake_generation`) and every
renderer that sees the count change recaptures, so the viewport and the
screenshot renderer stay consistent without sharing GPU state. Captures run
entirely on the GPU, one per live frame at most (screenshots take everything
due, so they are never stale). A probe's `ProbeUpdate` mode adds time-sliced
refreshes (`Renderer::refresh_reflection_probe`): `OnChange` probes read the
world's change log (see *Change tracking*) and refresh when a mesh or local
light inside their box was edited, a directional light changed or an entity
was despawned; `Realtime` probes refresh all the time. Each renders its
`faces_per_frame` and all dynamic probes of a view share the scene's
`ReflectionProbeSettings::face_budget` (six by default) faces per live frame,
in turn; `max_per_frame` sets how many probes a frame shades (four by default). Post-process volumes cost nothing on the GPU:
before a frame, the volumes around the camera are blended over the scene
grading on the CPU (each only in the fields it overrides) and handed to the
renderer as the camera's grading. Stylised shading and depth of field are
plain fields of `Material` and `Camera` that map onto renderer types.

## Custom shaders and decals

Custom material shaders are user code running on the GPU, so the trust boundary
is the renderer: `ember_renderer::custom_shader` pre-scans the tokens (bounded
operator chains and nesting, no built-in names), validates a snippet in
isolation (naga on a 64 MiB worker thread, no bindings, loops bounded by an
inserted iteration counter, size limits)
before composing it into the mesh shader, and GPU objects are created inside
wgpu error scopes (pipelines on worker threads, so a slow driver compile never
stalls a frame; a material is hidden until its pipelines exist rather than drawn
with the built-in shading). The core
only stores the reference and parameter values (`ember_core::material_shader`,
fields of `Material`); the runtime owns compilation, caching and hot reload per
`SceneRenderer` (`material_shaders.rs`) and the Spark bindings
(`bindings_shaders.rs`); the editor adds the inspector section
(`gui/shader_ui.rs`) and the `shader.*` RPC methods (`core/shaders.rs`).
Decals follow the same split: `ember_core::decal` (component and sanitising),
`ember-runtime/src/decals.rs` (extraction), `ember-renderer/src/renderer/decals.rs`
(screen-space decal pass) and `gui/inspector_decal.rs`. See
[custom-shaders.md](custom-shaders.md) and `renderer.md`.

Material graphs (`.matgraph`, [materials.md](materials.md)) sit on top of that
mechanism rather than beside it: `ember_core::material_graph` holds the node model,
the catalog and a compiler that type-checks the graph (promotion rules, errors tied
to a node and pin) and emits ordinary custom-shader WGSL, deterministically. A
material whose `shader` names a graph goes through the same sandbox, cache and hot
reload as a `.wgsl` file (`material_shaders.rs` compiles the graph first and maps
WGSL errors back to nodes), so the graph can never do what hand-written code could
not. The editor adds the node editor (`gui/material_graph_ui.rs`, geometry in
`gui/material_graph_view.rs`), previews (`asset_preview.rs`) and the `matgraph.*`
RPC methods (`core/material_graph.rs`, `rpc/material_graph.rs`).

## Baked and volumetric lighting

The components (`IrradianceVolume`, `AreaLight`) and the scene's
`environment.volumetric_fog` / `environment.ssr` live in
`ember_core::lighting`; `ember-runtime/src/render_lighting.rs` maps them onto
the renderer. An irradiance volume's light is a file (`.irradiance`, next to
the scene: `scenes/<scene>.<entity id>.irradiance`) referenced by the
component's `data`, so a bake is an asset write plus one undoable component
edit, and a shipped game only loads the file. Each `SceneRenderer` keeps its
own uploads (`LightingCache`), like reflection probe captures.

A volume whose `update` is `OnLightChange` or `Realtime` (dynamic GI) gets an
upload of its own, never shared, because the renderer rewrites its probes:
`LightingCache::relight` hands `Renderer::relight_irradiance_volumes` a budget
of surface captures and probes per frame (the scene's `environment.dynamic_gi`),
and the renderer captures what each probe sees once (a bake's capture, stored
as materials instead of light), then relights every probe from those surfaces
in one compute dispatch per frame and blends the finished result in. Lights
change far more often than geometry, and shading a cached texel costs
nanoseconds where rendering a probe's six views costs milliseconds of CPU. The trigger lives in the runtime, which sees the extracted lights:
it compares each frame's lights that reach the box, and the sky, with what
the running relight started from. The renderer only knows requests, so a
tool can drive relights its own way.

A bake needs a GPU, which the editor model does not own, so it is split in
two: `EditorCore` holds the queue and its state (`core::lighting::LightBake`:
queued, running with progress, finished, failed, cancelled; reachable over
RPC as `lighting.bake` / `lighting.bake_status` / `lighting.cancel_bake`),
and whichever host owns a renderer drives it with
`lighting_bake::drive(ctx, renderer, core, budget)` once per frame: the GUI
viewport with 8 ms per frame, the headless loop with 50 ms per step (a
headless editor without a GPU fails queued bakes with a message). A step
renders as many cube faces as the measured cost says fit in the budget (at
least one, so a probe may span frames) and never waits for the GPU; the
editor stays interactive and RPC requests are answered between steps.
Loading another scene or starting play mode cancels the bake (the game runs
on a copy of the scene, which must not receive it), deleting or deactivating
the volume fails it, and play mode refuses to start one. A finished bake is
always written to the volume's own file next to the scene
(`<scene>.<entity>.irradiance`), never to the `data` path it carries (a
duplicate, prefab instance or "Save As" copy carries its original's), and
the write is one undo step with the file's previous bytes, so undoing a
re-bake restores the previous light. A dynamic volume's bake also writes what
every probe sees (`<scene>.<entity>.surfaces`, tens of megabytes) so the game
relights it at once instead of capturing every probe first; that file stays
out of the undo history and records the fingerprint of the `.irradiance` file
it belongs to, so the runtime ignores it after an undo.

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

## Game UI

Retained UI is data: `ember_core::ui` components on ordinary entities, so
scenes, prefabs (widget references are remapped like `Parent`), undo and RPC
reflection need nothing special. `ember_runtime::ui` does the rest, in
modules that can be tested without a GPU:

* `layout` — a pure function from (world, screen size, DPI scale, camera) to
  a `ComputedLayout`: canvas scale modes, anchors/pivots, `UiLayout`
  min/preferred/flexible distribution (widths, then heights for those
  widths), content fitting, rotation/scale transforms, clip rects, group
  state, world-space projection, hit testing. Widget-driven values (slider
  fill/handle anchors, toggle graphics, scroll offsets, text-field text) are
  applied virtually, never written back.
* `text` — fonts from project assets (validated with `ab_glyph` before egui
  sees them), rich-text parsing and the egui `LayoutJob` shared by
  measurement and drawing, so measured wrap points and ellipses are exactly
  the drawn ones; `TextMeasurer` caches measurements per style.
* `image` — bounded PNG/JPEG decoding and element geometry (9-slice, fills,
  UV rects, rounded rects).
* `interact` / `nav` / `text_edit` — the pointer state machine (hover,
  press, drag, scroll, capture), geometric keyboard navigation with explicit
  overrides, and char-indexed single-line editing.
* `draw` — layout to `hud::UiCommand`s: textured meshes (batched by texture
  and clip) and text boxes, with widget transition states, carets and scroll
  bars.

`hud::HudRenderer` draws every command through egui's tessellator and wgpu
renderer, registering fonts and uploading images on demand, so the player,
the editor viewport and headless screenshots all show the same UI without
knowing about UI entities. The editor reuses the same layout for its `ui.*`
RPC methods (rects, hits, anchor presets) for any view size. See
[ui.md](ui.md).
## Scenes and prefabs

**Files.** Scenes (`*.scene.ron`) and prefabs (`*.prefab.ron`) are lists of
entity records (`ember_core::scene`). They are written compactly and
deterministically: every component without the fields equal to their
default (`ember_core::compact` captures the serde calls of a value and of
its `Default`, prunes equal fields and verifies by a RON round trip that the
result reads back identically, falling back to less pruning when a type
would not), one line per component (a linked prefab instance too long for
120 columns instead puts each field, entity override and overridden field
path on its own line, keys sorted, so one changed override is one changed
line), floats in their shortest exact form (`0.6`; override values of
`f32` fields are narrowed to it, script `Float` fields typed in the
inspector are stored as typed), entities in id order, the leading
comment block kept. Older files, with instances on one line and long
floats, load unchanged. Documents carry a format version (up to 2; files are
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
is exact, except script fields, which are merged per field so an instance
adding one never hides later prefab changes to the others; arrays of objects
of equal length are compared per element, vectors and colors whole), the
prefab entities the instance deleted, and the editor-only `children_locked`
flag (Godot's Editable Children turned off: the Hierarchy lists no parts and
`viewport::pick_target` answers the root for any of them; never an override). While editing, the entities are the
truth: `PrefabCache::sync_instance` recomputes the overrides after an edit
(the editor syncs only the instances the edit touched; before that,
`EditorCore::align_instance_scripts` gives script fields set back to the
prefab's value, the script's default included, the prefab's form, so they
stop being overrides), `rebuild_instance`
rebuilds the entities from the prefab plus the overrides when a prefab
changes (added and removed prefab entities propagate, children the instance
added are kept). Overrides are always computed against the expansion the
instance was built from (`PrefabInstance::built`, not saved), so a prefab
file that is briefly missing, half-written or broken never turns into
overrides. The root's translation and rotation are the instance's
*placement*: never overrides, never applied to the prefab, kept by revert
(its scale is an ordinary override). Members keep the parent the prefab
gives them: the editor refuses to move them, and a member moved by a raw
world edit is detached (counted as removed, kept as a plain entity). Files
store an instance as its root record (placement and `PrefabInstance`) only;
loading expands it (`materialize_instances`, linear in the number of
instances, at most `MAX_DOCUMENT_EXPANSION` entities per document; scene
files are limited to `MAX_SCENE_BYTES`). An instance whose prefab cannot be
loaded when the document is saved is written in full as a placeholder
(`PrefabCache::document_records`) and relinks when the prefab returns (or
via `PrefabCache::relink` / `prefab.relink` after a move). Prefabs nest the
same way and are expanded recursively with cycle detection and depth/size
limits. References from a prefab to entities outside it are cleared when a
prefab is created, migrated or instantiated (`OutsideRefs::Clear`);
`World::duplicate` keeps them (`OutsideRefs::Keep`). Entity references held
by override values are remapped together with the entities whenever a world
is renumbered, instantiated or duplicated.

**Editor.** `EditorCore` wraps every prefab operation (create, instantiate,
apply, revert, unpack, prefab edit mode) in one undo step; steps carry the
prefab files they wrote (`history::FileWrite`), so undo restores the scene
and its prefabs together. File writes in the history are compare-and-swap:
undo and redo write a file only while it still holds what the step left
there, so a file changed since is never replaced. An asset rename is
recorded as a move, not as snapshots: undo moves the file or folder back as
it is now and rewrites the references on their current contents, so edits
made after the rename survive (and the editor follows the move: undoing the
rename of the open scene puts its path back). The move is made before the
step is applied, so a move that fails leaves the history and the scene
untouched; the scene waiting behind an open prefab follows renames in
memory and in its file. A step can also carry the document's name, leading
comments and prefab root (`history::DocState`), which is how undoing a
reload restores all of the editor's version. The history keeps a save
point that drives the dirty flag, and steps that do not change the saved
document (file moves, prefab reloads) leave it alone. Saving refuses with a
conflict when the document's file changed on disk (by content hash, read
afresh on every save; polling hashes only when the file's time or size
moved), and so does a Save As onto an existing file or a script save over
a file changed since the buffer was loaded (`save_script_buffer`);
`EditorCore::reload_from_disk` takes the file's version as an undoable
step; after undoing it the core remembers that saving replaces the file's
version (`save_overwrites_reload`) until the document is saved, reloaded
or the reload redone, and the GUI says so in a banner. Deleting an asset
is a move into `.ember/trash/<n>/` recorded like a rename that rewrites no
references (`core::trash`, `history::Change::file_trash`), so undo puts the
file back and references work again; entries older than a week are purged
when the project opens. The trash never follows links: `.ember` and
`.ember/trash` must be real folders inside the project (a link is refused
with a message), and only real numbered folders are purged. Replace in
files (`core::replace`) uses the find matcher, checks every file first
(each against the content hash its preview was made from, so a file changed
since is refused and nothing is written), writes each script like a save
(hot reload, breakpoints follow) and records all files as one
compare-and-swap step; undo and redo of
script files move their breakpoints too. Unsaved documents are autosaved to `.ember/recovery/<session>/`
(`core::recovery`; each session holds a lock on its folder, so a folder
whose lock is free is a crashed session to offer; without working locks a
heartbeat file stands in, folders are prepared under a temporary name and
renamed into place, and copies are named by content with the manifest
written last). Restored script buffers stay in the core, and in every
autosave, until a front end takes them or the script is saved. `prefab.create` never replaces an existing file unless
asked to (`overwrite`). Prefab files changed outside the editor update
their instances when assets are polled, as one undo step on top of the
kept history. Undo never touches the file (it belongs to whoever changed
it): instances restored as built from an older version of their prefab
(by undoing the reload or a step before it) are rebased onto the current
version, with what they show recorded as overrides
(`PrefabCache::rebase_instances`), so what the editor shows is what the
scene saves and reopens; redoing the reload returns to the file's
version.

**Runtime scene switches** (`ember_runtime::scene_manager`) are two-phase.
*Prepare* (fallible, no side effects) parses the file, builds the world and
expands prefabs — on a worker thread for `scene.load_async`, which also
decodes the scene's textures, glTF models, sounds and environment HDRI there
(a newer `load_async` replaces it; `scene.cancel_load` cancels it and the
worker stops at its next checkpoint). *Apply* runs `on_destroy` once for
every script that goes away, then carries `Persistent` entities over with
their ids, script instances and voices (so changes `on_destroy` made to them
survive; the incoming scene is renumbered above every id used so far, so
stale ids held by persistent scripts read as destroyed), stops the other
sounds, swaps the world and starts it. A failed prepare leaves the running
scene untouched. Decoded
assets wait in `GameState::asset_uploads`; a host with a renderer drains
them within a per-frame byte budget (`SceneRenderer::upload_pending`)
before the switch. Additive scenes are expanded in their own id space first,
exactly like a main scene, then copied into the running world with fresh
ids (instance maps, children added under members and references into
instances are remapped with them) and tracked by handle.

**Asset caches and hot reload.** `SceneRenderer` remembers the modification
times of the files behind every cached model, texture and HDRI; about twice
a second while rendering it drops entries whose files changed (failed loads
included, so a fixed file is retried) and, when a different world is shown
(`World::generation` changed: another scene, play mode), frees the assets
the new world does not use. `Simulation::poll_asset_changes` reloads scripts,
sound clips, script-spawned models and prefabs; the player calls it twice a
second and the editor through `EditorCore::poll_asset_changes`. Sources
without modification times (packed games) never report changes.

**Level design tools.** Vertex and surface snapping work on CPU copies of
the meshes (the physics crate's glTF/primitive loader, cached per mesh
source in `EditorCore` and dropped when a model file changes), not on the
GPU, so the same operations run headless over RPC (`level.*`) and in the
viewport. The math (ray–triangle tests, screen-space vertex picking,
surface placement, rigid group moves, step halving) lives in
`ember_editor::snapping` as pure functions. Parametric blockout pieces are
a root with the `blockout` component whose children tagged `blockout_part`
are generated from its parameters (`ember_editor::core::blockout`: stairs,
ramps and walls whose door or window opening is cut by splitting the wall
into plain boxes, so every part keeps a box collider);
regenerating reuses the parts, so their materials, colliders and ids
survive a parameter change, and things parented to a part that goes away
move to the piece. Every edit that adds or changes a `blockout` component
rebuilds its parts in the same undo step (`EditorCore::edit` and long
edits); pieces that cannot be rebuilt (members of linked prefab
instances) keep their parameters. Moves made by snapping turn the local
rotation (`snapping::turned_local_rotation`) instead of rebuilding it from
a decomposed world matrix, so mirrored objects and children of
non-uniformly scaled parents keep their orientation.

**Editable meshes.** A mesh edited face by face is stored in the scene as
`MeshSource::Editable` (`ember_core::editable_mesh`: polygons with a
material slot and UV transform each, triangulated for rendering and for a
`TriMesh` collider that follows every edit). The operations (extrude,
inset, bevel, loop cut, merge, weld in `core::mesh_edit::ops`; booleans by
BSP-tree CSG in `core::mesh_edit::csg`) are pure functions on the mesh;
`EditorCore`'s mesh methods (`core::mesh_edit`) wrap each in one undo step and convert blockout pieces
and built-in shapes first, and the `mesh.*` RPC methods call them.
`gui::mesh_edit_ui` is the edit mode (element picking against the
mesh's own faces, a gizmo on the sub-selection, toolbar and keys) and
`gui::draw_tool` the draw-to-create tool; both keep their geometry in
plain tested functions.

**Generated meshes.** Scripts build meshes at run time with
`entity.set_mesh_data` (`ember-runtime/src/bindings_mesh.rs`): plain
triangle arrays with optional normals, per-vertex texture coordinates and
colours, stored as `MeshSource::Generated` (`ember_core::generated_mesh`).
Like editable meshes each version is an immutable `Arc` that every reader
follows (drawing, mesh colliders, lightmap bakes, navmesh baking); unlike
them they are replaced often (a block world remeshes a chunk on every
edit), so `render::generated_meshes` frees a version's GPU mesh at the
first extraction where its cache holds the last reference, and the binding
points a mesh collider built from the previous version at the new one.
The editor shows them read-only. Because a streamed world keeps hundreds
of them alive, the binding copies typed script arrays as whole slices, and
the physics shape cache keys a generated mesh by a hash of its collision
geometry taken once when the key is made (`shapes::GeneratedKey`), so
cache lookups and rehashes never walk the vertices again.
`projects/voxel` (Strata) is the worked example: an endless world
streamed in chunks around the player with a floating origin, and drawn
out to 2048 blocks by quadtree tiles of ground heights beyond the chunks.
The renderer keeps the GPU copy of a generated mesh that is still drawn
even when frames reuse their draw lists (`render::drawn_meshes`), so
hundreds of static tiles are uploaded once, and freeing a replaced version
leaves the other cached draws valid (only this cache held it, so no cached
draw can use it). Strata swaps its chunks and tiles with dithered
cross-fades: `MeshRenderer::fade` is run-time state (never saved) that
scripts set as `entity.fade`, drawn like a level-of-detail fade
(`DrawItem::fade`); cached draws ignore it and copies take the current
value, so a script fading hundreds of meshes every frame resolves none of
them again.

**Scene view.** The editor camera (`ember_editor::camera`) is perspective
or orthographic; orthographic axis views keep the eye at the orbit
position (shadow distance, LOD selection, fog and light importance all
measure from it) and clip behind it with a negative near plane, which the
renderer accepts for orthographic cameras, so nothing in front of the
focus is cut off; the orbit distance sizes the view. What the
scene view and automation share lives in `ember_editor::core::viewport`:
axis views, saved views and the grid height (per project in
`.ember/viewport.ron`, written atomically), what a click or a box selects
(`pick_target`: the outermost *selection root* first (prefab instance,
imported model, animated character, blockout piece or a group marked
"select as group", see `is_selection_root`), then the next one down per
click; plain parents and hierarchy folders are never picked for their
parts, and pick-locked entities not at all; a box takes a group only when
all its parts are inside), grid-snapped
placement points and prefab placement resting on a surface, selection
bounds and measurements; the `camera.*`, `viewport.grid`, `selection.box`
and `level.place*`/`bounds`/`measure` RPC methods call these functions.
The quad layout (`core::view_panes`, `camera.layout`) keeps a camera per
pane; the active pane's is `EditorCore::editor_camera`, so everything
above acts on the pane being worked in, and `gui::quad_view` draws the
other panes with a second scene renderer (their eye adaptation and
screen-space history stay apart from the active view's).
The GUI-only parts are `gui::view_tools` (axis/saved-view commands, mouse
schemes and the orbit pivot, ortho-aware grid, ruler, dimension labels,
selection sync with the hierarchy and inspector), `gui::place_palette`
(the placement hotbar) and `gui::blockout_handles` (length/width/height
handles and uphill arrows of ramps and stairs, which edit the `blockout`
parameters rather than the scale); their math is in plain tested
functions and every operation is a `gui::commands` command. Where a new
piece goes (the end of the scene root or the selected hierarchy folder,
numbered) is `core::placement`; Edit → Arrange is `core::arrange` (`level.arrange`).
The modal grab/rotate/scale (`gui::modal_transform`) is a keymap command
that opens one long edit and then owns the viewport's keys and pointer
until it is confirmed or cancelled, so it records one undo step and
restores the selection exactly on Escape. Play From Here
(`core::playtest`, `play.from_here`) moves the player in the play world
before `on_start` runs, so the edited scene never changes;
`gui::play_follow` moves the editor camera with the player while playing.
On small screens the first frame picks the compact dock layout
(`gui::layouts`); the maximized scene view floats `gui::mini_inspector`.
`gui::float_windows` keeps egui_dock's floating windows inside the work
area (it reads their drawn rects from egui's area memory, since
egui_dock 0.22 never records them in `WindowState`) and adds the Dock
button that moves a window's tabs back beside the Scene tab.

**Import and materials.** `EditorCore::import_files` (File → Import, files
dropped on the window, `asset.import`) copies outside files into the
project; a `.gltf` brings the buffers and images it references (unsafe URIs
are skipped), an `.obj` is converted to a `.glb` with its `.mtl` materials and
textures (`ember_renderer::obj_import`; FBX is not supported, see
`docs/renderer.md`), and a folder (`ImportOptions::folders`, a folder dropped
on the window) is imported recursively with its layout under a free folder
name, the dialog listing every file (`core::collect_folder`). File → Import
opens the system file dialog first when the desktop has one
(`gui::native_dialog`: `rfd` through the xdg-desktop-portal, libdbus loaded at
run time and no GTK, `zenity` when no portal answers, the platform dialogs on
Windows and macOS; `EMBER_FILE_DIALOG=builtin|system` overrides the probe);
the Import dialog's built-in browser stays next to it and is the only one on a
bare X session. Both start in the folder the last import browsed (the
`last_import_dir` preference), or in the project folder
(`import_dialog::start_dir`). Models keep *import settings* next to them
(`<model>.import.ron`: scale, up axis, extracted materials and generated
colliders, which every later placement applies to the instance; normals,
tangents, optimisation and generated levels of detail, which every load
applies), and textures keep theirs too (`<image>.import.ron`: colour space,
largest size, mipmaps). The settings types live in
`ember_core::import_settings` and `ember_runtime::asset_import` applies them
wherever assets load (renderer cache, asynchronous loader, layouts, clip
libraries, physics meshes, previews), so all of them agree; the files move
and are deleted with their asset and are hidden in the asset browser. The
inspector shows an image's settings, sizes and previews (HDRI panoramas, LUT
before/after) when it is clicked (`gui::texture_ui`).
Extraction writes a model's materials as `.material.ron` assets (embedded
textures as PNG files) and assigns them as per-primitive `material_slots`,
keyed by glTF material (`material_slot_names`: the name, or `#<n>` /
`#<n>:<name>` for unnamed and duplicate names, see `material_slot_key`) so they survive a
re-export that reorders primitives and reach LOD levels with materials of
their own (`ModelMaterials::slots_for`).
`EditorCore::effective_materials` resolves what each primitive renders with
by the renderer's rules (`lookdev::layer_material`), so the inspector shows
effective values instead of inline fields that do not apply. Materials
dropped or assigned on a blockout piece go onto every generated part, and
on a model onto every mesh under it (`core::materials::material_targets`).
A model material that looks like glossy plastic (roughness ≤ 0.02, not
metal, opaque; common in exports that lost their roughness map) gets a hint
with a one-click **Make matte** (`EditorCore::make_materials_matte`, RPC
`material.make_matte`: extracts the model's materials and sets their
roughness to 0.6). A collider added to a mesh, or fitted with **Fit to
mesh** (`EditorCore::fit_collider`, RPC `collider.fit`), encloses the
local-space bounds of the entity's meshes and its children's
(`core::collider_fit`): primitives get their own shape (sphere, capsule,
cylinder, box), anything else a box, with the offset at the bounds' centre.
Asset
thumbnails and the material preview sphere are rendered by separate
offscreen `SceneRenderer`s in the GUI (one for materials and models, one for
HDRIs, so neither evicts the other's environment). A worker thread reads and
decodes each preview's files (`asset_preview::prepare`) and, holding a clone
of the GPU context, filters skies for image-based lighting itself
(`asset_preview::PreviewSkies`: panoramas scaled down to 1024 pixels, an
`ember_renderer::EnvironmentFilter`, the last eight results kept, installed
with `SceneRenderer::set_filtered_environment`); the UI thread only uploads
the decoded data and draws, one preview per frame (`gui::previews`). The
worker is joined when the previews are dropped, so a thread that used the
GPU never exits while the device is destroyed. Materials and models are lit
by a `PreviewStage`: a neutral studio by default (as in Unreal's material
editor, so a scene's mood never tints every thumbnail), or the open scene's
sky, ambient light, exposure and first active sun, a built-in sky preset or
a chosen HDRI
(`core::PreviewEnvironment`, per project in `.ember/viewport.ron`,
`asset.preview_environment` over RPC). Pictures are cached by the
modification times of the asset and its dependencies (textures, `.gltf`
buffers and images, import settings, extracted materials; for a prefab its
nested prefabs and the models and materials it places) and the stage's
fingerprint, least recently shown first out. A prefab's picture is a plain
copy of its expansion at the origin, framed by what it draws; a prefab that
draws nothing keeps its icon. A `notify` watcher on the
project folder (`core::watcher`, started by `EditorCore::watch_disk` in the
GUI and in headless mode) wakes the idle editor when another program
changes a file: the asset list refreshes, changed image thumbnails decode
again and every preview checks its files at once. It also counts the
changes, and the script checker's project names and tags
(`core::find_lint`) are read again after any, so RPC clients of a headless
editor see a file another program saved at their next check. Imports never replace a project
file (`fsutil::atomic_create_with`), and refuse `.gltf` dependencies that
are symbolic links or leave the model's folder.

## Memory

The engine's binaries (`ember-player`, `ember-editor`, and the `sparkrun`
benchmark runner) use [mimalloc](https://github.com/microsoft/mimalloc) as
the global allocator. Scripts make many small, short-lived allocations
(a struct per `Item { ... }`, arrays, strings), and the system allocators
handle them several times slower. glibc's, for example, grows and trims
its heap with `brk` around every burst. Measured with
`crates/spark/benches/cross` (`alloc`: 200,000 structs pushed and freed,
20 rounds): 353 ms on glibc, 205 ms on mimalloc; `map` and `strings` gain
about 10%.

Only the binaries choose the allocator. The libraries stay
allocator-agnostic, so the counting allocators of the allocation tests
(`crates/ember-runtime/tests/animation_alloc.rs`, `particles_alloc.rs`)
still see every allocation.

## Ownership & borrowing model

`GameState` owns everything a running game needs (world, physics, audio,
input, time, log, assets, script instance slots). It is the Spark host
context: every host function receives `&mut GameState`. The Spark VM, the
host registry and compiled modules live in `ScriptRuntime`, *outside*
`GameState`, so a running hook can freely mutate the game. While a hook runs,
its own instance is temporarily taken out of its slot (while it is paused in
the debugger it is parked in `GameState::parked`, where its exports stay
readable).

### Spark value layout

Spark values are 24-byte tagged `Value`s with numbers, vectors,
quaternions and entity handles inline. Arrays (`spark::Array`) store
`bool`/`int`/`float`/`vec2`/`vec3`/`quat`/`entity` elements unboxed in a
`Vec` of the payload type, which cuts memory and cache traffic for the
large arrays games index in loops (a 5M-element `[bool]` takes 5 MB
instead of 120 MB) and gives a future JIT one tag to check instead of one
per element; the kind follows the elements, so the host API sees plain
values. Structs and enums are one reference-counted allocation each (type,
tag and fields inline), built at their exact size through const-generic
unsizing, which halves the allocations per struct and removes a pointer
hop from every field access. The layouts are documented in
`crates/spark/src/array.rs` and `value.rs`.

## Determinism

* Entities are iterated in ascending `EntityId` order everywhere
  (scripts, physics insertion, rendering extraction).
* Physics uses ordered maps for all body/collider/joint bookkeeping;
  identical inputs produce bit-identical simulations, including joints,
  characters, mesh colliders and layers (tested).
* Hash maps keyed by entity id use `ember_core::IdMap` / `IdSet` (a fast
  multiply-xorshift hasher instead of SipHash; the world index, activation,
  the renderer's per-entity caches). Their seed is random per process like the
  standard maps', so their iteration order must never reach results.
* Spark's `math.random` is a seeded xorshift owned by the VM.
* Navmesh bakes are byte-identical for the same input regardless of thread
  count; crowds update agents in entity-id order from a snapshot of the
  previous state; `nav.random_point` uses a seeded generator.

## Editor look-development panels

**Scene Settings** (`ember-editor/src/gui/scene_settings/`) is a list of
sections, each a `Section` value in its own file (title, icon, search
keywords, the dotted `SceneSettings` JSON paths it owns, an optional
header-checkbox setting, and a `body` function drawing its rows), listed in
order in `scene_settings/sections.rs`. The panel gives every section the same
card (enable checkbox, "modified" dot, reset / copy / paste menu, search)
from that value, so a renderer feature adds its settings with one file and
one line. To add a section:

1. Write `scene_settings/my_feature.rs` with
   `pub const SECTION: Section = Section { id, title, icon, keywords, owns: &["environment.my_feature"], enabled: Some(|s| &mut s.environment.my_feature.enabled), default_open: false, body }`
   and a `fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool` built
   from `gui::prop_rows` (sliders with units and ranges, log sliders,
   dropdowns of valid values, colour swatches, toggles, min/max pairs); every
   row gets a reset arrow and a tooltip. Rows that do not apply are disabled
   with `u.add_enabled_ui`, never hidden; a note that comes and goes with
   another setting (or changes length) goes through
   `prop_rows::reserved_note`, which always takes the space of its longest
   text, so a switch never moves the card under the cursor. Bake buttons push
   `PanelAction::Command(..)`.
2. Add `pub mod my_feature;` to `scene_settings/mod.rs` and one line to
   `SECTIONS`.

A test fails when an environment setting belongs to no section (it would
otherwise be edited generically under "Other settings") or two sections own
the same path. Edits are one undo step per gesture, named like the inspector's after
the card and the row (`prop_rows` records the label of the row that
changed): "Set Fog › Density", "Turn on Bloom", "Reset Fog", "Paste Fog"
(`scene_settings::edit_name`); while playing they change the running game
only. The Sun section edits the
scene's first shadowed directional light in place with the light
inspector's rows. Baked Lighting owns the dynamic volumes' budget
(`environment.dynamic_gi`): it lists the scene's irradiance volumes, each with
its Update mode (Static, On Light Change, Realtime; changed through
`PanelAction::SetVolumeUpdate` and `EditorCore::set_volume_update`, one undo
step), and pushes the shared `Command::BakeLighting` (through
`PanelAction::Command`), reading the bake queue from `SectionCtx::bake`, so
its button, the inspector's and the menus agree on when a bake can start
(`lighting_ui::bake_blocked_reason`: never while playing). Screen-space GI
(`environment.ssgi`) has its own section next to Ambient Occlusion, which it
replaces while on (both sections say so).

**Displaying never edits.** A row writes the scene only when the user changes
it: sliders and drag values never clamp a stored value just by showing it
(`widgets::slider` / `drag_f32`, `clamp_existing_to_range(false)`), and pair
fix-ups (fog start ≤ end, metering min ≤ max, spot inner ≤ outer) run only
on an edit, for the side that was moved. Otherwise opening the panel on an
odd scene marked it dirty and added an undo step that re-applied itself
after undo. `prop_rows::slider_typed` gives a slider over the common range
that accepts typed values up to wider limits. A test draws every section and
light inspector with out-of-range and inverted values and checks nothing
changed.

**Validation.** `SceneSettings::problems` lists unsupported values (sample
counts, cascade counts, shadow sizes, a tile larger than its atlas) and
every non-finite number anywhere in the settings (`ember_core::finite` walks
the value through serde, so a new field is covered without a list).
`validate_change(before)` refuses only problems an edit introduces, so one
stored odd value never blocks an unrelated change; `scene.set_settings`, the
panel (rows, reset, paste, "Other settings") and section paste all go
through it, and scene loads repair stored values with `sanitize` (with a
warning).

**Shared rows.** Colour grading (`gui/grading_ui.rs`: white balance, tone,
lift/gamma/gain colour wheels from `gui/color_wheels.rs`, LUT, lens) is the
same code in Scene Settings and on post-process volumes. Every colour field
is `gui/color_field.rs` (swatch, picker, a hex field that commits a typed
6-digit value). Lights share `gui/inspector_lights.rs` (colour,
temperature in Kelvin with presets, intensity in lux for a sun and lumens
for lamps and panels, with candela or nits and Ember units next to it, range, cone angles, elevation/azimuth, shadows); lights turn in local space
under the rotate gizmo so the pitch ring changes elevation alone.

**Stable widget ids.** Inspector rows scope their widgets' ids by the row
label and its occurrence (`gui/stable_ids.rs`), not by position: two cards
with a "Colour" row (a light and a particle emitter on one entity) once
shared one hex field's text buffer, and rows appearing above a field moved
typed text into another field. Each component card also draws in its own id
scope (`widgets::component_card`), so collapsible sections of different cards
never clash (a material's and a collider's "Layers" headers once did, and egui
painted its red "First use of widget ID" warning over the inspector);
`gui/inspector_tests.rs` opens every section of an entity carrying every
component and fails on any id clash or on text cut off by a 1366-point
laptop's inspector column.

## Editor ↔ AI control

The editor runs a JSON-RPC 2.0 server on `127.0.0.1` (port and per-session
token in `<project>/.ember/editor.json`). Every editor capability — scene
inspection and editing, script authoring/compilation, play mode with
deterministic stepping, simulated input, screenshots, export, the script
debugger — is an RPC method. `ember-editor --headless` runs the same core
without a window. See [rpc.md](rpc.md).

## Editor plugins

Projects extend the editor in Spark: `.spk` files directly in `editor/` or
`addons/<name>/` are plugins (`ember-editor/src/core/plugins/`). They are
compiled against a second host registry whose context is the `EditorCore`
itself (`plugins/api.rs`: `editor`, `scene`, entity members, `gui`,
`gizmo`, `assets`), never the game's `GameState`, and run on their own VM
with the JIT off and an instruction budget per call. Every call goes
through one envelope (`EditorCore::call_plugin`): API functions that change
the scene first open a long edit (`begin_edit`), so the whole call becomes
one undo step at `end_edit`; a failing call is reverted with `cancel_edit`
and its plugin stopped. Draw-only calls (`on_load`, `on_draw_gizmos`, an
inspector redraw) refuse changes, and play mode refuses them all. The game
side never sees these files: the runtime's script check and the exporter
skip `editor/` and `addons/` (`ember_runtime::export::is_editor_only`).
See [editor-plugins.md](editor-plugins.md).

## Spark language server

`ember-editor lsp` (module `ember_editor::lsp`) serves the Language
Server Protocol on stdio, so any code editor gets the built-in script
editor's help. It reuses the editor's analysis rather than duplicating
it: diagnostics and quick fixes come from `EditorCore::lint_script_with`
(the runtime's checker plus project lints), completion, hover, signature
help, references and rename from `gui::completion`, `gui::code_nav` and
`core::code_nav`, the outline from the Spark parser and formatting from
`spark::format`. Each project (found by `ember.project.ron` upward from a
script) is opened once with `EditorCore::open_for_tools`, which loads the
manifest and nothing that writes; open documents override the files on
disk, so unsaved imports are seen. Messages are handled in batches: a
`$/cancelRequest` in the same batch cancels its request before it runs,
and diagnostics are published once per batch, which debounces typing.
The VS Code extension in `editors/vscode/` is a dependency-free client;
the editor embeds its files and writes the `.vsix` itself
(`lsp/vsix.rs`). Setup for other editors: [editor-setup.md](editor-setup.md).

