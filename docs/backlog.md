# Open work from reviews and user tests

Findings that are known and not yet fixed, collected from the independent
feature reviews and the persona user tests (see `GameEngineDoc.md`,
"Quality process"). Fix an item, add its regression test, and delete it here.

## Persona scores (overall, 1–10)

| Persona | Round 1 | Round 2 | Round 3 | Round 4 |
|---------|---------|---------|---------|---------|
| Maya — indie developer (Unity) | 5 | 6 | 7 | 7 |
| Sam — beginner (Roblox/Scratch) | 4 | 6 | 6 | 6 |
| Priya — power user (Godot) | 3 | 5 | 6 | 6 |
| Kenji — level designer, 1366×768 laptop | – | 4 | 5 | 5 |
| Dmitri — technical artist (Unreal) | 3 | 4 | – | 5 |

Round 3 problems already fixed: Ctrl+Q without asking, Ctrl+S in a script
tab not saving the scene, empty `scene.current()` in editor play mode, Enter
accepting completions, multi-select tag edits, unclimbable blockout stairs,
viewport right-click on objects, snap step presets, Ctrl+C/Ctrl+X shortcuts,
script tabs not following moved files, Save as Prefab silently replacing a
file.

## Editor (from round-3 user tests)

* **Export:** the Windows player cross-built with MinGW starts under Wine
  (finds the `.pak`, creates the Vulkan device and the window) but
  Wine on the Xvfb test desktop shows a black window, so its picture has
  only been checked on Linux; check it on real Windows. macOS exports are
  tested with fake Mach-O players only.
* **Game UI tools:** handles inside rotated parents or on tilted
  world-space canvases (today those elements are edited in the inspector);
  the navmesh fill overlay is drawn without depth and tints walls in front
  of it (the outline lines are depth-tested).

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
* Asset previews render with the procedural sky and a fixed key light; a
  file changed outside the editor gets a new thumbnail on the next repaint
  (within about a second of activity), not while the editor is idle.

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

## Engine (from merged branches' own notes)

* Navigation: links are straight lines (no jump arcs), one navmesh per scene
  and agent size, carving rebakes tiles synchronously.
* Game UI: no dropdown, no right-to-left text, world-space canvases have no
  depth test.
* Rendering: equal-size shadow atlas tiles, no HDR LUTs, glTF samplers not
  imported.
* Particles: CPU simulation only (no collisions, trails, sub-emitters, soft
  depth fade or lighting). LOD: instant switches with hysteresis, no
  cross-fade.
* GPU: creating/destroying several Vulkan devices at once in one process
  can deadlock inside the NVIDIA driver (threads parked in
  `rt_mutex_schedule`). This was the intermittent `rpc_workflow` hang
  (reproduced with 4-10 copies of the test binary in parallel; fixed there
  by giving only the screenshot test a GPU). Other test binaries that open
  several `GpuContext::new_headless()` in parallel may still hit it; a
  process-wide lock around GPU context creation and teardown in
  `ember-renderer` would close it for good.
* Intermittent hang seen once in `crates/ember-runtime/tests/ui_render.rs`
  (`custom_fonts_render` spinning on the CPU while `clip_rects_cut_children`
  waited on a driver mutex) during a full workspace run under heavy load;
  passes alone and in repeated parallel runs. A process-wide lock around GPU
  device *creation* alone was tried (NVIDIA RTX 3080) and made
  `rpc_workflow` segfault in 2 of 5 parallel runs (0 of 8 without it), so it
  was not kept: creation and teardown would both have to be serialized, and
  teardown happens wherever the last `GpuContext` clone drops (public fields,
  no single owner).
