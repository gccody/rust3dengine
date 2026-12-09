# Open work from reviews and user tests

Findings that are known and not yet fixed, collected from the independent
feature reviews and the persona user tests (see `GameEngineDoc.md`,
"Quality process"). Fix an item, add its regression test, and delete it here.

## Persona scores (overall, 1–10)

| Persona | Round 1 | Round 2 | Round 3 | Round 4 | Round 5 |
|---------|---------|---------|---------|---------|---------|
| Maya — indie developer (Unity) | 5 | 6 | 7 | 7 | 7 |
| Sam — beginner (Roblox/Scratch) | 4 | 6 | 6 | 6 | 7 |
| Priya — power user (Godot) | 3 | 5 | 6 | 6 | 7 |
| Kenji — level designer, 1366×768 laptop | – | 4 | 5 | 5 | 6 |
| Dmitri — technical artist (Unreal) | 3 | 4 | – | 5 | 5 |

Round 3 problems already fixed: Ctrl+Q without asking, Ctrl+S in a script
tab not saving the scene, empty `scene.current()` in editor play mode, Enter
accepting completions, multi-select tag edits, unclimbable blockout stairs,
viewport right-click on objects, snap step presets, Ctrl+C/Ctrl+X shortcuts,
script tabs not following moved files, Save as Prefab silently replacing a
file.

## Editor (from round-3 user tests)

* **Export:** the Windows player of a `tools/build_dist.py` package runs
  under Wine on the vdesk test desktop (renders the starter game, built-in
  pause menu, quits; `--version` prints through the attached console,
  `tests/windows_player.rs`) but has not been run on real Windows: check
  `ember-player --version` in `cmd.exe` and PowerShell (Wine hands GUI
  programs its terminal's output either way, so it cannot prove the
  `AttachConsole` path) and the cross-built Windows editor package
  (`build_dist.py --os windows`). macOS exports are tested with fake
  Mach-O players only; packages carry no macOS player unless built on a
  Mac.

## Look-dev UI (r6)

* GPU timings cover the pass groups, each shadow cascade, the local-light
  shadow atlas and the forward pass's draw groups, not single draws; draw
  calls count mesh draws only. Devices without timestamps inside passes
  (Metal's marker-pass path) report no forward draw-group timings. The
  marker-pass fallback for devices without timestamps inside encoders
  (Metal) is exercised on Vulkan by forcing it; it has not been run on a
  Mac.

## Gameplay services (independent review)

Remaining after the r4-gameplay fixes:

* Crash reports cover panics only (with the GPU and driver): a segfault or
  abort (inside a graphics driver) leaves no report. Minidumps need a
  signal/exception handler plus an out-of-process monitor
  (`crash-handler` + `minidumper`), and installing the handler takes
  `unsafe` engine code (`crash_handler::make_crash_event` is an `unsafe fn`)
  that would need its own isolated module and review.
* Plain `cargo build --release` binaries still embed the build machine's
  cargo registry path (`~/.cargo/registry/src/...`, in panic locations of
  dependencies; workspace paths are already relative). Blocked on cargo's
  `trim-paths` (`profile.*.trim-paths`, still unstable on cargo 1.100):
  `.cargo/config.toml` rustflags cannot name the machine's own paths
  (no variable expansion), so a checked-in `--remap-path-prefix` would be
  wrong everywhere else. Crash reports scrub these paths at run time and
  `tools/build_dist.py` remaps them for shipped binaries; switch to
  `trim-paths = "all"` in `[profile.release]` once it is stable.

## Beginner gameplay (r6 notes)

* The trigger checks judge box and round colliders by their world-space
  bounding boxes (exact for upright boxes, conservative for rotated or round
  ones) and mesh-collider floors by a 5 × 5 grid of vertical rays over the
  trigger's footprint (a dip narrower than the grid's spacing is missed);
  "buried" is only reported inside an axis-aligned solid box. **Make it
  reach up** stretches upright box triggers only.
* The script checker's name and tag warnings are static: a name or tag
  built from strings at run time, or a node name of a model spawned by a
  computed path, gives a warning that can be ignored. Without the GUI's
  disk watcher (headless mode, RPC clients) files changed by other programs
  are seen after at most 5 s.

## Engine (from merged branches' own notes)

* Rendering: reflection probes: at most 4 per frame; captures use the main
  camera's culling and LOD; a dynamic (`OnChange`/`Realtime`) probe face still
  costs about 1.8 ms of CPU on tps_demo although captures keep their own
  prepared draws and shadows between faces (0.96 ms planning: 0.34 ms shadow
  batches re-hashing 16 local-light tiles' casters, 0.19 ms collecting draws
  with the 174 skinned draws prepared again every face; 0.26 ms recording,
  0.49 ms finishing, 0.11 ms submitting). One realtime probe takes the
  benchmark from 1.6 to 3.3-4.1 ms, three to 7.4-8.1 ms. Next: share one
  preparation of the volatile draws and the shadow batches across the faces of
  a frame and across probes (a face differs only in its view), and cull lights
  and shadow tiles to what a 90° face can see.
  `OnChange` sees only edits inside the probe's box (any despawn counts).
  Screen-space reflections only cover what is on screen. Irradiance
  volumes are static bakes (no dynamic GI).
* Area lights cast no shadows (not done in the r6 lighting follow-up: no
  robust design that fits the budgets yet). Plan: give each shadowed area
  light one atlas tile rendered from its centre as a spot light with a wide
  cone (up to ~150°, the hemisphere in front; a cube of tiles for two-sided
  lights), and filter it PCSS-style: a blocker search over the tile, then a
  penumbra width from the light's size × (receiver − blocker) / blocker,
  clamped to the tile. Open issues: a single centre view gives wrong contact
  shadows for long strips (they need several views or a per-light
  projection along the strip), wide cones waste atlas resolution at the
  edges, and the forward shader has no texture slot left, so it must reuse
  `t_local_shadow` and the 64-entry tile table (`MAX_SHADOW_TILES`) shared
  with point and spot lights. Needs GPU tests for the penumbra width and
  the tile budget.
* Outlines need closed, opaque meshes (inverted hulls, see renderer.md
  *Stylised materials*); open meshes, masked and blended materials get none.
  Not done in the r6 follow-up. Plan: an optional screen-space outline for
  those materials: draw their ids (or a 1-bit mask per outline colour) into
  an `R8`/`R16Uint` target in the depth prepass, then a jump-flood pass
  (log2(width) steps) gives each pixel the distance to the nearest masked
  pixel, and the composite draws the outline colour where 0 < distance <=
  width, depth-tested against the outlined object's depth so it stays
  behind closer geometry. Costs one extra target and ~log2(32) = 5
  fullscreen passes when any such material is on screen; blended surfaces
  need their own mask draw since they are not in the prepass.
* Custom shaders (r6): WGSL hooks only (no node graph, by design); no extra
  bindings or textures beyond the material's five: the mesh fragment stage
  already binds 16 sampled textures, WebGPU's default limit, so more slots need
  raised device limits (with a fallback) or a texture array. Decals: opaque and
  masked surfaces only; a colour texture plus a normal map rather than a full
  material asset (roughness, metalness and emission are constants per decal).
* Particles: trails are CPU-expanded strips (at most 2¹⁹ points per frame).
* Audio: kira's cpal backend checks for a new default output device every
  500 ms by opening it again; through ALSA's PipeWire plugin each check
  creates a PipeWire context (loading its modules with `dlopen`, two
  threads) on kira's stream thread (seen as 230 opens a minute in Truck
  Town's benchmark). Kira has no setting for it; a patched copy or a
  device-change notification instead of polling would remove it.

## Godot comparison (`projects/brackeys3d`, 2026-12-04)

The port of Brackeys' Godot tutorial first ran at 1.36 ms per frame against
Godot 4.3's 0.89 ms on the same flythrough (RTX 3080, 1280×720). After the
frame-time work it runs at 0.834 ms against Godot's 0.873 ms (2026-12-05; see
the project README). Gaps it showed:

* **Wayland presentation without explicit sync serializes CPU and GPU**
  with vsync off: 1.044 ms per frame against 0.830 ms through Xwayland in
  cage 0.2.1 (median of three runs each, 2026-12-09; RTX 3080, NVIDIA
  580.196.07). Measured cause (`EMBER_PROFILE`): `gpu: total` is the same
  on both paths (0.68 / 0.70 ms), but on Wayland `present` takes 0.77 ms
  and `acquire` nothing, while on X11 `present` takes 0.07 ms and `acquire`
  absorbs the wait (0.37 ms). Cage does not offer
  `wp_linux_drm_syncobj_manager_v1` (wlroots has it, cage 0.2.1 does not
  create it), so NVIDIA's Wayland WSI waits on the CPU inside
  `vkQueuePresentKHR` until the frame has finished rendering. wgpu holds
  the queue's submission lock during present, so the next frame cannot be
  submitted meanwhile and the GPU idles for the hand-over (about 0.2 ms).
  Wayland itself is not slower: vkcube costs 85 µs per frame through
  Wayland (mailbox; NVIDIA offers no immediate mode there) against 163 µs
  through Xwayland (immediate). Compositors with explicit sync (mutter 46+,
  KWin 6.1+, sway 1.10+) should not show this; that is not measured here,
  as none of them runs headless without touching the user's session.
  Hiding it on such compositors would need the frame split so the next
  frame's offscreen passes are submitted before the current frame is
  presented (one extra frame of latency), or a wgpu that presents without
  the submission lock.

## Physics comparison (`projects/physics_tests`, 2026-12-07)

The port of Godot's 3D physics tests compares rapier with Jolt (see the
project README). The fixed problems are listed there; still open:

* **A frame that changes any draw culls and batches the whole view again.**
  Spawning, despawning, hiding or deactivating one of the 20,000 resting
  boxes now only rewrites that entity's draws (holes in the kept list; 10.5
  → 1.3–1.6 ms of CPU, extraction 0.02–0.06 ms), but the renderer then
  rebuilds the still view's culled lists and batches (0.7 ms) and the sun
  cascades' caster lists (0.55 ms), as for a moving camera. Patching them
  (drop the changed draws from the sorted lists, insert the re-culled ones,
  keep the cascades when the casters' depth range is unchanged and hash
  the casters order-independently) would make such a frame cost what it
  changes.
* **The first step of a pile-up is still slower than Jolt's for cylinders
  and for the sixteen piles** (535 ms against 311 ms for 500 cylinders,
  298–1364 ms against 126–330 ms for the islands). It creates ~300,000
  pairs: rapier's narrow phase (EPA on round shapes: ~12 µs a cylinder
  pair), applying the begin-touch transitions on one thread (~90 ms: the
  island merges and contact links are serial, the sorts and the colour
  bookkeeping need not be) and the first solve. The second step now
  costs about three quarters of the first: the position iterations moved
  every overlapping body, so every pair's contacts are computed again. Ideas: a faster EPA or
  a cylinder-specific contact, parallel sorts and body lookups in the
  transition apply.
* **Pile-ups stay compact once separated, so their median step is
  0.1–1.9 ms above what it was** (position iterations remove overlap
  without the velocity that used to scatter the bodies; the averages fell
  20–43%). Jolt's medians are lower for the sphere and box islands (4.1
  and 4.8 ms against 5.0 and 5.6 ms) and the sphere and capsule piles.
* **An idle step with every body asleep costs 0.03 ms against Jolt's
  0.01 ms** (20,000 floating boxes).

## Bevy comparison (`projects/many_foxes`, 2026-12-07)

The port of Bevy's `many_foxes` stress test compares skeletal animation and
skinning throughput with Bevy 0.20.1 (see the project README). The fixed
problems are listed there.

Ember is faster at both sizes (1.43 against 3.26 ms with 1000 foxes,
8.90 against 11.54 ms with 5000). Its 5000-fox frame is extraction (2.3 ms)
plus the simulation (6.0 ms), which hides the render thread (4.7 ms); what
remains of those (player profile, ten cores):

* **Writing the poses costs 1.5 ms and the transform pass 2.0 ms, both
  memory bound.** The pose writes visit the 140,000 `Transform`s in ECS
  order and find each bone's slot and pose; the transform pass reads each
  local transform through its ECS handle while multiplying (1.2 ms) and
  stores the 140,000 results in ECS order through its slot table (0.8 ms).
  What is left is the traffic itself: storing the world transforms in the
  order they are computed needs mutable access to components by handle
  from many threads, which hecs offers only unsafely.
* **Sampling costs 1.2–1.4 ms** (105,000 channels, ~47 ns a channel on one
  thread): the shortest-arc slerp (an `acos` and three `sin` per rotation)
  and the pose's per-node
  slots (`NodeSlot`, 96 bytes with an `Option<Quat>` padded to 32 and a
  weights `Vec`, written, read and written again per frame). A cheaper
  slerp changes the poses' bits; slimmer slots change `ember-animation`'s
  public pose type.
* **Scheduling the animators costs 0.6 ms**: the runtimes live in a
  `BTreeMap` of large values, walked twice (scheduling, then the stepping
  list).
* **Extraction: 1.1 ms of skin palettes, 0.56 ms finding and checking the
  renderables, 0.58 ms writing the draws.** The palettes take a checked
  ECS lookup and two `Mat4` products per joint (120,000; affine products
  would halve the arithmetic). The cache check is a hash lookup and a full
  `MeshRenderer` comparison per entity (per-component change ticks would
  skip it). The palettes are bound by reading the joints' scattered
  `GlobalTransform`s, not by the arithmetic: computing them with affine
  (3×4) products measured the same (1.21–1.37 against 1.29–1.33 ms,
  three interleaved runs each). The draws are copied on the thread pool when every entity hits
  the cache, but reserving each palette slice stays serial (~60 ns an
  entity), and a crowd standing in place still extracts in full: its bone
  edits outnumber the change log's limit.
* **The render thread follows at 4.7 ms** (collecting the draws 2.2 ms,
  uploads 2.1 ms; the 120,000-matrix palette alone is 7.7 MB a frame):
  once the simulation drops below it, it bounds the frame.

## Godot vehicle comparison (`projects/truck_town`, 2026-12-08)

The port of Godot's Truck Town demo compares raycast vehicles, joints and
rendering with Godot 4.7.2 and Jolt (see the project README). Ember is
ahead on every stage except two numbers:

* **Godot's median traffic step is lower** (0.37 against 0.49 ms in the
  GPU benchmark; the averages are level at 0.50 and 0.49 because Godot's
  steps spike). Batched wheel casts and smaller narrow-phase blocks took
  Ember's headless step from 0.47 to 0.41 ms (`traffic_step` in
  `crates/ember-runtime/tests/truck_town.rs`, which prints the profiler's
  breakdown; the GPU benchmark was not run again: no Godot on the machine).
  What is left: rapier 0.18 ms (narrow phase ~0.09 ms: each car's box
  against the town's meshes, ~2.2 triangles and 0.5 contact points per
  car–mesh pair, ~0.9 µs a pair; solver ~0.06 ms with its stage barriers
  on four threads), the write-back 0.08 ms (bodies 0.03, wheels 0.02,
  transforms 0.02; writing the bodies' components in place instead of
  inserting them measured the same), the vehicle update 0.08 ms (casts
  ~0.05, the impulses 0.02), the sync 0.04 ms, and handing the step to the
  four-thread pool ~0.04 ms (waking its workers and the caller again).
  Ideas: keep the pool's workers spinning across back-to-back steps, a
  cheaper cuboid–triangle manifold for boxes resting above a mesh.
* **Spawning a trailer or tow truck** takes 0.53–0.59 ms against Godot's
  0.36–0.42 ms. The spawn is the first `world.instantiate` of the prefab
  (the joints and wheels are built by the next physics step, outside it):
  reading and parsing the 12–14 KB RON file 0.27–0.32 ms (`ron` itself:
  deserializing the `Prefab` without the unknown-field tracking costs
  0.26 ms, parsing to a `ron::Value` 0.39 ms), expanding it 0.13–0.14 ms
  (a scratch `World` built from the records to order the hierarchy) and
  copying 33–37 records into the world 0.12–0.13 ms (0.05–0.06 ms once the
  archetypes exist; `cargo test --release -p ember-core --test
  prefab_spawn_cost -- --ignored --nocapture`). Inserting each record's
  components at once (`hecs::EntityBuilder`) and moving instead of cloning
  the records saved 0.01–0.02 ms of the first copy and cost as much on the
  next ones, so it was dropped. What would cut it: a faster prefab format
  or parser (a binary cache of parsed prefabs), expanding prefabs without
  nested instances straight from the records, or loading the prefabs a
  scene's scripts name ahead of their first spawn.
