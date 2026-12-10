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
# parry3d the same way, without --features parallel
```

Built alone, rapier links the crates.io parry3d and its own release profile. To measure it
as Ember builds it (e.g. `tests/pile_up_profile.rs`), add
`--release --config 'patch.crates-io.parry3d.path="third_party/parry3d"' --config
'profile.release.lto="thin"' --config 'profile.release.codegen-units=1'`.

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
* **Batched pair registration and removal** (`geometry/narrow_phase/{pair_management,mod}.rs`,
  `geometry/interaction_graph.rs`, `data/graph.rs`). Adding a pair looked for
  an existing edge, and removing one found its edge, by walking a node's
  adjacency list, which is O(degree) and quadratic for a pile. A batch of 256
  or more new or removed pairs first maps the existing edges around the
  touched nodes (all edges, in one pass over the edges vec, when the batch
  touches most nodes) to their indices and looks the pairs up there; the map
  follows the edges vec's swap-removes, so the edges end exactly as before.
  A batch that removes at least half of the pairs (a pile coming apart:
  ~109,000 of ~125,000) skips the per-removal upkeep of the solver graph and
  the force-event list and lets the next maintenance rebuild both from the
  pairs left; the rebuilt graph orders contacts by edge, so that step's
  results differ from the incremental path's but still not with the thread
  count. Removed pairs the retired-pair pool has no room for are freed
  together on the thread pool. `tests/pile_up_batches.rs` checks that only the
  overlapping pairs are left, findable from both colliders, on 1, 3 and 8
  threads alike. Removing the 109,000 pairs: 160–230 → 95–105 ms.
  Such a batch, when its removals come last (the broad phase sends its new pairs first),
  is now removed in bulk (`remove_pairs_in_bulk`; `data/graph.rs` `remove_edges_in_bulk`,
  `dynamics/island_manager/persistent.rs` `contact_edges_removed_in_bulk`). One by one,
  each removal was a few cache misses on large edges: unlinking the edge, moving the
  last edge into its slot, moving the pair out, fixing the persistent-island and
  force-event tables. The bulk path finds the edges by joining the events with the sorted
  edge keys and reads what each pair's colour, wake-up and stop event need on the thread
  pool. It then runs the island unlinks, wake-ups, colour masks, sensor removals and
  stop events in event order. It does the adjacency-list surgery on compact copies of
  the links, simulates the swap-removes on indices, moves only the remaining edges, frees
  the others on the thread pool, and permutes the mirrored tables (solver hints,
  force-event list, island link locations) once. The graph, every adjacency list, the
  tables, the events and the poses end exactly as with one removal at a time:
  `bulk_edge_removal_matches_sequential_removal` compares the graphs, and
  `bulk_pair_removals_match_one_by_one_removals` compares two worlds, one with the bulk
  path switched off, over 30 steps. Second step of the 500 cylinders (`pile_up_profile`,
  medians of 12 interleaved runs, load ~5–8, 2026-12-10), narrow phase 64.8 → 31.3 ms
  on 20 threads (step 81 → 47 ms; 73 → 41 ms with collision events), 99.9 → 66.4 ms on 4
  threads, 173 → 162 ms on 1. The removal itself is ~24 ms instead of ~75 ms: lookup ~4,
  the in-order loop ~5 (~12 with collision events), the graph ~15, the tables <1.
  `first_steps_of_a_pile_up`: second step 104 → 68 ms (boxes 98 → 63).
* **Contact-force events read on the thread pool** (`geometry/narrow_phase/{solver_graph,mod}.rs`).
  Every collider `ember-physics` creates asks for contact-force events (threshold 0: it
  reports impacts when a pair's force first appears), so after each solve every touching
  pair's colliders and manifold points were read on one thread to compare its total force
  with its threshold, a few cache misses a pair. A settled pile has thousands of touching
  pairs: 8,800 in `projects/physics_tests`' sixteen piles of boxes, where the pass cost
  ~0.3 ms of a ~3 ms step. Lists of 1,024 pairs or more now gather the thresholds and
  forces on the pool; the events and status updates stay serial, in list order, so the
  events and results are unchanged (`pile_up_profile` with `PILEUP_EVENTS=1`, which
  collects events like `ember-physics`: same poses, step 3.62 → 3.43 ms, solver 1.78 →
  1.59 ms, medians of five interleaved runs on a loaded machine).
* **Large batches of stale broad-phase pairs** (`geometry/broad_phase_bvh/{update,mod}.rs`).
  Each stale pair was removed from both colliders' adjacency lists by a linear
  search (O(degree)), 27–64 ms for the 109,000 pairs of a pile coming apart.
  From 1024 stale pairs on, they are sorted on the thread pool and every list
  they touched keeps the entries whose pair is still in the pair map (only
  the lists' order changes, which nothing reads: the stale pairs are sorted
  before use): ~9 ms. A unit test (`adjacency_lists_follow_large_batches_of_stale_pairs`)
  checks the lists against the map.
* **Per-worker begin/end-touch lists** (`geometry/narrow_phase/{contacts,pair_update}.rs`).
  The parallel contact update sent every touch transition through one mpsc
  channel; in a pile-up every new pair starts touching and the workers
  serialised on it. Each worker now keeps its own list; the lists are merged
  and sorted before they are applied, as before.

* **Blocks of the parallel contact update fit small steps**
  (`geometry/narrow_phase/contacts.rs`). Workers took pairs in fixed blocks
  of 64, so a step with a few hundred pairs (Truck Town's 64 cars on the
  town's meshes, ~190 pairs) ran on two or three of the pool's threads. A
  block is now at most 64 and at least 8 pairs, small enough for four
  blocks per worker; the results are unchanged (the workers' lists are
  sorted as before). Truck Town's rapier step: 0.20 → 0.18 ms. A step with
  at most 64 pairs still runs on the calling thread, as upstream: waking the
  pool costs more than that many pairs (a single vehicle on the town: the
  trailer truck's step was 0.097 ms median while the smaller threshold sent
  it to the pool, 0.083 ms on the calling thread).

* **Begin-touch transitions sort on the thread pool** (`geometry/narrow_phase/contacts.rs`).
  The transitions (sorted by edge id) and the colouring list (sorted by body
  pair, then edge) have distinct keys, so a parallel sort gives the same
  order; from 4096 entries they are sorted in parallel. The first step of a
  pile-up applies ~125,000 transitions: the sorts fell from ~12 to ~7 ms. The
  apply loop itself (events, wake-ups, island merges, colours) stays serial.
* **Grown solver buffers are zeroed on the thread pool** (`dynamics/solver/mod.rs`).
  The first step of a pile-up grows the SIMD contact constraint buffers from
  nothing to ~100 MB, and zero-filling them (page faults included) took
  ~30 ms on one thread; from 4 MB, the fill runs in 256 KB blocks on the
  pool: ~3.5 ms.

* **Contact constraints that stream fewer bytes**
  (`dynamics/solver/contact_constraint/{contact_constraint_element,contact_with_twist_friction}.rs`,
  `staged_island_solver/{solve,worker}.rs`). In a pile-up the twist-friction contact
  constraints (the default friction model) are far larger than the caches (500 cylinders
  spawned into one spot: 31,403 SIMD chunks, ~100 MB) and the solver sweeps them about
  sixteen times a step, so the solve is bound by memory bandwidth from four threads on. A
  chunk's constraint is now 1,632 bytes instead of 2,448 and its builder 608 instead of 720:
  the inertia-weighted angular Jacobians are recomputed from the inverse inertias the
  constraint already holds, a point's softness follows from the sign of its rhs, and fields
  nothing read are gone (the points' unbiased rhs, the friction lever arms, the twist rhs,
  always zero, and the builder's normal, restitution and tangent velocity, which upstream
  never wrote: the substep updates added a zero). The last relax pass of a substep also runs
  the next substep's contact update from the poses and separations it just gathered (nothing
  moves the bodies in between), so the warm-start stages after the first substep no longer
  sweep the builders. The results are bit-identical: `relax_then_update_matches_the_separate_passes`
  compares the fused kernel with the separate passes, `twist_constraints_stay_compact` pins
  the sizes, and `tests/pile_up_profile.rs` (the stage counters of a pile's first steps,
  with the `profiler` feature) hashes the poses, which match the unpatched solver's. First
  step of the 500 cylinders (median of 24, load ~5): solver 99 → 78 ms (velocity resolution
  83 → 64 ms; on one thread 233 → 175 ms); `first_steps_of_a_pile_up` 177 → 162 ms
  (boxes 182 → 164, spheres 159 → 149). Not kept: gathering the mass properties from the
  solver bodies instead of storing them (another 288 bytes) took 9% more off the pile's
  solve on 20 threads, nothing on 1 or 4, and cost Truck Town's rapier step 4%
  (0.156 → 0.162 ms); storing the friction lever arms instead of their Jacobians
  (96 bytes) measured as noise.
* **Contact constraints split by access pattern**
  (`dynamics/solver/contact_constraint/{contact_constraint_element,contact_with_twist_friction,contact_constraints_set}.rs`,
  `staged_island_solver/{mod,init,solve,worker}.rs`). A twist-friction chunk was one
  1,632-byte constraint plus a 608-byte builder, and every pass that touched it read all of
  it and wrote back most of its cache lines (the impulses and rhs sat between the
  Jacobians). The same 2,240 bytes are now five arrays indexed by chunk: the hot part
  every pass reads (bodies, normal, inverse masses, the normal rows' Jacobians and
  effective masses; 832 bytes), the friction part (384), the solve state, the only bytes a
  solve writes (rhs and impulses; 224), the builder's anchors (544) and a cold part only
  the substep updates, restitution and the impulse writeback touch (banked impulses,
  unbiased tangent rhs, restitution seeds, manifold ids; 256). The four biased solves of
  a step (friction is off there) read 1,056 bytes a chunk instead of 1,632 and dirty 224
  bytes (four cache lines) instead of about eight lines spread over the struct; the relax
  passes read 1,440 (plus the builder and cold part when fused with the next substep's
  update). A step reads ~24 KB a chunk instead of ~31 and writes back far less. `TwistChunk` borrows a chunk's five parts; the arithmetic is
  unchanged and the poses are bit-identical (`pile_up_profile`'s hash,
  `relax_then_update_matches_the_separate_passes`; `twist_constraints_stay_compact` pins
  the sizes). First step of the 500 cylinders (`pile_up_profile`, medians of 12
  interleaved runs, load ~5–8, 2026-12-10): velocity resolution 143 → 109 ms on 1
  thread, 58.6 → 50.1 on 4, 46.7 → 43.0 on 20 (solver 166 → 132, 73 → 65, 58 → 55): from
  about ten threads the solve is bound by its ~7,700 stages, not by bandwidth, and
  `first_steps_of_a_pile_up` (166 → 167 ms) does not see the 20-thread gain through its
  noise. Truck Town's rapier step: 0.161 → 0.163 ms (medians of eight interleaved runs,
  within the noise). Not done: half-precision twist distances (~1% of the traffic), variable-length
  point slots (the pile's chunks are all full), merging the warm start into the first
  solve (changes the Gauss–Seidel order), moving the restitution seeds and manifold ids
  further out (~2%), deriving the second body's angular Jacobian from the first's
  (changes the results).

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

* **Block layout for dense islands** (`staged_island_solver/blocks.rs`, new; chosen in
  `init.rs`, run through `contact_stages` in `mod.rs`). 500 cylinders spawned into one
  spot touch all 499 others (124,750 pairs), so the colour layout needs at least 499
  colours (553 here, plus 1,179 serial overflow chunks): ~7,700 synchronised stages a
  step, which limited the solve from about ten threads. The block layout cuts each
  island's bodies into `G` groups (odd, about eight bodies each, at most 63) and its
  contacts into one block per pair of groups. A pass runs the blocks as a round-robin
  tournament of `G` rounds, each round one stage whose blocks share no body, one worker
  per block: 61 stages a pass instead of 553 colours and the tail. Inside a block the
  contacts are ordered like a round-robin of its bodies, coloured greedily and streamed
  into SIMD chunks through a window of four open chunks (31,237 chunks against the colour
  layout's 31,403). This changes the Gauss–Seidel order, so the layout and the decision to
  use it depend only on the step's contacts, never on the worker count: a cost estimate
  at `LAYOUT_REF_WORKERS` against the colour layout and whole islands per worker, with
  early exits for steps with fewer than 32 colours, no body in 16 contacts or more, or a
  cheaper estimate before packing (settled piles, whose persistent colours fragment, stop
  at the degree check). Steps without blocks solve exactly as before.
  `box_piles_match_on_every_thread_count` now also checks 20 threads, and
  `dense_piles_use_blocks_on_every_thread_count` checks that a step with piles of 150, 9,
  6 and 5 boxes uses blocks and comes out bit-identical on 1, 3, 4 and 20 threads; the
  unit tests in `blocks.rs` check that complete blocks pack into the fewest chunks and
  that every contact is packed once into body-disjoint lanes. The poses of a pile-up's
  first steps change (`pile_up_profile`'s hash is the same on 1, 4 and 20 threads).
* **Large pair batches reserve once** (`geometry/narrow_phase/pair_management.rs`,
  `utils/mod.rs`). Registering a pile-up's ~125,000 new pairs grew the contact graph's
  edge vector (288 bytes an edge) by doubling, copying it and faulting its pages in on one
  thread. A batch of at least `LARGE_PAIR_BATCH` pairs now reserves the edges and the
  side vectors once, and `reserve_prefaulted` touches a fresh reservation of 4 MB or more
  on the thread pool in 256 KB blocks (safe code: it zeroes the spare capacity): pair
  registration ~20 → ~8.5 ms (first step of the 500 cylinders, 20 threads).
* **Deferred solver colouring in edge order** (`geometry/narrow_phase/{contacts,mod}.rs`).
  The begin-touch colouring read and wrote each pair in body order, a cache miss each.
  The transitions loop now notes which pairs take a colour (it reads each pair anyway),
  the colours are picked from the bodies' colour masks alone in the same `(min, max body,
  edge)` order (two counting passes instead of a sort from 4096 pairs), and written back
  in edge order on the thread pool: ~4.4 → ~3.5 ms for a pile-up's ~125,000 pairs (20
  threads). The colours are the same as before.

Measured together (`pile_up_profile`, 500 bodies spawned into a 0.2 m cube, before and
after interleaved, medians of 12 runs at a load of 2–5, 2026-12-10), the first step:

| | 1 thread | 4 threads | 20 threads |
|---|--:|--:|--:|
| Cylinders | 252.5 → 248.6 ms | 139.7 → 116.2 ms | 119.0 → 95.3 ms |
| — solver | 128.1 → 137.5 | 61.3 → 52.6 | 54.1 → 43.0 |
| — velocity resolution | 106.1 → 107.8 | 47.5 → 38.7 | 42.7 → 32.2 |
| — narrow phase | 92.6 → 80.2 | 53.8 → 40.8 | 44.6 → 31.4 |
| Boxes | 298.3 → 300.0 | 149.3 → 132.0 | 127.0 → 96.9 |
| Spheres | 208.5 → 209.9 | 128.1 → 102.3 | 114.8 → 83.8 |

On one thread the layout costs ~7 ms of assembly (22.4 → 29.7 ms) that the narrow phase
wins back. On 20 threads the velocity resolution is bound by memory bandwidth again
(~31 GB/s). The cylinders' second step also uses blocks: 46.3 → 44.3 ms on 20 threads,
181.2 → 173.4 on one (its solve 8.2 → 12.9 ms there); the third
step 17.2 → 14.6 ms on 20 threads. Sixteen settled piles of 200 boxes or spheres
(`PILEUP_PILES=16 PILEUP_BODIES=200 PILEUP_SKIP=60 PILEUP_STEPS=240`) never use blocks and
pay ~0.03–0.04 ms a step for the checks (the fetch of each contact's bodies for the degree
check; a parallel fetch from 2,048 contacts measured as noise). Truck Town's rapier step is
unchanged (0.143 → 0.140 ms, medians of eight interleaved runs, the same pose hash). Not
kept: prefetching the manifolds in the layout's fetch (slower: 2.5 → 4.2 ms on one thread
for the overflow); transparent huge pages for the contact update's buffers made no
difference.

**Position iterations** (`dynamics/solver/contact_constraint/position_correction.rs`,
new; `IntegrationParameters::num_position_iterations` and its
`position_correction_factor`, `normalized_position_correction_slop` and
`normalized_max_position_correction`; `generate`, `update` and
`correct_positions` of `contact_with_{twist,coulomb}_friction.rs`;
`staged_island_solver/{init,mod,worker}.rs`). rapier separates overlapping
bodies through a bias velocity capped at 3 m/s, so a pile spawned into one
spot kept its ~300,000 overlapping contacts for a dozen steps, and the bias
velocity threw the bodies out once they were apart. Like Jolt, the solver now
ends a step with position iterations: each contact point deeper than the slop
(2 cm) moves its bodies apart along the normal through the constraint's
Jacobian and inverse masses, in the solver's colour, island-unit or block order, so
the result is deterministic and the same on any number of threads. Only the
SIMD lanes that push move: renormalizing every lane's rotation whenever one
lane of its chunk pushed made a body's pose depend on its chunk mates, which
differ between the colour and island-unit layouts (chosen by thread count),
so piles of boxes (chunks mixing one- to four-point contacts) came out
differently on 1, 4 and 20 threads from their second step on
(`box_piles_match_on_every_thread_count` in
`pipeline/physics_pipeline/test_staged.rs`; spheres were unaffected). Where it
corrects a contact, that contact's velocity bias stops at the slop. A body
touching something the pass cannot move (fixed, kinematic or sleeping) is
anchored for the step and only the other bodies move off it, so a pile
spawned onto a floor is not pushed through it. The pass is off by default
(`num_position_iterations = 0`), and when enabled it runs only in steps where
some contact is deeper than the slop: resting stacks and ordinary contacts
stay bit-identical (`tests/position_correction.rs`). Ember enables two
iterations at factor 0.5 (`ember-physics`).

**Sleep after spawning** (`dynamics/rigid_body_set.rs`). The sleep check
compares each step's pose with the previous step's, which started as the
identity, so a body's first step read its spawn as a jump and a resting body
fell asleep one step after `time_until_sleep` (`tests/sleep_wake.rs`). The
previous pose now starts at the inserted pose.

Vehicles (`control/ray_cast_vehicle_controller.rs`): a wheel's
`roll_influence` and `skid_info` are public, so `ember-physics` can set the
roll influence vehicles are tuned with (Godot's `wheel_roll_influence`) and
scripts can read how much a wheel slips.

**The deferred tree optimisation's join runs queued work first**
(`pipeline/physics_pipeline/mod.rs`). A step hands the broad-phase tree
optimisation to the pool (`rayon::spawn`, which queues it on the stepping
worker's own deque) and joined it with a blocking channel `recv`. On an Apple
M1 the other workers went to sleep with the task still queued and
`projects/truck_town` hung for good. The join now runs whatever the pool has
queued (`rayon::yield_now`), the task included, and blocks only once nothing
is queued, when the task is running elsewhere or done.
`crates/ember-physics/tests/parallel.rs`
(`steps_finish_while_every_other_worker_is_busy`) keeps the other worker busy
so the task cannot leave the queue; the old join hangs there.

## parry3d 0.31.1 (Apache-2.0, `parry3d/LICENSE`)

rapier's collision detection. Its tests run the same way as rapier's
(`--manifest-path third_party/parry3d/Cargo.toml`, no extra features).

* **Exact contact between parallel cylinders**
  (`query/contact_manifolds/contact_manifolds_pfm_pfm.rs`, a
  `Cylinder`/`Cylinder` arm in `query/default_query_dispatcher.rs`). Two
  cylinders whose axes are parallel (an upright stack, a pile spawned without
  rotations: the 500 cylinders of `projects/physics_tests`) went through GJK
  and EPA, which converge slowly on the round side: ~40 µs a deeply
  overlapping pair, 33 EPA iterations. When the axes agree within 1e-5 m
  over the shapes' extent, `ParallelCylinders` computes the closest points
  directly (side against side, cap against cap, or rim against rim when
  apart) and hands them to the unchanged manifold construction (polygonal
  features, clipping, contact matching), so only the closest points and the
  normal come from the new code. When both overlap it picks the shallower
  way out, like EPA. Other poses and round cylinders still use GJK and EPA.
  `crates/ember-physics/tests/cylinder_contacts.rs` checks it against the
  exact answer and against EPA over thousands of poses, an upright tower
  and a pile coming apart.
* **Exact overlaps through flat faces and between crossing cylinder sides**
  (`query/contact_manifolds/contact_manifolds_pfm_pfm.rs`,
  `contact_support_map_support_map_or_exact` in
  `query/contact/contact_support_map_support_map.rs`; the dispatcher's
  generic convex arm goes through `contact_manifold_pfm_pfm_shapes`). When GJK
  finds two shapes without border radius overlapping and one of them is a
  cuboid or a cylinder, a certificate is tried before EPA: take the
  shallowest of their flat faces (normal `n`, the other shape's deepest point
  `p` below it at depth `d`); if the ball of radius `d` around `p` lies inside
  the face's shape, no move shorter than `d` separates them, so `d` along `n`
  is the exact depth. Two cylinders crossing side against side are certified
  the same way along their axes' common perpendicular (`r1 + r2 - dist`, when
  that perpendicular meets both sides within their heights and the ball fits
  in either cylinder). This covers a tilted cylinder, cone or hull resting on
  a box, a rim on a cap and crossing barrels; edges, rims against sides and
  deep overlaps still use EPA. Only the closest points and normal change;
  the manifold is built as before. `crates/ember-physics/tests/face_contacts.rs`
  checks the analytic depth of tilted and crossing barrels and agreement with
  EPA (depth within 2e-5 m, normals within 0.05°) over 18,000 random poses
  of six shape pairs. On 500 cylinders spawned into a 0.2 m cube and run for
  300 steps (`first_steps_of_a_pile_up` extended, 2026-12-09) it takes 14% of
  the EPA calls of steps 4–53 (2,441 → 2,105 a step; the pile is still
  tangled there, rims against sides) and 43–78% of the later ones (441 → 253,
  311 → 113, 227 → 60 a step), but the steps' wall time is unchanged (EPA was
  ~1 ms of thread time a step over 20 threads after the first 50 steps).
* **One EPA per thread** (`query/contact/contact_support_map_support_map.rs`).
  Each penetrating contact built a new EPA, whose vertex and face buffers
  grow to a few hundred entries; a thread-local one is reused (a fresh one
  only if it is already borrowed, which a support map would have to cause).
* **No heap copies per pair and step**
  (`contact_manifolds_{capsule_capsule,cuboid_capsule,cuboid_cuboid,cuboid_triangle,pfm_pfm}.rs`,
  `contact_manifolds_composite_shape_shape.rs`). The previous manifold
  points (at most four) are copied onto the stack instead of cloning the
  vector, and the mesh leaves near a shape are collected into a 16-entry
  `SmallVec`.
* **Cheaper box–mesh pairs** (`query/sat/sat_cuboid_triangle.rs`,
  `query/contact_manifolds/contact_manifolds_{cuboid_triangle,trimesh_shape}.rs`,
  serde/rkyv derives on `shape/triangle_pseudo_normals.rs`). A box resting
  above a mesh (each Truck Town car's chassis over the town) tests every
  triangle near it, and most stop at the box's face axes. That test took the
  triangle's support point along each of the six directions separately (two
  rotations and three dot products each); it now transforms the three
  vertices and the three axes once and picks the same vertex from one set of
  dot products per axis (negation is exact, so the result is the same bits;
  a unit test compares the two on 20,000 poses, ties included). The
  trimesh–shape workspace keeps each nearby triangle's internal-edge normal
  constraints (a face normal and three pseudo-normals, four square roots)
  while the set of nearby triangles is unchanged instead of normalizing them
  again each step, and a flipped pair's pose is inverted once a pair instead
  of once a triangle. `crates/ember-physics/tests/box_on_mesh.rs` checks that
  a reused workspace gives exactly a fresh one's manifolds and measures the
  pair: 1,440 → 1,220 ns a box–mesh pair (`box_on_mesh_narrow_phase`, 64
  boxes over a 40×40 grid, medians of five interleaved runs). In Truck Town,
  whose narrow phase is a small part of the step, rapier's step went from
  0.154 to 0.151 ms (`traffic_step` p50, 15 interleaved runs, near the
  noise). Calling the cuboid–triangle manifold directly instead of
  through the dispatcher (which inverts a pose and matches the shape types for
  every triangle) saved another ~1% there and was not kept: it would bypass a
  user's dispatcher.

The results are unchanged (the box–mesh changes bit for bit:
`traffic_step`'s pose hash is the same) except for parallel cylinders and certified
overlaps, whose contacts now come from the exact computation. 500 cylinders spawned into a 0.2 m cube
(`first_steps_of_a_pile_up` in `crates/ember-physics/tests/pileups.rs`, on a
loaded machine): the first step's contact update fell from 750–980 ms to
46–76 ms and the step from 1356 to 498 ms (median of five, interleaved);
the worst step of `projects/physics_tests`' cylinder stages is 3.7× shorter
(see its README).

## wgpu-hal 30.0.2 (MIT OR Apache-2.0, `wgpu-hal/LICENSE.{MIT,APACHE}`)

OpenGL fixes, all in `src/gles/`. Without them 29 of the renderer's tests
failed on Mesa's llvmpipe OpenGL (`WGPU_BACKEND=gl`) and NVIDIA's OpenGL
driver was not used at all; with them every one passes on both, in
parallel too. `crates/ember-renderer/tests/opengl.rs` checks each fix on an
OpenGL-only instance. The Vulkan, Metal and DirectX 12 backends are
untouched.

* **Sampled multisampled textures** (`mod.rs`, `conv.rs`, `queue.rs`,
  `device.rs`). A multisampled 2D texture that is also bound for sampling
  (`texture_multisampled_2d`) got the `TEXTURE_2D` target, so
  `glTexStorage2DMultisample` failed, every framebuffer using it was
  incomplete and every MSAA frame came out black. It now gets
  `TEXTURE_2D_MULTISAMPLE` (and no sampler state, which GL rejects there).
* **Texture copies of every layer, and from cube maps** (`queue.rs`).
  `copy_texture_to_texture` and `copy_texture_to_buffer` copied only the
  first layer of a multi-layer copy, attached a cube-map source as
  `TEXTURE_CUBE_MAP` (an error), and refused cube maps as the source of a
  readback. They now copy layer by layer, attaching cube faces by their face
  targets and array layers with `glFramebufferTextureLayer`. Reflection
  probes copy their captures into the probe atlas this way.
* **3D storage textures bind every slice** (`device.rs`). A `texture_storage_3d`
  was bound as a single layer of the image, so writes to every other slice
  were lost (volumetric fog rendered nothing). 3D views now bind layered.
* **One EGL context shared by several devices** (`egl.rs`). Every adapter an
  instance enumerates shares its EGL context, and Ember shares one instance
  per process (see `ember_renderer::context`). Two devices used from two
  threads at once made the context current on both (`EGL_BAD_ACCESS`, a
  panic inside wgpu). Making the context current now also takes a lock
  shared by every adapter of the instance (always before the adapter's own),
  so such devices take turns. Each device's vertex array was bound only when
  the device was created, so after another device of the instance was
  created (or dropped, deleting its array) every draw failed; the queue now
  binds its device's array at the start of every submission (`queue.rs`,
  `adapter.rs`, `mod.rs`).
* **Desktop OpenGL 4.x contexts** (`egl.rs`). wgpu asked EGL for exactly
  OpenGL 3.3. Mesa returns its newest version anyway, but NVIDIA's driver
  returned 3.3, whose downlevel flags lack cube-map arrays, so its GPUs were
  skipped on OpenGL. Contexts are now requested newest first (4.6, 4.5, 4.3,
  then 3.3).

Every changed file starts with `// Modified for Ember`, and each change is
marked with an `Ember:` comment. Check after an update whether upstream has
fixed these (then drop the patch) by running the renderer's tests on
llvmpipe: `__EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json
WGPU_BACKEND=gl cargo test -p ember-renderer`.

## minidump-writer 0.13.0 (MIT, `minidump-writer/LICENSE`)

The crash monitor (`ember_runtime::crash::monitor`, through `minidumper`)
writes minidumps with this crate. One macOS fix, in
`src/mac/task_dumper.rs`; Linux and Windows are untouched. The
crate's examples, changelog and repository files are dropped.

* **String reads stop at unreadable pages** (`TaskDumper::read_string`).
  A string was read with one `mach_vm_read` sized to the end of its VM
  region (at most 8 KiB). That call fails as a whole if any page in the
  range cannot be read. dyld keeps the main executable's path near the top
  of the main thread's stack, a few hundred bytes below a 16 KiB page that
  another task cannot read (seen on macOS 27.2 on an Apple M1). So the
  read failed, and the main module of every Ember minidump had no file
  name and the debug file `<Unknown>`, which left its frames impossible to
  symbolicate. The string is now read to the end of its page first, then
  one page at a time until its terminator. An unreadable later page ends
  an unterminated string, and an unreadable first page is still an error.
  `crates/ember-runtime/tests/crash_minidump.rs` checks on macOS (and
  Linux) that the player's dumps name `ember-player` among their modules.
