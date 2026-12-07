# Vendored third-party crates

Crates Ember builds from a patched copy instead of crates.io. Each one is
wired in through `[patch.crates-io]` in the root `Cargo.toml`, is excluded
from the workspace (so `cargo fmt`/`clippy`/`test --workspace` leave it
alone), and keeps its upstream licence next to its sources. Every source file
we changed starts with a `// Modified for Ember` line.

To update one: copy the new release from `~/.cargo/registry/src/*/`, drop its
`examples/`, `benches/`, `Cargo.toml.orig` and `Cargo.lock` (and the matching
`[[example]]`/`[[bench]]` entries of its `Cargo.toml`), re-apply the changes
below, and run its tests:

```sh
cp Cargo.lock third_party/rapier3d/   # pins the same dependency versions
CARGO_TARGET_DIR=target cargo test --manifest-path third_party/rapier3d/Cargo.toml --features parallel
rm third_party/rapier3d/Cargo.lock
```

## rapier3d 0.36.1 (Apache-2.0, `rapier3d/LICENSE`)

Pile-ups: hundreds of bodies dropped onto each other at once
(`projects/physics_tests`, "contacts" and "islands") create hundreds of
thousands of contact pairs in one step. Parts of rapier were serial or
synchronised far more often than needed in that step and made its worst
step two to three times Jolt's:

* **The overflow colour is coloured and solved in parallel**
  (`dynamics/solver/interaction_groups.rs`, `staged_island_solver/{init,mod}.rs`).
  The persistent contact graph has 127 colours; contacts that do not fit
  (every pair in a dense pile touches far more neighbours) land in an
  overflow colour, which worker 0 solved alone. `color_manifold_refs` now
  colours the overflow greedily, in rounds of 128 colours, into
  body-disjoint runs: big runs become parallel solver stages after the
  persistent colours, small ones join the serial tail. Deterministic: the
  colouring depends only on the order of the overflow refs.
* **Batched pair registration** (`geometry/narrow_phase/{pair_management,mod}.rs`,
  `data/graph.rs`). Adding a pair looked for an existing edge by walking the
  node's adjacency list, which is O(degree) and quadratic for a pile. A
  batch of 256 or more new pairs first collects the existing edges around
  the touched nodes into a hash set and checks it instead.
* **Per-worker begin/end-touch lists** (`geometry/narrow_phase/{contacts,pair_update}.rs`).
  The parallel contact update sent every touch transition through one mpsc
  channel; in a pile-up every new pair starts touching and the workers
  serialised on it. Each worker now keeps its own list; the lists are merged
  and sorted before they are applied, as before.

* **Island units** (`staged_island_solver/units.rs`, new; `contact_stages` in
  `mod.rs`, used by `worker.rs` and `solve.rs`; chosen in `init.rs`). The colour
  layout runs one synchronised stage per colour, and a dense pile needs
  hundreds of colours, so sixteen separate piles cost thousands of stage
  synchronisations per step. When the step has no joints, soft bodies or
  multibodies and a cost estimate favours it, the contacts are instead laid
  out in units of whole islands (connected through any non-fixed solver
  body), colour by colour inside each unit, and each pass is one stage in
  which workers solve whole units. Every body meets its constraints in the
  same order as in the colour layout and SIMD lanes are independent, so the
  results are bit-identical (`crates/ember-physics/tests/parallel.rs` checks
  it on 1 thread, which uses colours, against 2, 4 and 8). Heavy pile-up
  steps of the islands stage: 176–210 ms → about 133 ms.

Measured on `projects/physics_tests` (median of 3 runs, see its README),
before island units:
the contacts stages' average step fell from 8.1–11.9 ms to 3.3–6.4 ms and
their worst step from 614–1131 ms to 117–542 ms; the islands stages' average
step from 15.0–22.9 ms to 10.7–19.2 ms and their worst step from 597–1680 ms
to 297–1412 ms.

Vehicles (`control/ray_cast_vehicle_controller.rs`): a wheel's
`roll_influence` and `skid_info` are public, so `ember-physics` can set the
roll influence vehicles are tuned with (Godot's `wheel_roll_influence`) and
scripts can read how much a wheel slips.
