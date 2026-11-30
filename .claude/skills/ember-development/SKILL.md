---
name: ember-development
description: Use when changing Ember engine source code (any crate under crates/) — adding components, Spark bindings, RPC methods, renderer or physics features — or when preparing a commit. Covers the workspace layout, quality gates and step-by-step recipes.
---

# Developing the Ember engine

Read `AGENTS.md` first; it is the authoritative rule set. This skill is the
operational checklist.

## Orient

1. `docs/architecture.md` — crate graph and the frame data flow.
2. Find the owning crate (dependencies only point downward:
   editor → runtime → {spark, physics, audio, renderer} → core).
3. Read the module docs (`//!`) of the file you will change and its tests.

## Quality gates (run in this order, all must pass)

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Speed tips: `cargo test -p <crate>`; `cargo test -p ember-runtime --test sandbox`
runs the full-feature scene; `cargo test -p ember-editor --test rpc_workflow`
runs the end-to-end automation scenario.

## Recipes

### New component
1. `crates/ember-core/src/components.rs`: struct with `Serialize`,
   `Deserialize`, `#[serde(default)]`, `Default`, `Debug`, `Clone`, `PartialEq`, docs.
2. `crates/ember-core/src/world.rs`: add `Variant => field: Type,` to
   `define_components!` (scene I/O, JSON reflection, undo, RPC all follow).
3. Consume it: physics (`ember-physics`), rendering
   (`ember-runtime/src/render.rs`), gameplay (`ember-runtime/src/simulation.rs`).
4. Inspector UI: `crates/ember-editor/src/gui/inspector.rs` (+ `add_default` /
   `clear_component`).
5. Tests: serde round trip, JSON reflection (covered generically), behaviour.

### New Spark binding
1. `crates/ember-runtime/src/bindings.rs` — `r.function("module", "name", &[types], ret, |s, a| ...)`,
   `r.method(Type::Entity, ...)` or `r.property(...)`. Validate inputs
   (`alive`, `finite3`); return `Err(String)` with an actionable message.
2. `docs/scripting-api.md` — document it.
3. `projects/sandbox/scripts/api_test.spk` — add `check(..., "name")`.
4. `cargo test -p ember-runtime --test sandbox`.

### New RPC method
1. `crates/ember-editor/src/rpc/methods.rs` — `MethodDoc` entry + match arm;
   logic belongs in `EditorCore` (`src/core/mod.rs`) so the GUI can reuse it.
2. `docs/rpc.md` — table row (enforced by `docs_list_every_method`).
3. Test in `src/core/tests.rs` and/or `tests/rpc_workflow.rs`.

### Renderer change
Keep `ember-renderer` ECS-free. Verify visually: `cargo run -p ember-renderer
--example showcase` writes a PNG — open it and look. GPU tests must skip
without an adapter.

## Commit checklist
- [ ] gates above pass
- [ ] new behaviour has tests (including failure paths)
- [ ] docs updated (`docs/*.md`, module docs, AGENTS.md if rules changed)
- [ ] no `unsafe`, no unwraps on untrusted data, no debug prints
- [ ] self-review of the full diff
