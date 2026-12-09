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
  pause menu, quits) but has not been run on real Windows. macOS exports are
  tested with fake Mach-O players only; packages carry no macOS player
  unless built on a Mac. Packages are built for the host OS only (no
  Windows-hosted editor package cross-built from Linux). Stripped `dist`
  players have no symbol names, so crash-report backtraces show addresses
  (the panic message and source location remain). `ember-player --version`
  prints nothing on Windows release builds (GUI subsystem, no console;
  attaching to the parent console needs unsafe Win32 calls); the log file
  and the export dialog show the build instead.
* **Game UI tools:** handles inside rotated parents or on tilted
  world-space canvases (today those elements are edited in the inspector);
  the navmesh fill overlay is drawn without depth and tints walls in front
  of it (the outline lines are depth-tested).

## Editor input (round-5 follow-ups)

* Editor preferences (keymap, external script editor, recent projects) are
  GUI-only: RPC cannot read or change them (they are per-user settings, not
  project state, like the other preferences).
* The documentation window renders a Markdown subset: headings, paragraphs,
  lists, code blocks, quotes, tables and links; images are not drawn (they
  appear as a link to the image file).
* The external script editor is a command template with presets; installed
  editors are not detected, and the editor does not learn when the external
  program saves (the file watcher reloads clean script tabs).
* Debug Pause takes its key from a running game even when it is a plain
  letter (only the debugger's keys reach the editor while the game has the
  input); the shortcut editor does not warn about binding it to one.
* A running editor saves its whole preferences file, so a recent project
  removed in another editor's launcher comes back when the first editor
  saves (the launcher itself now writes only the recent list).

## Materials and import (r5)

* Import copies glTF/GLB, images, HDRIs, audio and scripts; there is no
  FBX/OBJ conversion, and the Import dialog uses its own file browser (no
  native file dialog). Dropping a folder on the window opens the dialog on
  it instead of importing it recursively.
* Material slots address a node's primitives by index; a model whose
  primitive order changes on re-export keeps the old assignment.
* LOD levels use the slot of the finest level's primitive with the same
  glTF material; a level with materials of its own (e.g. `lod_rock.glb`,
  one material per level) keeps the model's materials, not the extracted
  assets of those materials.
* An HDRI preview is still filtered for image-based lighting on the UI
  thread (a GPU pass, after the worker decoded the file); previewing many
  different HDRIs in a row filters each one once.
* Import settings (r6): processed geometry (normals, optimisation,
  generated levels of detail) is cached in `.ember/cache/geometry`, but the
  first load after an import or a settings change still processes it on the
  calling thread, which is the UI thread for synchronous loads (editor
  viewport, previews): about 1 s for 125k triangles, 5.6 s for 500k and
  11 s for 1M with optimisation and four levels, during which the editor
  freezes. Exported games (packed bundles) have no cache and process on
  every load; baking the processed geometry into the bundle at export would
  fix that. Saving model settings rewrites the `Lod` of instances in the
  open scene only; other scenes and prefab files keep their components
  (missing levels draw the next finer one, new levels stay unused) until
  saved with the scene open or placed again. No GPU texture compression and
  no per-texture filter/wrap (samplers are per material); textures embedded
  in a GLB follow the model's slots, and external `.gltf` images ignore the
  `mipmaps` setting inside the model.
* Asset previews render with the procedural sky and a fixed key light; a
  file changed outside the editor gets a new thumbnail on the next repaint
  (within about a second of activity), not while the editor is idle.

## Look-dev UI (r6)

* A material dropped on a model in the viewport goes onto the mesh entity
  under the cursor (all of its primitives); assigning one primitive's slot
  still goes through the inspector's material slots.
* Scene Settings "Paste settings" reads the editor's own clipboard (what
  "Copy settings" put there in this session); the copy also goes to the
  system clipboard, but text copied elsewhere is not read.
* GPU pass timings are per pass group (seven groups), not per draw or per
  shadow cascade; draw calls count mesh draws only. The marker-pass
  fallback for devices without timestamps inside encoders (Metal) is
  exercised on Vulkan by forcing it; it has not been run on a Mac.

## Lighting (r6 review)

* Screen-space reflections read a history captured after the volumetric fog
  composite, so reflections seen through fog are fogged twice (slightly too
  hazy). Capturing before the fog needs the forward pass split into an
  opaque pass and a fog composite.
* An irradiance bake re-renders the shadow maps for every cube face (the
  sun's cascades are fitted to each face's view). Steps now end between
  faces, so the editor stays within its budget per face, but scenes with
  many shadowed lights still bake slowly; one set of view-independent
  shadow maps per bake (or per probe) would make the faces cheap.

## Gameplay services (independent review)

Remaining after the r4-gameplay fixes:

* Editor: no input-action editor; RPC cannot rebind actions or seed save
  slots (`save.write`).
* Per-player device assignment and per-player action instances (actions
  merge every pad, so local co-op must use raw `gamepad.*`).
* Structured save values (arrays, maps, structs); cloud/platform save hooks.
* Input modifiers: invert, sensitivity, response curves, an input buffer.
* Display: monitor choice and render scale; text fields do not draw the IME
  composition (scripts can read `input.composition()`); no minidumps or GPU
  info in crash reports.
* A real IME test (an input method under `vdesk`); the player's IME policy
  is unit-tested through `text_input::ImeApplier` only.
* Re-baselining lifts every control that was held before the change, so a
  bounce of such a control within the very frame of the change is not a
  press (no release is reported either).
* A rebinding document over 64 KiB (hundreds of actions with many bindings
  each) cannot be stored by `prefs.save_settings` (it fails and stores
  nothing); it would need splitting over several preference keys.
* `save.exists()` is optimistic while a slot's first background commit is
  queued (true until the failure is reported).
* Plain `cargo build --release` binaries still embed build-machine paths
  (crash reports scrub them at run time); `tools/build_dist.py` remaps them,
  stable cargo has no per-profile path trimming.

## Beginner gameplay (r6 notes)

* "The lava never fires" had two real causes, both now reported (inspector
  in red, play-start console line, `triggers.check`): a trigger whose top is
  within a character controller's 2 cm skin of the floor (flush or sunk; a
  thin slab sticking out of the floor fires, only about 0.2 m of travel
  later than a thick one), and a hazard or pickup waiting for a tag nobody
  carries. The checks work on world-space bounding boxes: exact for
  upright boxes, conservative for rotated or round colliders; "buried" is
  only reported more than 2 cm inside an axis-aligned solid box. **Make it
  reach up** stretches upright box triggers only (turned around Y is fine).
  A floor made of a mesh collider is not seen by the checks.
* The tag checks know the tags of the open world, the project's prefabs
  and literal `add_tag("…")` calls of its scripts; a tag built at run time
  from strings gives a warning that can be ignored. The play-mode hint of
  the Hazard and Collectible templates is printed once per hazard or pickup
  (the console's Collapse groups them).
* The script checker's name and tag warnings read the project at most once
  per editor write or every 5 seconds (files changed by other programs are
  seen after that). Names built from strings at run time and glTF node
  names of models spawned by a computed path give a warning that can be
  ignored.
* A character model on a rolling ball rolls with it; the Character
  animation script is meant for character controllers (it reads a rigid
  body's velocity but does not counter its spin).
* The console's "Playing …" line is per voice start: a sound that starts
  and finishes within one editor frame (under ~16 ms) is not reported.

## Engine (from merged branches' own notes)

* Navigation: links are straight lines (no jump arcs), one navmesh per scene
  and agent size, carving rebakes tiles synchronously.
* Game UI: no dropdown, no right-to-left text, world-space canvases have no
  depth test.
* Rendering: equal-size shadow atlas tiles, no HDR LUTs, glTF samplers not
  imported. Reflection probes are static captures (they refresh on load,
  when moved and on *Bake Reflection Probes*, not when their surroundings
  change; at most 4 per frame; captures use the main camera's culling and
  LOD); screen-space reflections only cover what is on screen. Irradiance
  volumes are static bakes (no dynamic GI); area lights cast no shadows and
  use representative-point specular, not LTC. Lit particles take
  no local-light shadows. Outlines need closed, opaque meshes. Depth of field
  assumes metres.
* Custom shaders (r6): WGSL hooks only (no node graph); no loops, no extra
  bindings or textures beyond the material's five; the overdraw and wireframe
  debug views ignore `vertex` displacement. Decals: opaque and masked surfaces
  only, colour and normals only (no roughness/metallic/emission), a colour
  texture plus a normal map rather than a full material asset; they project
  onto everything in the box, moving objects included.
* Particles: CPU simulation only; no collisions or sub-emitters. Trails are
  CPU-expanded strips (at most 2¹⁹ points per frame); mesh particles are one
  draw per particle (batched by the renderer, not GPU-instanced from the
  simulation): about 1 ms of CPU per thousand, so at most 10 000 are drawn
  per emitter and the inspector warns above 2 000; GPU instancing straight
  from the particle buffer would lift this. Custom shader pipelines build on
  worker threads, so a material can show the built-in shading for its first
  frames. LOD: instant switches with hysteresis, no cross-fade.
* GPU: creating/destroying several Vulkan devices at once in one process
  can deadlock inside the NVIDIA driver (threads parked in
  `rt_mutex_schedule`). This was the intermittent `rpc_workflow` hang
  (reproduced with 4-10 copies of the test binary in parallel; fixed there
  by giving only the screenshot test a GPU). Other test binaries that open
  several `GpuContext::new_headless()` in parallel may still hit it; a
  process-wide lock around GPU context creation and teardown in
  `ember-renderer` would close it for good.
* `ui_render` hung twice in full workspace runs (two tests parked in the
  driver while creating their own devices in parallel); it and
  `lod_particles` now share one device per test binary, like the renderer's
  own tests. A process-wide lock around GPU device *creation* alone was
  tried (NVIDIA RTX 3080) and made `rpc_workflow` segfault in 2 of 5
  parallel runs, so it was not kept: creation and teardown would both have
  to be serialized, and teardown happens wherever the last `GpuContext`
  clone drops (public fields, no single owner). Test binaries that still
  create a device per test (`animation`, `scenes`: one GPU test each) are
  safe as long as they keep a single GPU test.

## Godot comparison (`projects/brackeys3d`, 2026-12-04)

The port of Brackeys' Godot tutorial first ran at 1.36 ms per frame against
Godot 4.3's 0.89 ms on the same flythrough (RTX 3080, 1280×720). After the
frame-time work it runs at 0.834 ms against Godot's 0.873 ms (2026-12-05; see
the project README). Gaps it showed:

* **No control over the HDRI sun in ambient light.** With a directional
  light, `max_radiance` is always 20, so a scene cannot keep the sky's warm
  bounce the way Godot does. The port fakes it with `sky_tint`, which also
  tints the visible sky. Expose the clamp (or a separate ambient tint) in
  the environment settings.
* **Shadow casting ignores back-face culling.** Open-topped meshes (the kit's
  ceiling tiles) shadow the floor below them. Godot culls back faces in
  the shadow pass unless a mesh is set to double-sided shadows. Ember's
  behaviour is more correct, but there is no per-renderer "single-sided
  shadows" option for ported content.
* **Wayland presentation adds ~0.23 ms per frame** with vsync off (1.07 ms
  versus 0.834 ms through X11 in a wlroots compositor).
* **No inline collision geometry.** There are no convex-point or
  triangle-list collider shapes; the converter writes a `.glb` for Godot's
  `ConcavePolygonShape3D`.

## Physics comparison (`projects/physics_tests`, 2026-12-07)

The port of Godot's 3D physics tests compares rapier with Jolt (see the
project README). The fixed problems are listed there; still open:

* **One spawned, despawned, hidden or deactivated mesh re-extracts every
  draw.** Idle and moving entities only cost their own draws now (20,000
  resting boxes: 0.96 ms a frame, was 8.7 ms), but an entity that starts or
  stops being drawn changes the retained draw list's layout, and
  `SceneRenderer::extract` and the renderer then rebuild everything, as
  every frame did before (~9 ms for the 20,000 boxes). Splicing the list
  (or leaving holes the renderer skips) would make such frames cost what
  they change.
* **Pile-ups separate more slowly than in Jolt, and every slow step solves
  ~300,000 contacts.** One step after the sixteen sphere piles of "Contact
  Islands" spawn, Jolt has 88,500 of 318,400 overlapping pairs left; rapier
  keeps all of them for three steps (velocity-based correction capped at
  3 m/s) and takes a dozen to separate them, at 130–160 ms a step against
  Jolt's 20 ms. That keeps the contact stages' averages 1.1–2× above
  Jolt's. A Jolt-like contact response (damping ratio 2, 50 m/s cap)
  separates as fast but flings boxes of the 500-box pile off the 100 m
  plane; four stabilisation iterations stop that but double the solver
  passes. What
  would close it: a position-based depenetration pass (as in Jolt), or
  pushing overlapping spawns apart before their first step.
* **The first step of a pile-up is still slower than Jolt's for cylinders
  and for the sixteen piles** (526 ms against 311 ms for 500 cylinders,
  289–1345 ms against 126–330 ms for the islands). It is creating ~300,000
  pairs: rapier's narrow phase (EPA on round shapes: ~12 µs a cylinder pair),
  applying the begin-touch transitions serially (~90 ms) and the first
  solve. Ideas: a faster EPA or a cylinder-specific contact, and a parallel
  transition apply.
* **Jolt puts the 20,000 floating boxes to sleep sooner** (its median add
  step is 0.01 ms against Ember's 6.0 ms), and an idle step with every body
  asleep costs 0.03 ms against 0.01 ms.

## Bevy comparison (`projects/many_foxes`, 2026-12-07)

The port of Bevy's `many_foxes` stress test compares skeletal animation and
skinning throughput with Bevy 0.20.1 (see the project README). The fixed
problems are listed there.

Ember is now faster at both sizes (1.74 against 3.26 ms with 1000 foxes,
10.85 against 11.54 ms with 5000). What remains of its 5000-fox frame:

* **The full transform pass is memory bound at ~2.5 ms** for 140,000
  entities on ten cores: it streams the local transforms into a buffer, the
  products into another and those into the components. Fusing the gather
  into the per-subtree multiplication would drop one buffer.
* **Clip sampling costs ~2.3 ms on the thread pool** (100,000 bones,
  ~150 ns a channel): every channel binary-searches its keyframes and goes
  through a width-generic scratch buffer. Remembering each playback's last
  key and specialised translation/rotation/scale paths would cut it.
* **Animated crowds still extract every draw each frame**
  (~1.1 ms of the 5000 foxes' 2.5 ms extraction is a serial loop copying
  each cached 480-byte `DrawItem` and reserving its palette slice). Their
  bone edits outnumber the change-log limit (a quarter of the drawn
  entities), so the retained path that idle scenes take falls back to the
  full one; and skinned draws are re-extracted anyway, as volatile. Reading
  only the renderers' own edits from the log (bones reach a draw through
  its palette, not its `DrawItem`) and copying unchanged draws on the
  thread pool would leave the palettes as the per-frame cost.
* **Missing features met while porting:** no flat ambient light (a dim
  procedural sky stands in) and no TonyMcMapface tonemapper (AgX is used).

## Godot vehicle comparison (`projects/truck_town`, 2026-12-08)

The port of Godot's Truck Town demo compares raycast vehicles, joints and
rendering with Godot 4.7.2 and Jolt (see the project README). Ember is
ahead on every stage except two numbers:

* **Godot's median traffic step is lower** (0.37 against 0.49 ms; the
  averages are level at 0.50 and 0.49 because Godot's steps spike). Of
  Ember's step, the wheel casts take 0.13 ms (about 1 µs a ray into the
  town's triangle mesh), rapier 0.19 ms, the write-back 0.09 ms (the
  global transforms of 64 car subtrees) and the sync 0.05 ms.
* **Spawning a trailer or tow truck** takes 0.53–0.59 ms against Godot's
  0.36–0.42 ms (prefab instancing plus building the joints and wheels).
* **Missing features met while porting:** decals have no cull mask (the
  cars' blob shadows also darken their own wheels), and glTF
  `EXT_texture_webp` and `OMI_physics_shape` are not imported (the port's
  `tools/make_assets.py` converts the textures to JPEG and splits the
  collision shapes into their own file).

## OpenGL rendering (portability audit, 2026-12-08)

The renderer starts on wgpu's OpenGL backend and passes every shader
translation check (`src/shader_portability.rs`); sky, image-based and
direct lighting and shadows render as on Vulkan. 17 renderer tests still
fail there (llvmpipe GL, `WGPU_BACKEND=gl`; all pass on lavapipe Vulkan):

* **MSAA frames come out black** (decals, outlines, particles, the
  everything-on scene).
* **Reflection probes**: captures are copied from the filtered cubes into
  the probe atlas, and wgpu's GL backend cannot copy cube maps (a cube
  read back to a buffer is all zero too).
* **Volumetric fog** (3D storage textures) renders nothing.
* Custom-shader readbacks, soft particles.
* **NVIDIA's OpenGL driver is skipped.** wgpu asks it for a GL 3.3 core
  context, which reports no cube-map arrays. Adapter selection skips it
  with that reason, and the Vulkan adapter of the same GPU is used.
  Running on it would need wgpu to request a 4.x context.
