# AGENTS.md — working on Ember

Ember is a production-grade 3D game engine in Rust with its own scripting
language, **Spark** (`.spk`). This file is the contract for every human or AI
contributor. Read it before changing code.

## Map

| Path | What |
|------|------|
| `crates/ember-core` | ECS world (hecs, stable `EntityId`s), components (meshes can be primitives, glTF nodes, editable polygon meshes or script-generated triangle meshes, `generated_mesh.rs`), scenes/prefabs (RON), sequences (`sequence/`: `.sequence` cinematics, curves, pure sampling), splines and the no-code movers (`spline.rs`: `Spline`, `PathFollower`, `NavPatrol`, distance-based sampling), input, time, project manifest, asset sources, `.pak` bundles |
| `crates/spark` (package `spark-lang`, lib `spark`) | Spark lexer → parser → module loader (`import`) → type checker (generic code instantiated per type in `check/generic.rs`; Spark-written builtins such as `items.map(f)` and host `script_functions` in `check/prelude.rs`) → register bytecode → VM → Cranelift JIT tier (`src/jit/`, feature `jit`), per-function call timing for deep profiling (`src/vm/profile.rs`) → ahead-of-time C for release exports (`src/aot.rs` API and compiler discovery, generator and loader in `src/jit/aot/`; `tests/aot_suite.rs` reruns the JIT suite on generated C). Engine-agnostic (imports are resolved by the host through `ImportResolver`) |
| `crates/ember-physics` | rapier3d integration (sync, step, write-back, events, queries, raycast vehicles) |
| `crates/ember-audio` | kira playback + spatial voices, silent fallback |
| `crates/ember-renderer` | wgpu PBR renderer (IBL, CSM+PCF, SSAO, screen-space GI (`renderer/ssgi.rs`), bloom, ACES/AgX, GPU skinning and morph targets, instanced particle billboards, a slim position+normal stream for the prepass and shadows, per-direction face culling of axis-aligned meshes (`facing.rs`)), baked lightmaps (`lightmap/`: chart UVs, BVH, CPU path tracer, `.lightmap` files; drawn by `renderer/lightmaps.rs`), glTF import, OBJ (+MTL) to glTF conversion (`obj_import.rs`). No ECS knowledge |
| `crates/ember-animation` | Engine-agnostic animation: clips, sampling, layered players, crossfades, blending, 1D/2D blend spaces (`blend.rs`), events, root motion, joint palettes, easing, IK solvers (`ik.rs`: two-bone chains, aiming, ground alignment), retargeting between skeletons (`retarget.rs`). Depends only on glam |
| `crates/ember-navigation` | Engine-agnostic navigation: tiled navmesh baking, path queries, area costs, off-mesh links, carving obstacles, ORCA crowds, `.navmesh` format. Depends only on glam (+ thiserror). See `docs/navigation.md` |
| `crates/ember-net` | Engine-agnostic online sessions over UDP (or any `Link`): handshake with cookie and game/version check, peers relayed by the host, reliable/unreliable channels on renet, per-client rate and size limits, timeouts, a seeded bad-network conditioner and an in-process `MemoryHub` for tests (`tests/session.rs`). The runtime's `net/` replicates entities over it. See `docs/multiplayer.md` |
| `crates/ember-runtime` | `Simulation` game loop, Spark bindings (`bindings.rs`, `bindings_animation.rs`, `bindings_ui.rs`, `bindings_nav.rs`, `bindings_particles.rs`, `bindings_lighting.rs`, `bindings_mesh.rs`), animation system (`animation.rs`), sequence players (`sequencer.rs`, `bindings_sequence.rs`), IK pass (`ik.rs`), navigation system (`navigation.rs`), path followers and patrols (`paths.rs`, `bindings_paths.rs`), online multiplayer (`net/`: sessions, `NetworkSync` replication with interpolation, ownership, networked spawns, `net.*` messages and RPCs, Steam lobbies in `net/steam.rs`; `bindings_net.rs`; loopback tests in `tests/multiplayer.rs`), particle simulation (`particles.rs`) and its built-in generated textures (`particle_textures.rs`), Ember's Spark library (`library.rs`, `library/*.spk`: modules scripts import as `ember/state_machine.spk`, `ember/behavior_tree.spk`), LOD measurement and glTF `_LOD<n>` grouping (`lod.rs`), block-compressed texture cache and bundle entries (`texture_cache.rs`), irradiance volumes, area lights and the bake driver behind `SceneRenderer` (`render_lighting.rs`), lightmap bakes, loading and stale checks (`render/lightmaps.rs`), retained game UI (`ui/`: layout, text, images, interaction, navigation, drawing, exact clipping) and the HUD renderer (`hud.rs`), `SceneRenderer` bridge, the Spark unit-test runner (`testing.rs`: `test "name" { }` blocks, each in a fresh game; `tests/script_tests.rs`), `ember-player`, export (scripts compiled to a native library by `export_scripts.rs`, loaded by the player; `tests/native_scripts.rs`) |
| `crates/ember-editor` | `EditorCore`, selection, undo history, gizmos, the project file watcher (`core/watcher.rs`, GUI and headless), mesh painting (`core/paint.rs`: vertex colours and texture painting with one brush, `gui/paint_tool.rs`, `rpc/paint.rs`; the colours live on `MeshRenderer::vertex_paint`, `ember_core::vertex_paint`), animation retargeting (`core/retarget.rs`: side-by-side preview, apply, bake to a `.glb`; `gui/retarget_ui.rs`, `rpc/retarget.rs`), trigger checks (`core/trigger_check.rs` on exact shapes from `core/trigger_geometry.rs`), paths and patrols (`core/splines.rs`, scene-view point editing in `gui/spline_edit.rs`, `rpc/paths.rs`), script debugger (`core/debugger.rs`, `rpc/debug.rs`), Play with N clients (`core/net_play.rs`: the play session hosts, headless or `ember-player --join` window clients; `gui/net_play_ui.rs`, `rpc/multiplayer.rs`), the Test Runner (`core/script_tests.rs`, `gui/test_panel.rs`, `rpc/script_tests.rs`, `ember-editor test`), the Profiler window's model (`core/profiling.rs`: rolling frames, call trees, category breakdown, hot spots), lighting bakes (`core/lighting.rs` queue, `core/lightmaps.rs` lightmap bakes, `lighting_bake.rs` driver, `rpc/lighting.rs`), sequences (`core/sequence.rs`: writes, viewport preview, render jobs; `rpc/sequence.rs`), editor plugins and tool scripts (`core/plugins/`: Spark files in a project's `editor/` and `addons/<name>/` run against the editor API in `api.rs`, each call one undo step; `gui/plugins_ui.rs`, `rpc/plugins.rs`; `docs/editor-plugins.md`), JSON-RPC server, headless mode, `ember-ctl`, the Spark language server (`src/lsp/`, `ember-editor lsp`: diagnostics, completion, navigation, rename, formatting for any LSP editor; `tests/lsp.rs`); the egui GUI in `src/gui/` (dock layout, theme, hierarchy, inspector + JSON reflection, viewport, assets, console, script editor, debugger panel, Profiler window (`profiler_panel.rs`), dialogs, command registry, remappable keymap (`keymap.rs`, `keymap_ui.rs`), keyboard-scope routing (`focus.rs`), asset previews (`previews.rs`, rendered by `asset_preview.rs`), the sequencer timeline (`sequence_ui.rs`, `sequence_view.rs`, File → Render Sequence… in `sequence_render.rs`), in-editor doc viewer; `harness.rs` drives the whole GUI with egui events in tests) |
| `editors/vscode` | The Ember Spark VS Code extension (grammar + dependency-free LSP client for `ember-editor lsp`); `package.py` builds the `.vsix` offline, the editor embeds the same files (`lsp/vsix.rs`, Preferences → External script editor installs it) |
| `projects/starter` | The default new-project template (embedded by `ember-editor/src/templates.rs`, byte-checked by a test): a small finished game with player, follow camera, coins, HUD, win/lose and restart (played by `crates/ember-runtime/tests/starter.rs`; `tools/make_starter_scene.py` regenerates the scene) |
| `content/starter` | The editor's built-in Starter Content (CC0 models, materials, sounds, music; catalog and thumbnails embedded by `ember-editor/src/starter_content.rs`, shown by `gui/library.rs`, copied into a project's `assets/starter/` on use); `tools/make_starter_content.py` regenerates it |
| `projects/sandbox` | The test scene exercising every feature (`scripts/api_test.spk` checks the whole API; its "API Test" entity is inactive in the scene and switched on by `tests/sandbox.rs`); `editor/ring_tool.spk` and `addons/door_tools/` are the example editor plugins (driven over RPC by `crates/ember-editor/tests/editor_plugins.rs`); `scenes/ui_demo.scene.ron` is the retained-UI demo (menus + HUD, played by `crates/ember-runtime/tests/ui_menu.rs`; regenerate with `tools/make_ui_demo_scene.py`) |
| `projects/tetris` | Complete example game written in Spark (played headless by `crates/ember-runtime/tests/tetris.rs`) |
| `projects/orbit` | "Seedfall Orbit", an orbital-mechanics puzzle in Spark: N-body gravity, trajectory prediction, procedural trees (`crates/ember-runtime/tests/orbit.rs` plays every level) |
| `projects/racer` | "Apex Drift" arcade racer in Spark: raycast-suspension cars, drift boost, spline-generated circuit, AI rivals, HUD (played headless by `crates/ember-runtime/tests/racer.rs`; `tools/` regenerates its scene and sounds) |
| `projects/arena` | Cinderfall Arena, a first-person arena shooter (played headless by `crates/ember-runtime/tests/arena.rs`); level, prefabs and sounds are generated by `tools/*.py` |
| `projects/swarm` | *Lumen Swarm*: real-time swarm-defense game and VM/host-call stress test (400 flocking fireflies in one script; `crates/ember-runtime/tests/swarm.rs`, perf: `cargo test --release -p ember-runtime --test swarm -- --ignored --nocapture`) |
| `projects/brackeys3d` | Port of Brackeys' CC0 "3D game in Godot" tutorial for engine comparison: scene, prefabs, materials and input generated from the Godot project by `tools/godot_to_ember.py`, ProtoController hand-ported to Spark (`crates/ember-runtime/tests/brackeys3d.rs`); `tools/bench.sh` benchmarks it against Godot 4.3 (results in its README) |
| `projects/physics_tests` | Port of Godot's MIT "3D Physics Tests" demo (contacts, contact islands, broadphase, stack, pyramid) comparing rapier with Jolt (`crates/ember-runtime/tests/physics_tests.rs`); `tools/bench.sh` runs both engines' benchmark (results in its README), `tools/make_assets.py` regenerates the meshes from the demo |
| `projects/many_foxes` | Port of Bevy's `many_foxes` stress test (1000 animated, skinned foxes in counter-rotating rings; Fox.glb CC0/CC-BY) comparing skeletal animation and skinning throughput (`crates/ember-runtime/tests/many_foxes.rs`); `tools/bench.sh` builds the Bevy example with a frame recorder (`tools/bevy/`) and runs both engines (results in its README) |
| `projects/truck_town` | Port of Godot's MIT "Truck Town" vehicle demo (minivan, trailer truck, tow truck on a chain; moods, HUD; town assets CC-BY-4.0) comparing raycast vehicles, joints and rendering with Godot 4.7/Jolt (`crates/ember-runtime/tests/truck_town.rs` plays the menu, moods and every vehicle's autopilot loop); `tools/make_assets.py`/`make_scene.py` regenerate it from the demo, `tools/bench.sh` benchmarks both engines (results in its README) |
| `projects/tps_demo` | Port of Godot's TPS demo (MIT code, CC-BY 3.0 assets): the reactor level with baked irradiance, a third-person player (root-motion blend spaces, additive aim layers, spring-arm camera) and laser-firing red robots, comparing a large lit level and skinned characters with Godot 4.7 (`crates/ember-runtime/tests/tps_demo.rs` plays the player, the robots and the respawns); `tools/make_assets.py`/`make_scene.py` regenerate it from the demo via a headless Godot export, `tools/bench.sh` benchmarks both engines (results in its README) |
| `projects/voxel` | *Strata*, an endless block-world sandbox showing script-built meshes: chunks generated from value noise and streamed in and out around the player (pooled entities, a floating origin that keeps engine coordinates small billions of blocks out), greedy-meshed chunk meshes (an atlas material repeating a block's tile across merged faces) with baked corner shading built by `entity.set_mesh_data`, colliders only near the player, a 2048-block view drawn beyond the chunks as far-land quadtree tiles of ground heights (`scripts/horizon.spk`; nothing leaves the screen before its replacement is drawn), first-person breaking, placing and flying, saved edits and position (`crates/ember-runtime/tests/voxel.rs` plays it and benchmarks streaming with `--ignored`; `tools/make_atlas.py` regenerates the textures) |
| `third_party/` | Patched copies of upstream crates wired in by `[patch.crates-io]` (rapier3d: parallel pile-up colouring, batched pair registration, per-worker touch lists); what changed, why, and how to update in `third_party/README.md` |
| `tools/build_dist.py` | Distribution build (into `target/dist-build`): a self-contained editor folder (`dist/ember-<version>-<os>/`, swapped in only when complete) with `dist`-profile players for every target this machine can build in `players/<target>/` (found by the export dialog/CLI/RPC), build-machine paths remapped; `--os windows` cross-builds the Windows editor package on Linux/macOS; `--install-targets` lets it run `rustup target add`; ships the VS Code extension in `editors/` |
| `tools/vdesk` | Private virtual desktop (Xvfb + xfwm4 + XTEST + ffmpeg) to drive and screenshot the real GUI in tests and reviews; `ime_test.py` drives `ember-player` through a real input method (IBus on a private bus; `crates/ember-runtime/tests/ime_vdesk.rs`, ignored by default) |
| `docs/` | `getting-started.md` (tutorial, screenshots in `images/`), `editor-reference.md` (editor cheat sheet), `architecture.md`, `scripting-api.md`, `rpc.md`, `renderer.md`, `profiling.md` (frame profiler: the editor's Profiler window, deep profiling, `EMBER_PROFILE`, `profiler.*` RPC, Perfetto traces), `multiplayer.md` (online games: hosting, joining, Network Sync, ownership, messages, Steam lobbies, Play with clients), `movie.md` (fixed-rate offscreen recording: `ember-player --write-movie`), `sequencer.md` (`.sequence` cinematics, the timeline, Sequence Player, rendering), `ui.md` (game UI guide), `editor-setup.md` (Spark in VS Code, Neovim, Helix, JetBrains, Sublime, Emacs), `animation.md` (animation graphs: state machines, blend spaces, notifies), `materials.md` (material graphs: the node material editor, types, outputs, parameters, material functions and layers), `custom-shaders.md` (WGSL material hooks), `vfx.md` (particle effects: presets, built-in textures, curves, turbulence), `navigation.md`, `editor-plugins.md` (editor plugins and tool scripts), `spark/spec.md` (grammar), `spark/coming-from-lua.md`, `spark/abi.md` (host ABI), `spark/jit.md` (native-code tier), `spark/aot.md` (ahead-of-time C for exports); `backlog.md` (open findings from reviews and user tests) |
| `.claude/skills/` | Task-specific playbooks (development, Spark scripting, building games through the editor API) |

Dependency direction is strictly downward (editor → runtime → {spark, physics,
audio, renderer, animation, navigation, net} → core). `ember-renderer`,
`ember-animation`, `ember-navigation`, `ember-net` and `spark` must never
depend on other Ember crates. See `docs/architecture.md`.

## Commands

```sh
cargo build --workspace
cargo test --workspace                     # unit + integration tests (GPU tests skip without an adapter)
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
cargo bench -p spark-lang                  # VM benchmarks (criterion)
python3 crates/spark/benches/cross/run.py  # Spark vs Lua/LuaJIT/Python/Node/C (CPU + RSS)

cargo run -p ember-editor -- --project projects/sandbox             # GUI editor
cargo run -p ember-editor -- --project projects/sandbox --headless  # RPC only
cargo run -p ember-editor --bin ember-ctl -- -p projects/sandbox editor.info
cargo run -p ember-runtime --bin ember-player -- --project projects/sandbox
cargo run -p ember-editor -- export --project projects/sandbox --out dist/sandbox
```

## Rust rules

* Edition 2024, latest stable toolchain. Workspace dependencies only
  (`dep.workspace = true`); add new third-party crates to the root
  `[workspace.dependencies]` with a deliberate version.
* `cargo fmt` and `cargo clippy --all-targets -- -D warnings` must be clean.
  Workspace lints (root `Cargo.toml`) deny `unsafe_code`, warn on missing
  `Debug`, `print_stdout`, `dbg!`, `todo!`, `unused_qualifications`.
* **No `unsafe`.** If FFI or a measured hot path ever requires it, isolate it
  in one module, `#[allow(unsafe_code)]` only there, and document every block
  with a `// SAFETY:` comment explaining the invariants. The only current
  use: `ember_runtime::display::apply_env` (process-start environment setup
  so the editor/player find the desktop session without user-set variables),
  called once as the first statement of each binary's `main`;
  `ember_runtime::console::attach_parent_console` (Win32 `AttachConsole`
  plus the standard-handle calls that keep redirected output, Windows only,
  so the GUI-subsystem release player can print `--version`/`--help` in a
  terminal);
  `ember_runtime::crash::signal` (`crash/signal.rs`: installs the
  `crash-handler` signal/exception handler whose async-signal-safe callback
  hands native crashes to the minidump monitor, the deliberate fault
  behind the hidden `--ember-crash-test` flag, and the `#[unsafe(no_mangle)]`
  `_invoke_watson` MinGW builds lack); and the Spark
  JIT tier `crates/spark/src/jit/` (`#![allow(unsafe_code)]` on that module
  tree only: calling Cranelift-generated and ahead-of-time code, rebuilding
  references in its helpers, and opening the shipped scripts library in
  `jit/aot/load.rs`; safety argument in `docs/spark/jit.md`). Test-only: the
  counting global allocators of `crates/ember-runtime/tests/animation_alloc.rs`
  and `crates/ember-runtime/tests/particles_alloc.rs` (enforce the
  allocation-free animation and particle updates).
* Libraries return typed errors (`thiserror`); `anyhow` only in binaries.
  Never `unwrap`/`expect`/`panic!` on data that comes from users, files,
  scripts or the network. Tests may unwrap.
* User input (scripts, scenes, RPC params, asset bytes) is untrusted: validate
  paths with `ember_core::assets::normalize_path`, bound sizes, check
  finiteness of floats coming from scripts.
* Determinism: iterate entities in ascending `EntityId` order; use ordered
  maps where iteration order reaches simulation results.
* Files the engine or editor saves (scenes, assets, manifests, bundles,
  save games, reports) are written with `ember_core::fsutil::atomic_write`
  (temp file + fsync + rename), never plain `fs::write`, so a crash cannot
  truncate them.
* Systems that touch entities honour activation: skip entities that are not
  active in the hierarchy (`World::inactive_entities` / `World::is_active`).
* Every public item has a doc comment; modules start with `//!` docs that
  explain *why*, not just *what*.
* Logging through `log` (`EngineLog` for things users must see in the editor
  console). Binaries print usage to stdout and allow `clippy::print_stdout`
  explicitly at the top of the file.

## Testing rules

* Every change ships with tests. Unit tests live next to the code
  (`#[cfg(test)] mod tests`), integration tests in `crates/*/tests/`.
* Behaviour that scripts can reach must be exercised by
  `projects/sandbox/scripts/api_test.spk` (run by
  `crates/ember-runtime/tests/sandbox.rs`) — when you add a binding, add a
  `check(...)` line there.
* Editor features must be reachable over RPC and covered by
  `crates/ember-editor/tests/rpc_workflow.rs` or `src/core/tests.rs`. GUI
  logic lives in testable functions (`gui/*` unit tests); operations go
  through `gui::commands` so menus, shortcuts and the palette stay in sync.
* Check GUI changes visually on a private display:
  `tools/vdesk/vdesk.py start -- target/debug/ember-editor --project <copy>`,
  then `vdesk click/drag/key/type` and `vdesk shot` (`vdesk selftest` checks
  that clicks and keys reach a window on this machine). Never drive the user's
  own desktop.
* GPU tests use `GpuContext::new_headless()` and must skip (return early with
  a log line) when no adapter exists.
* No sleeps for synchronisation, no network, no fixed ports (`port 0`), temp
  dirs via `tempfile`. Tests must pass in any order and in parallel.

## Recipes

**Add a component:** define it in `ember-core/src/components.rs` (serde,
`#[serde(default)]`, `Default`), add one line to `define_components!` in
`world.rs` (this gives scene I/O, JSON reflection, undo and RPC support),
extract it where it matters (physics/render/runtime), add an inspector
section in `ember-editor/src/gui/inspector.rs`, document it, run
`python3 tools/make_field_docs.py` (the inspector's field tooltips come from
the fields' doc comments; a test fails for undocumented fields), and add tests.

**Add a Spark binding:** register it in `ember-runtime/src/bindings.rs` with a
static signature, validate arguments (`finite3`, `alive`), document it in
`docs/scripting-api.md`, and add a check to `api_test.spk`.

**Add a Scene Settings section:** one file in
`ember-editor/src/gui/scene_settings/` with a `pub const SECTION: Section`
(rows from `gui::prop_rows`, disabled not hidden), `pub mod` it in
`scene_settings/mod.rs` and add one line to `SECTIONS` in `sections.rs`; see
`docs/architecture.md` ("Editor look-development panels").

**Add an RPC method:** add a `MethodDoc` to `METHODS` and a match arm in
`ember-editor/src/rpc/methods.rs`, implement the logic in `EditorCore`, add a
row to `docs/rpc.md` (a test enforces this) and test it.

**Change the Spark language:** update `docs/spark/spec.md` (grammar) and
`docs/spark/abi.md` (host ABI) in the same change, plus lexer/parser/checker/
codegen/VM tests for the new construct and its error paths.

## Before committing

1. `cargo fmt --all`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace`
4. Review the diff as a reviewer would: correctness, error handling, tests,
   docs, no debug leftovers, no secrets, no unrelated changes.
5. Commit with a descriptive message; push to `origin`.
