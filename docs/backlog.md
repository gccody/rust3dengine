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

## Persona scores, second campaign (overall, 1–10)

Six fresh testers per round, driving the shipped distribution package
(editor, Windows and Linux players) on private displays, without the source,
this file or earlier scores. A seventh fix wave followed round 3 and an
eighth followed round 4; the eighth has not been re-tested by personas.

| Persona | Round 1 | Round 2 | Round 3 | Round 4 |
|---------|---------|---------|---------|---------|
| Maya — indie developer (Unity, ships on Steam) | 6 | 6 | 6 | 6 |
| Sam — 15-year-old beginner (Roblox/Scratch) | 6 | 7 | 7 | 7 |
| Priya — power user (Godot) | 5 | 6 | 7 | 7 |
| Kenji — level designer, 1366×768 laptop | 5 | 6 | 7 | 7 |
| Dmitri — technical artist (Unreal) | 5 | 5 | 6 | 6 |
| Lena — gameplay programmer (C#/GDScript/Luau) | 6 | 7 | 6.5 | 7 |

What held the round-3 scores down, and the fix wave that followed it:
Steamworks and macOS export from Linux (Maya: now built), online play with
a friend (Sam, Maya: now built), closures/interfaces/generics and a test
framework (Lena: now built), debugger focus and signal provenance (Priya:
fixed), Alt+drag and extrude on a laptop window manager (Kenji: fixed),
scene-lit material previews, no animation preview, light units and no
lightmaps (Dmitri: now built).

What held the round-4 scores down, all addressed by the eighth wave:
signal handlers skipped when the emitter destroys itself, f-strings with
quoted keys, debugger header and Step Out, live watches, data assets and a
live state-machine view (Lena); prefab revert leaving dangling references,
Add Component ranking, profiler frames missing the simulation, bindable
plugin actions (Priya); Ctrl+Alt duplicate on a gizmo handle, Draw tool
sizes, parametric pillars, scatter density, restarts at the Play From Here
spot (Kenji); palette finding settings, panels restored in place, stale
export zips, Game view resolution presets, script-editor line shortcuts
(Maya); collider and visibility on piece roots, death causes, Disappearing
Platform and Spinner pieces, clicks into the game hitting Quit, doc viewer
links and layout (Sam); time-of-day slider, stale graph preview during
Play, absolute auto-exposure limits with a meter and false colour, light
defaults, twilight, lighting scenarios, dynamic GI presets, local view,
path following without code, shared effect assets, material functions and
layers, mesh painting and a retargeting window (Dmitri).

Still open after the eighth wave:

* Ecosystem items no fix wave can close: an asset store or marketplace,
  community plugins, one-click online publishing beyond itch.io (Sam
  compares with Roblox's Publish), block-based scripting for beginners.
* Steam: real Steam P2P networking and lobbies are only tested against the
  simulated Steam (no Steam client on the build machine); achievements,
  stats and cloud saves likewise.
* Multiplayer: no transport encryption and no headless dedicated server
  (the host always runs the full game); the starter template is not
  multiplayer-ready (its coins have no Network Sync); pausing play in the
  editor pauses the host, so client windows drop it after 10 s.
* macOS exports made on Linux or Windows run their scripts on the JIT: the
  native scripts library for macOS still has to be compiled on a Mac (the
  export dialog says so).
* itch.io API keys are stored in the project's ignored `.ember/itch_api_key`
  (user-only permissions), not the OS keyring.
* Debugger: with only "Pause on errors" armed (no breakpoint, no pending
  step), an error inside a function called through a script handle pauses at
  the caller's call line rather than inside the function.
* Spark has no optional/nullable type (`.valid()` covers entities only).
* VFX: an emitter whose module list differs from the classic one runs on the
  CPU only (the GPU path runs the classic list); the Fire and Smoke presets
  now use a Force module, so they stay on the CPU.
* Lightmaps: skinned meshes are lit dynamically only.
* Collider world-size editing (World size / radius / height rows) is GUI
  only; RPC clients set component values in local units.
* Dynamic GI: the probe volume relights with moving lights and gives
  off-screen bounce, but there is no camera-following, scrolling volume for
  very large or open worlds (the next step towards Lumen). Medium/High
  presets cost about 8.5–11 ms on the TPS demo (`docs/renderer.md`).
* The idle editor redraws continuously (`ControlFlow::Poll` and an
  unconditional redraw request in `gui/mod.rs`), using a full CPU core;
  `SceneRenderer::settling` now reports when another frame would still
  change the image, which an on-demand redraw could use.
* Under the vdesk private display, the editor window stays black until the
  first input event (a mouse move fixes it).
* `gui::search_panel::tests::find_in_files_results_follow_renames_and_edits`
  failed once under a heavily loaded full run and passed on reruns: it looks
  timing-sensitive.

## Look-dev UI (r6)

* GPU timings cover the pass groups, each shadow cascade, the local-light
  shadow atlas, the forward pass's draw groups and (opt-in) each opaque and
  transparent forward draw; shadow, prepass and outline draws are not timed
  one by one, and a draw's time ranks it rather than measuring it alone
  (the GPU overlaps draws).

## Gameplay services (independent review)

Remaining after the r4-gameplay fixes:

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

* Rendering: the mesh simplifier stops near 40% of the triangles on
  tps_demo's hard-edged meshes (2.8 vertices per triangle), so its models
  generate two levels. Measured 2026-12-10 (`tps_demo::lod_triangle_report`,
  519 meshes over 1,000 triangles, 2.02 M triangles; LOD1/LOD2 at
  `lod_reduction` 0.5): as shipped 51% / 35% (282 meshes stop above 30%).
  Borders are not the limit, UV seams are: welding normal-only seams at
  10/30/45/60° reaches 35/35/34/32%, and ignoring every seam (UVs too) 50% /
  26%. Rendered at 1280x720, both the 60° weld and the seam-blind version
  visibly change the far truss (chord silhouettes and shading), so the
  simplifier is unchanged. A sloppy (vertex-clustering) simplifier would
  damage far levels at least as much; what is left is attribute-aware
  collapse that lets UV seams move with bounded texture stretch.
* Rendering, per-face cost: a capture face costs ~0.65 ms of CPU on tps_demo
  (culling the draws in range of its capture point for its own view,
  recording ~0.26 ms, wgpu's
  validation in `finish` ~0.49 ms, submitting ~0.11 ms). Dynamic
  irradiance volumes' surface captures no longer pay it per face (64
  probes per pass, ~0.2 ms of CPU per probe); their GPU vertex work
  dropped from ~0.75 to ~0.43 ms per probe with capture LOD on tps_demo. The
  draws already skip redundant pipeline, material and buffer changes, so
  fewer commands means fewer draws or render bundles. Bundles are not
  validated once in wgpu 30: executing one still costs `finish` about 40%
  of the same draws issued directly (`cargo test --release -p
  ember-renderer --test bundle_cost -- --ignored --nocapture`, 2026-12-09,
  1000 draws with a material switch each: record + finish + submit 0.18 ms
  direct, 0.075 ms from a bundle, building the bundle 0.14 ms; 4000 draws
  0.65 / 0.24 / 0.54 ms). One bundle of every static draw would lose the
  per-face culling and save little; a bundle per face of that face's static
  draws, kept across frames while the probe and the static draws' instance
  slots stay put, would cut those commands by about 60% (an estimated
  0.4 ms of a face) for `Realtime` reflection probes only (a relight
  captures each probe's surfaces once, at a new position). It needs the capture's
  instance slots of static draws to stay put while dynamic draws change
  (today a face's instance list is rebuilt from its sorted visible list
  whenever that changes, `merge_batches` in `renderer/passes.rs`, so a
  moving draw entering the face shifts the static draws' slots). A coarser culling of the 90° view is
  the other lever, and helps surface captures too. Lights and shadow tiles are
  chosen around the capture point for all six faces on purpose (the faces
  share the tiles' depth; per-face light culling would save GPU light
  loops, not CPU). `OnChange` probes see only edits inside the probe's box
  (any despawn counts).
* Dynamic irradiance volumes: surface captures are batched (64 probes per
  render pass), packed in three words per texel and saved with the bake
  (`.surfaces`), and sun shadows use the bake's cascades. Left: (1) a
  surface capture is GPU vertex work, ~0.43 ms per probe on tps_demo with
  capture LOD (~0.75 ms before; overdraw outside a tile measured as
  nothing), so `Realtime` refreshes still cost ~1.2 ms of frame per
  probe; only drawing less helps (a shorter capture distance than the
  camera's far plane); (2) where a probe's own sun cascade does not reach
  a texel from the box's centre a coarser one stands in (2.8% on one probe
  of the test room); a volume much larger than the shadow distance would
  need cascade sets per probe cluster to match the bake everywhere; (3)
  the `.surfaces` file is uncompressed (65 MB for tps_demo, 18 KiB per
  probe at 16²).
* Area light shadows (2026-12-09) are PCSS from one view per face, strips
  from up to 4 views along their length (within 0.07 of ray casting in
  `tests/lighting.rs`). Deliberate limits: penumbrae are clamped to 24
  atlas texels per axis (a 16-tap kernel shows its taps beyond), and
  points more than 75° off the normal stay unshadowed (the tile is a 150°
  perspective view; wider wastes its resolution at the rim, and the light
  is at a quarter there). Hard contact shadows are correct (PCSS hardens
  them as real ones do).
* Custom shaders (r6): WGSL hooks only (no node graph, by design).
* Particles: trails are expanded on the CPU (in parallel since 2026-12-09:
  0.58 ms per 32k points, 11.7 ms at the 2¹⁹-point cap, memory bound).
  GPU expansion would upload 36 instead of 152 bytes a point and save about
  0.8 ms per 32k points. That is worth it only for scenes with tens of
  thousands of trail points (see renderer.md, *Trails*).

## Godot comparison (`projects/brackeys3d`, 2026-12-04)

The port of Brackeys' Godot tutorial first ran at 1.36 ms per frame against
Godot 4.3's 0.89 ms on the same flythrough (RTX 3080, 1280×720). After the
frame-time work it runs at 0.829 ms against Godot's 0.873 ms (Ember measured
again 2026-12-10, Godot on 2026-12-05; see the project README). Gaps it showed:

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
  the submission lock. An opt-in "pipelined present" mode was weighed
  (2026-12-09) and not built: it splits `Renderer::record` into an
  offscreen and an output command buffer and moves the present one frame
  later on the player's submit thread, for at most the ~0.2 ms GPU idle per
  frame, only on compositors without explicit sync (every current desktop
  compositor named above has it; cage is the one measured here), and adds a
  frame of input latency where it helps. Worth revisiting only if a desktop
  without explicit sync shows it, or wgpu stops holding the lock.

## Physics comparison (`projects/physics_tests`, 2026-12-07)

The port of Godot's 3D physics tests compares rapier with Jolt (see the
project README). The fixed problems are listed there; still open:

* **The first steps of a pile-up are still slower than Jolt's for three of
  the five shapes of the sixteen piles** (worst step: capsules 274, convex
  415, spheres 262 ms against Jolt's 165, 317, 126 ms; boxes level at 353
  against 350, cylinders faster at 290 against 330; Ember's GPU benchmark of
  2026-12-10 against Jolt's of 2026-12-07; Ember was at 298–1364 ms then).
  Measured on 500 cylinders spawned into a 0.2 m cube (`first_steps_of_a_pile_up`, 2026-12-10, load 2–5) the
  first two steps take ~115 and ~60 ms. What is left of the first step on
  20 threads (`pile_up_profile` in `third_party/rapier3d/tests`): the solve
  (~43 ms: assembly 10, velocity resolution 32) and the narrow phase
  (~31 ms: the parallel contact update ~11, registering the ~125,000 new
  pairs ~8.5, applying the begin-touch transitions ~14). Of the second: the
  narrow phase (~30 ms), mostly removing the ~109,000 separated pairs in
  bulk (~24 ms: moving the ~16,000 remaining edges and freeing the others on
  the thread pool ~15, finding the edges ~4, the in-order loop of island
  unlinks, wake-ups, colour masks and stop events ~5, ~12 with collision
  events, which are a lock, a push and a cache miss each). The loop is
  serial because islands and events must follow the event order.
  - *The solve.* Dense islands are solved in blocks of body groups, 61
    stages a pass instead of 553 colours and a serial tail (see
    `third_party/README.md`); the velocity resolution takes 108, 39 and
    32 ms on 1, 4 and 20 threads (2026-12-10; 106, 47 and 43 with colours).
    It is bound by memory bandwidth again (~31 GB/s): 31,237 SIMD chunks of
    2,240 bytes in five arrays split by access pattern, ~24 KB read a chunk
    a step. On one thread the block layout adds ~7 ms of assembly (22 →
    30 ms), and the cylinders' second step, which also uses blocks, solves
    in 12.9 ms there against 8.2 with colours (44 against 46 ms a step on
    20 threads). Settled piles never use blocks but pay ~0.04 ms a step for
    the checks (fetching each contact's bodies to find one in 16 contacts or
    more). Not tried, each estimated at 2% of the traffic or less, or
    changing the results: half-precision twist distances, variable-length
    point slots (the pile's chunks are all full), merging the warm start
    into the first solve (changes the Gauss–Seidel order), moving the
    restitution seeds and manifold ids further out, and deriving the
    second body's angular Jacobian from the first's. Gathering the bodies'
    mass properties instead of storing them cost small steps more than it
    saved here.
  - *The contact update.* The parallel update of the new pairs takes ~11 ms
    on 20 threads and ~51 on one (2026-12-10); transparent huge pages for
    its buffers made no difference. Registering the pairs (serial, in event
    order) fell from ~20 to ~8.5 ms once the contact graph's edges are
    reserved once and faulted in on the thread pool.
  - *Begin-touch transitions.* ~14 ms (2026-12-10, 20 threads): the sort
    ~1 ms, the serial loop 8.5–10 and the deferred colouring ~3.5 (~6
    before it picked the colours from the bodies' masks alone and wrote
    them in edge order). Gathering each transition's read-only inputs on the
    thread pool, skipping wake-ups that are no-ops and linking islands
    through redirects instead of reading each body's island took the phase
    only from 18.3 to 17.0 ms (2026-12-09), so it was not kept. With island
    links, wake-ups and colouring all skipped the loop still takes ~5 ms: a
    collision event per transition (a lock and a push) and the write of each
    pair's event state, a cache miss each; the links cost ~4 ms.
  - *Round pairs.* Overlaps through a cuboid's or cylinder's flat face and
    crossing cylinder sides are exact now (see `third_party/README.md`).
    Rims against sides, edges and deep tangles still use EPA: 2,105 calls a
    step in the 50 steps after the pile's first, ~8 µs each (~18 ms of thread
    time a step), against none for boxes and capsules. Rim against rim has no
    closed form; an iterative exact contact would have to beat EPA's
    convergence on the round side.
* **Pile-ups stay compact once separated, so their median step is 0.1–1.9 ms
  above what it was** (position iterations remove overlap without the
  velocity that used to scatter the bodies; the averages fell 20–43%). Jolt's
  medians are lower for the sphere and box islands (4.1 and 4.8 ms against
  4.9 and 5.3 ms, 2026-12-10) and the sphere and capsule piles (0.67 and
  1.14 ms against 1.01 and 1.28). A settled islands step
  (`pile_up_profile` with `PILEUP_PILES=16 PILEUP_BODIES=200 PILEUP_SKIP=60
  PILEUP_EVENTS=1`, 2026-12-09, loaded machine; `islands_step_profile` in
  `crates/ember-runtime/tests/physics_tests.rs` gives the engine's side) takes
  for the boxes ~3.4 ms in rapier: collision detection ~1.3 (broad phase 0.5,
  narrow phase 0.7, 8,800 touching pairs), the solve ~1.6 (velocity
  resolution ~1.3) and the update ~0.2; the engine adds the write-back
  (~0.5 ms for 3,200 bodies, 0.4 of it the bodies' components). The contact-force
  events every Ember collider asks for cost ~0.3 ms of it until they were
  read on the thread pool (`third_party/README.md`; stage medians of the
  islands 3–7% lower, the spheres' within the noise). Spheres take ~2.3 ms
  (6,100 pairs). Ideas not tried: a resting-contact shortcut in the narrow
  phase (most pairs barely move), fewer solver stages for small settled
  islands.
* **Spawning the 20,000 boxes of the broadphase test got ~8% slower over
  2026-12-08/10** (script time of `broadphase/add`: 79 ms at e5dea4f, 85 ms
  at 43b7bf5, medians of three interleaved player runs of that test alone;
  the README's 69.3 ms of 2026-12-09 did not reproduce on either build).
  Not bisected: single runs at intermediate merges spread 83–87 ms, so the
  ~6 ms step is within one run's noise (0.3 µs a spawned entity; a
  suspect is bookkeeping added per edit since, such as the world's content
  log). A headless `benchmark_stages` run with `PHYSICS_TESTS_TICKS` small,
  repeated per merge, would pin it down.

## Bevy comparison (`projects/many_foxes`, 2026-12-07)

The port of Bevy's `many_foxes` stress test compares skeletal animation and
skinning throughput with Bevy 0.20.1 (see the project README). The fixed
problems are listed there.

Ember is faster at both sizes (1.28 against 3.26 ms with 1000 foxes,
6.44 against 11.54 ms with 5000; Ember measured again 2026-12-10, Bevy on
2026-12-07). Its 5000-fox frame was extraction (2.3 ms) plus the simulation
(6.0 ms), which hid the render thread (4.7 ms), on 2026-12-08 (player
profile, ten cores, 8.90 ms a frame); extraction has since dropped to
~1.3 ms and the simulation to ~4.6 ms (headless profiles), and the frame
to 6.44 ms. What remains of those:

* **The crowd simulation is bound by memory traffic** (2026-12-09,
  `crowd_simulation_profile`, 5000 foxes, p50 on a loaded machine: 4.61 ms
  for the simulation, of which pose writes 1.06, sampling 0.95, the
  transform pass 0.97 + 0.78 and scheduling 0.48). The pose writes visit the
  140,000 `Transform`s in ECS order, find each bone's slot and read its
  48-byte pose slot; the transform pass reads each local transform through
  its ECS handle while multiplying and stores the 140,000 results in ECS
  order through its slot table. Writing the poses while sampling (the pose
  still in cache) or storing the world transforms as they are computed needs
  mutable access to components by handle from many threads, which hecs
  offers only unsafely; collecting `&mut` references in slot order instead
  is a sequential scatter of 100,000–140,000 handles a frame, about what it
  would save. Measured and dropped (2026-12-09, interleaved runs): a cheaper
  slerp (normalized lerp for every rotation) changed sampling by 2%, within
  the noise: sampling is bound by reading each fox's own state (player,
  pose, bone lists; not reading the bone lists took 18% off it), not by the
  rotation arithmetic; skipping the map `retain` of removed
  animators when none was removed saved nothing measurable. Not tried:
  quantised tracks (the clip is shared by every fox and stays in cache),
  dropping the id check of the pose writes' slot table while no raw ECS
  access happened (16 of ~170 bytes read per bone).
* **Extraction: 0.98 ms of skin palettes, 0.26 ms of kept draws** (5000
  foxes, `crowd_render_profile`, medians of three interleaved runs on a
  loaded machine, 2026-12-09; it was 2.45 ms in all before the kept draw
  list followed the content log). The palettes are bound by memory traffic,
  not by the arithmetic or the writes: affine (3×4) products measured the
  same (1.21–1.37 against 1.29–1.33 ms), and so did writing 48 instead of
  64 bytes a joint (1.16 ms both). Reading the joints from the transform
  pass's packed depth-first array (`GlobalPass::worlds`, a slot cached per
  joint and checked against its id) instead of the ECS was measured and
  dropped: 0.921 against 0.946 ms with 5000 foxes, 0.113 against 0.098 ms
  with 1000 (five interleaved runs each). The kept draws are a serial pass
  over the 5000 moved entities (~50 ns each: each one's 480-byte draw and
  its skin job are cache misses); reading their matrices on the thread pool
  first measured the same (0.283 against 0.284 ms). Writing the draws in
  parallel needs the list split at entity boundaries (holes are refilled
  out of order). The renderer's draw collection rose 0.11 ms with it (1.13
  → 1.24 ms): a kept list whose every draw moved goes through its reuse
  path, merging 5000 changed with 5000 volatile indices; reporting such a
  frame as a new list measured within the noise, so it was not kept.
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
ahead on every stage except one number:

* **Godot's median traffic step is lower** (0.37 against 0.45 ms in the
  GPU benchmark, Ember's measured again on 2026-12-10 and Godot's from
  2026-12-08; Ember's average is lower, 0.45 against 0.50, because Godot's
  steps spike). Batched wheel casts and smaller narrow-phase blocks took
  Ember's headless step from 0.47 to 0.41 ms (`traffic_step` in
  `crates/ember-runtime/tests/truck_town.rs`, which prints the profiler's
  breakdown) and its GPU benchmark median from 0.49 to 0.45 ms.
  What is left: rapier 0.15 ms (narrow phase ~0.09 ms: each car's box
  against the town's meshes, ~2.2 triangles and 0.5 contact points per
  car–mesh pair, ~0.8 µs a pair since the cheaper box–triangle tests of
  `third_party/README.md`, which took 15% off a pair but rapier's step only
  from 0.154 to 0.151 ms; 70% of the triangles stop at the box's face axes,
  16% at the triangle's normal, 8% at the edge axes, 5% are clipped; solver
  ~0.06 ms with its stage barriers on four threads), the write-back 0.08 ms (bodies 0.03, wheels 0.02,
  transforms 0.02; writing the bodies' components in place instead of
  inserting them measured the same), the vehicle update 0.08 ms (casts
  ~0.05, the impulses 0.02), the sync 0.04 ms, and handing the step to the
  four-thread pool ~0.03 ms (waking a worker and the caller again: 0.31
  against 0.28 ms p50 measured around and inside `install`). A smaller pool
  is slower, not faster (2026-12-09, `traffic_step`, two runs each, p50 of
  `physics: step`: 4 threads 0.28 ms, 3 and 2 threads 0.33 ms, 1 thread
  0.41 ms), and the calling thread cannot run the step itself: rapier's
  parallel passes would then use the global pool. Idea: keep the pool's
  workers spinning across back-to-back steps (rayon has no such setting).
  Measured again on 2026-12-09: sync 0.042 ms (bodies 0.015, vehicles 0.016),
  write-back 0.086 ms (bodies 0.030, wheels 0.019, transforms 0.027), the
  same. (The ~1.5 ms `sim: frame end` of `traffic_step` is the silent mock
  audio backend mixing a block of the cars' engine voices each frame, ~1 ms;
  with a device that runs on the audio thread, and the voices' own update
  takes 0.013 ms.)
