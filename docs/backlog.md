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
* Scenes: renaming the open scene file and undoing does not restore the
  editor's scene path.
* Particles/VFX and LOD are not implemented (parity checklist).
* Intermittent hang seen once in `crates/ember-editor/tests/rpc_workflow.rs`
  under heavy load; not reproduced.
