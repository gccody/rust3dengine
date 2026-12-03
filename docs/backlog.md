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
* **Script editor:** find & replace, find in files, type-aware completion
  (members of the value's type, e.g. `len` on arrays) (Priya, Maya).
* **Level design:** vertex/surface snapping while dragging, a typed snap
  control in the toolbar with `[`/`]` hotkeys, parametric blockout pieces
  (step count, rise, run; ramp angle), duplicate with offset/array (Kenji).
* **Hierarchy:** dropping a multi-selection onto an entity should parent it
  (reported by Priya, not reproduced yet); Ctrl+G should keep the group at
  the selection's place; instances dropped from Assets get unique names.
* **Assets:** "find usages" and a warning before deleting an asset in use;
  sound preview; the command palette should also find assets and components.
* **Console:** collapse identical errors from different entities.
* **Undo:** external prefab changes clear the undo history; merge instead.
* **Sample project:** the sandbox's API-test HUD ("failures: 2" on a real
  desktop) and debug lines alarm newcomers; ship a clean starter level.
* **Tutorial:** continue `getting-started.md` with a HUD, win/lose and
  restart; a "coming from Lua" Spark cheat sheet (Sam).
* **Export:** Windows/macOS targets from the export dialog (Sam).
* **Editor tools for new systems:**
  * Game UI: rect move/resize handles and anchor presets in the viewport
    (`EditorCore::ui_layout_json`, `ui_hit`, `ui_set_rect`,
    `ui_anchor_preset`), inspector sections (anchor grid, image/font
    pickers, entity pickers for widget parts), an edit-mode UI preview.
  * Navigation: bake/clear buttons (`EditorCore::nav_bake`, `nav_clear`),
    a navmesh overlay (`nav_debug_geometry`, cached on `nav_revision`),
    inspector titles/icons for the five nav components.
  * Rendering: enum pickers for fog mode and material filter/wrap, asset
    pickers for `color_lut` and `material_asset`.

## Gameplay services (independent review)

Major:
1. IME is never enabled in the player (`set_ime_allowed` is not called
   outside text fields); add `input.begin_text_input`/`end_text_input`.
2. Action edges lose a re-press within one frame while the key is held
   (`actions.rs`, `pressed = !was_down && (down || tapped)`).
3. Presses made while paused fire fixed-step *actions* on resume (only raw
   fixed edges are discarded).
4. `FsSaveBackend::list()` deletes other writers' in-flight temp files.
5. Inactive entities still receive messages.
6. `on_start` runs for an entity deactivated earlier in the same pass.
7. gilrs' default deadzone filter stacks with the engine's deadzones.
8. Surface recovery gives up after ~30 frames; use time-based backoff.
9. Reading a save key whose type changed aborts the hook; return the default
   and warn.
10. No frame-rate cap; likely busy loop while minimized.

Minor: jointed bodies log errors when pooled; typed text in
`on_fixed_update` is duplicated; rebinding to a held key fires a press;
composite-aware binding conflicts; stale edges on same-frame pad reconnect;
duplicate action names accepted; grapheme-aware backspace; case-insensitive
slot names; asynchronous `save.commit` with a backup; exclusive fullscreen
default mode; log size cap; crash reports embed build paths (use
`--remap-path-prefix`); axis resync on focus regain; stable save identifier
at export; an input-action editor and `input.ron` hot reload.

Missing: per-player device assignment, action maps/contexts, structured save
values and slot metadata, a rebinding toolkit, input interactions (hold,
tap, chords), display settings helper.

## Engine (from merged branches' own notes)

* Navigation: links are straight lines (no jump arcs), one navmesh per scene
  and agent size, carving rebakes tiles synchronously.
* Game UI: no dropdown, no right-to-left text, world-space canvases have no
  depth test.
* Rendering: equal-size shadow atlas tiles, no HDR LUTs, glTF samplers not
  imported.
* Scenes: renaming the open scene file and undoing does not restore the
  editor's scene path.
* Particles: CPU simulation only (no collisions, trails, sub-emitters, soft
  depth fade or lighting). LOD: instant switches with hysteresis, no
  cross-fade.
* Intermittent hang seen once in `crates/ember-editor/tests/rpc_workflow.rs`
  under heavy load; not reproduced.
* Intermittent hang seen once in `crates/ember-runtime/tests/ui_render.rs`
  (`custom_fonts_render` spinning on the CPU while `clip_rects_cut_children`
  waited on a driver mutex) during a full workspace run under heavy load;
  passes alone and in repeated parallel runs. A process-wide lock around GPU
  device *creation* alone was tried (NVIDIA RTX 3080) and made
  `rpc_workflow` segfault in 2 of 5 parallel runs (0 of 8 without it), so it
  was not kept: creation and teardown would both have to be serialized, and
  teardown happens wherever the last `GpuContext` clone drops (public fields,
  no single owner).
