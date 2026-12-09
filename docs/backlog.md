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
  shadow atlas, the forward pass's draw groups and (opt-in) each opaque and
  transparent forward draw; shadow, prepass and outline draws are not timed
  one by one, and a draw's time ranks it rather than measuring it alone
  (the GPU overlaps draws). Devices without timestamps inside passes
  (Metal's marker-pass path) report no draw-group or per-draw timings. The
  marker-pass fallback for devices without timestamps inside encoders
  (Metal) is exercised on Vulkan by forcing it; it has not been run on a
  Mac.

## Gameplay services (independent review)

Remaining after the r4-gameplay fixes:

* Minidumps of native crashes (`ember_runtime::crash::monitor`) are tested
  on Linux only. Windows and macOS compile and pass clippy with the same
  crates (exception filter / exception ports): Windows with
  `cargo check --target x86_64-pc-windows-gnu`, macOS with
  `cargo clippy -p ember-runtime --lib --bins --tests --target
  x86_64-apple-darwin` and `aarch64-apple-darwin` (2026-12-09, `-D
  warnings`, clean). Linking for macOS cannot be done on the Linux build
  machine: rustc's Apple targets need the macOS SDK (`xcrun --sdk macosx`
  for `libSystem.tbd` and the system frameworks), which only comes with
  Xcode; `ld64.lld` is installed but has nothing to link against. No dump
  has been written on either system yet: run `ember-player
  --ember-crash-test segv` (and `abort`) on each and open the dump with
  `minidump-stackwalk`. On Windows `std::process::abort` uses
  `__fastfail`, which bypasses every handler, so aborts leave no minidump
  there by design.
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

* The trigger checks measure every collider by its real shape and the floor
  as all fixed colliders under a trigger together (tiles, rugs); round floors
  are within 0.25 mm of their surface. What is left is deliberate and on the
  silent side: a capsule or cylinder trigger leaning more than 55° from
  vertical cannot be made to reach up (it would grow sideways; the note says
  to stand it up or use a box), and under a kill zone spanning more than
  16384 pieces of one triangle mesh, overlapping layers of that mesh are not
  cut apart (the lower layer counts where they overlap).
* The script checker's name and tag warnings are static: a name or tag
  built from strings at run time, or a node name of a model spawned by a
  computed path, gives a warning that can be ignored. On file systems that
  report no changes (network shares) a headless editor sees files other
  programs changed after at most a minute.

## Engine (from merged branches' own notes)

* Rendering: reflection probes: at most 4 per frame; captures use the main
  camera's culling and LOD. A dynamic (`OnChange`/`Realtime`) probe face now
  shares the frame's preparation and shadow lists with every other face of the
  frame, but still culls every draw for its own view and pays for recording
  (~0.26 ms), wgpu's validation in `finish` (~0.49 ms) and submitting
  (~0.11 ms) on tps_demo: cheaper faces need fewer commands per face (e.g.
  render bundles of the static draws, which wgpu validates once) or a coarser
  culling of the 90° view. Lights and shadow tiles are chosen around the
  capture point for all six faces on purpose (the faces share the tiles' depth;
  per-face light culling would save GPU light loops, not CPU).
  `OnChange` sees only edits inside the probe's box (any despawn counts).
  Screen-space reflections only cover what is on screen. Irradiance
  volumes are static bakes (no dynamic GI).
* Area light shadows (2026-12-09) are PCSS from one depth map at the
  light's centre, so for strips much longer than their distance to a
  caster the penumbra is the larger half side's everywhere (an accurate
  one needs several views along the strip, or a per-light projection
  along it), contacts stay hard, penumbrae are clamped to 24 atlas texels,
  and points more than 75° off the normal stay unshadowed (the tile is a
  150° perspective view; wider wastes its resolution at the rim).
* Custom shaders (r6): WGSL hooks only (no node graph, by design).
* Particles: trails are expanded on the CPU (in parallel since 2026-12-09:
  0.58 ms per 32k points, 11.7 ms at the 2¹⁹-point cap, memory bound).
  GPU expansion would upload 36 instead of 152 bytes a point and save about
  0.8 ms per 32k points. That is worth it only for scenes with tens of
  thousands of trail points (see renderer.md, *Trails*).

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

* **The first steps of a pile-up are still slower than Jolt's for the
  sixteen piles** (298–1364 ms against 126–330 ms on 2026-12-07; the GPU
  comparison has not been rerun since). Measured on 500 cylinders spawned
  into a 0.2 m cube (`first_steps_of_a_pile_up`, quiet machine, 2026-12-09)
  the first two steps take ~183 and ~101 ms. What is left of the first
  step: the solve (60–80 ms on the workers: ~125,000 constraints in hundreds
  of colours, one stage barrier each), the contact update (~45 ms) and
  applying the begin-touch transitions (~20 ms; the loop that emits events,
  wakes bodies, merges islands and links contacts is serial, ~120 ns a
  transition). Of the second: removing the ~109,000 separated pairs
  (~95–105 ms: unlinking each edge and swap-moving the last one ~20 ms,
  persistent-island unlinks ~17 ms, colour, wake-up and stop events ~15 ms,
  moving and freeing the pairs ~20 ms, the edge map ~5 ms). Freeing every
  pair's buffers and the island bookkeeping could go in bulk (compacting the
  edges once instead of swap-removing each) at the cost of the mirrored
  tables' incremental upkeep. Tilted cylinders and the other round pairs
  without a dedicated contact (cylinder against capsule, cone, convex)
  still use EPA.
* **Pile-ups stay compact once separated, so their median step is
  0.1–1.9 ms above what it was** (position iterations remove overlap
  without the velocity that used to scatter the bodies; the averages fell
  20–43%). Jolt's medians are lower for the sphere and box islands (4.1
  and 4.8 ms against 5.0 and 5.6 ms) and the sphere and capsule piles.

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
* **Scheduling the animators costs 0.5–0.8 ms**, bound by touching 5000
  runtimes and their strings (2026-12-09, `crowd_simulation_profile` with
  temporary scopes, setup 0.8 ms on a loaded machine): the ECS query and
  sort 0.08 ms, dropping runtimes of removed animators 0.1 ms, the
  scheduling loop 0.6 ms, then the walk that lists the stepping runtimes
  0.11 ms. In the loop, comparing each
  runtime's source path with its animator's (two scattered heap strings)
  costs ~0.25 ms: comparing only the lengths took the loop to 0.28–0.36 ms.
  Skipping the comparison needs to know the `Animator` did not change
  (per-component change ticks; the world's change log overflows with a
  crowd's bone edits). Two layouts measured worse or no better: boxing the
  runtimes in the map (small tree nodes, scattered runtimes) took setup
  from 0.48 to 1.47 ms (p50, five interleaved runs), and grouping the
  scheduled fields at the start of the runtime (`repr(C)`) changed it by
  5%, within the noise.
* **Extraction: 1.1 ms of skin palettes, 0.56 ms finding and checking the
  renderables, 0.58 ms writing the draws.** The palettes take a checked
  ECS lookup and two `Mat4` products per joint (120,000; affine products
  would halve the arithmetic). The cache check is a hash lookup and a full
  `MeshRenderer` comparison per entity (per-component change ticks would
  skip it). The palettes are bound by reading the joints' scattered
  `GlobalTransform`s, not by the arithmetic or the writes: computing them
  with affine (3×4) products measured the same (1.21–1.37 against
  1.29–1.33 ms, three interleaved runs each), and so did writing 48 instead
  of 64 bytes a joint (1.16 ms both, 2026-12-09). The draws are copied on the thread pool when every entity hits
  the cache, but reserving each palette slice stays serial (~60 ns an
  entity), and a crowd standing in place still extracts in full: its bone
  edits outnumber the change log's limit.
* **The render thread follows at ~4.5 ms**: once the simulation drops below
  it, it bounds the frame. Without the simulation beside it
  (`crowd_render_profile` in `crates/ember-runtime/tests/many_foxes.rs`,
  medians of three interleaved runs, 2026-12-09) preparing takes 2.46 ms:
  collecting the draws 1.18 ms (culling the deformed draws on the thread
  pool ~0.3 ms, preparing the 5000 draws one after the other ~0.6 ms) and
  the uploads 1.13 ms. The uploads are bound by the bus: the staging memory
  wgpu writes into is written at ~4.5 GB/s from one thread or from ten (a
  parallel copy, one staging view per thread since wgpu's write-only views
  cannot be shared, measured the same), so only fewer bytes help. Joint
  matrices are 48 bytes since 2026-12-09 (5.8 MB a frame, the uploads
  1.40 → 1.13 ms); 32 would need quaternion, translation and uniform scale
  (exact only for similarity transforms, so a second per-draw format for
  sheared or non-uniformly scaled palettes) or half floats for the linear
  part (an error of up to ~4·10⁻⁴ of the mesh's size: about a pixel on a
  character filling a 1080p screen). The draw data is 320 bytes a draw,
  all of it rewritten and uploaded for every deformed draw (1.6 MB). Preparing the draws
  on the thread pool saved 0.2 ms with the pool otherwise idle, but in the
  player the render thread's jobs queue behind the simulation's (rayon's
  pool is shared) and slowed the 1000-fox frame, so it was dropped.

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
  four-thread pool ~0.03 ms (waking a worker and the caller again: 0.31
  against 0.28 ms p50 measured around and inside `install`). A smaller pool
  is slower, not faster (2026-12-09, `traffic_step`, two runs each, p50 of
  `physics: step`: 4 threads 0.28 ms, 3 and 2 threads 0.33 ms, 1 thread
  0.41 ms), and the calling thread cannot run the step itself: rapier's
  parallel passes would then use the global pool. Ideas: keep the pool's
  workers spinning across back-to-back steps (rayon has no such setting), a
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
