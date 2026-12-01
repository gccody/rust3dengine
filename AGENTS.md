# AGENTS.md — working on Ember

Ember is a production-grade 3D game engine in Rust with its own scripting
language, **Spark** (`.spk`). This file is the contract for every human or AI
contributor. Read it before changing code.

## Map

| Path | What |
|------|------|
| `crates/ember-core` | ECS world (hecs, stable `EntityId`s), components, scenes/prefabs (RON), input, time, project manifest, asset sources, `.pak` bundles |
| `crates/spark` (package `spark-lang`, lib `spark`) | Spark lexer → parser → type checker → register bytecode → VM. Engine-agnostic |
| `crates/ember-physics` | rapier3d integration (sync, step, write-back, events, queries) |
| `crates/ember-audio` | kira playback + spatial voices, silent fallback |
| `crates/ember-renderer` | wgpu PBR renderer (IBL, CSM+PCF, SSAO, bloom, ACES/AgX), glTF import. No ECS knowledge |
| `crates/ember-runtime` | `Simulation` game loop, Spark bindings (`bindings.rs`), `SceneRenderer` bridge, `ember-player`, export |
| `crates/ember-editor` | `EditorCore`, undo history, gizmos, egui GUI, JSON-RPC server, headless mode, `ember-ctl` |
| `projects/sandbox` | The test scene exercising every feature (`scripts/api_test.spk` checks the whole API) |
| `projects/tetris` | Complete example game written in Spark (played headless by `crates/ember-runtime/tests/tetris.rs`) |
| `projects/orbit` | "Seedfall Orbit", an orbital-mechanics puzzle in Spark: N-body gravity, trajectory prediction, procedural trees (`crates/ember-runtime/tests/orbit.rs` plays every level) |
| `projects/racer` | "Apex Drift" arcade racer in Spark: raycast-suspension cars, drift boost, spline-generated circuit, AI rivals, HUD (played headless by `crates/ember-runtime/tests/racer.rs`; `tools/` regenerates its scene and sounds) |
| `docs/` | `architecture.md`, `scripting-api.md`, `rpc.md`, `renderer.md`, `spark/spec.md` (grammar), `spark/abi.md` (host ABI) |
| `.claude/skills/` | Task-specific playbooks (development, Spark scripting, building games through the editor API) |

Dependency direction is strictly downward (editor → runtime → {spark, physics,
audio, renderer} → core). `ember-renderer` and `spark` must never depend on
other Ember crates. See `docs/architecture.md`.

## Commands

```sh
cargo build --workspace
cargo test --workspace                     # unit + integration tests (GPU tests skip without an adapter)
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
cargo bench -p spark-lang                  # VM benchmarks (criterion)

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
  called once as the first statement of each binary's `main`.
* Libraries return typed errors (`thiserror`); `anyhow` only in binaries.
  Never `unwrap`/`expect`/`panic!` on data that comes from users, files,
  scripts or the network. Tests may unwrap.
* User input (scripts, scenes, RPC params, asset bytes) is untrusted: validate
  paths with `ember_core::assets::normalize_path`, bound sizes, check
  finiteness of floats coming from scripts.
* Determinism: iterate entities in ascending `EntityId` order; use ordered
  maps where iteration order reaches simulation results.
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
  `crates/ember-editor/tests/rpc_workflow.rs` or `src/core/tests.rs`.
* GPU tests use `GpuContext::new_headless()` and must skip (return early with
  a log line) when no adapter exists.
* No sleeps for synchronisation, no network, no fixed ports (`port 0`), temp
  dirs via `tempfile`. Tests must pass in any order and in parallel.

## Recipes

**Add a component:** define it in `ember-core/src/components.rs` (serde,
`#[serde(default)]`, `Default`), add one line to `define_components!` in
`world.rs` (this gives scene I/O, JSON reflection, undo and RPC support),
extract it where it matters (physics/render/runtime), add an inspector
section in `ember-editor/src/gui/inspector.rs`, document it, and add tests.

**Add a Spark binding:** register it in `ember-runtime/src/bindings.rs` with a
static signature, validate arguments (`finite3`, `alive`), document it in
`docs/scripting-api.md`, and add a check to `api_test.spk`.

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
