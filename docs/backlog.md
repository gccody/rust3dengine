# Open work from reviews and user tests

Findings that are known and not yet fixed, collected from the independent
feature reviews and the persona user tests (see `GameEngineDoc.md`,
"Quality process"). Fix an item, add its regression test, and delete it here.

## Persona scores (overall, 1–10)

| Persona | Round 1 | Round 2 | Round 3 |
|---------|---------|---------|---------|
| Maya — indie developer (Unity) | 5 | 6 | 7 |
| Sam — beginner (Roblox/Scratch) | 4 | 6 | 6 |
| Priya — power user (Godot) | 3 | 5 | 6 |
| Kenji — level designer, 1366×768 laptop | – | 4 | 5 |
| Dmitri — technical artist (Unreal) | 3 | 4 | not run in round 3 |

Round 3 problems already fixed: Ctrl+Q without asking, Ctrl+S in a script
tab not saving the scene, empty `scene.current()` in editor play mode, Enter
accepting completions, multi-select tag edits, unclimbable blockout stairs,
viewport right-click on objects, snap step presets, Ctrl+C/Ctrl+X shortcuts,
script tabs not following moved files, Save as Prefab silently replacing a
file.

## Editor (from round-3 user tests)

* **Debugger:** breakpoints, stepping, locals/watch, a clickable and copyable
  call stack (Priya).
* **Export:** the Windows player cross-built with MinGW starts under Wine
  (finds the `.pak`, creates the Vulkan device and the window) but
  Wine on the Xvfb test desktop shows a black window, so its picture has
  only been checked on Linux; check it on real Windows. macOS exports are
  tested with fake Mach-O players only.
* **Game UI tools:** handles inside rotated parents or on tilted
  world-space canvases (today those elements are edited in the inspector);
  the navmesh fill overlay is drawn without depth and tints walls in front
  of it (the outline lines are depth-tested).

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
* Particles/VFX and LOD are not implemented (parity checklist).
* GPU: creating/destroying several Vulkan devices at once in one process
  can deadlock inside the NVIDIA driver (threads parked in
  `rt_mutex_schedule`). This was the intermittent `rpc_workflow` hang
  (reproduced with 4-10 copies of the test binary in parallel; fixed there
  by giving only the screenshot test a GPU). Other test binaries that open
  several `GpuContext::new_headless()` in parallel may still hit it; a
  process-wide lock around GPU context creation and teardown in
  `ember-renderer` would close it for good.
