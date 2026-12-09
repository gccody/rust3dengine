# Navigation

Ember's navigation system bakes a navigation mesh (navmesh) from the scene's
static geometry, finds smooth paths on it, and moves agents along them while
they avoid each other — the equivalent of Unity's NavMesh, Unreal's Recast
integration or Godot's NavigationServer3D.

| Layer | Where | What |
|-------|-------|------|
| Algorithms | `crates/ember-navigation` | Baking, the tiled navmesh, queries, links, obstacles, crowd, serialisation. Depends only on `glam` and `thiserror`. |
| Game loop | `ember-runtime/src/navigation.rs` | Collects scene geometry, loads or bakes the navmesh at play start, moves agents each fixed step, carves obstacles. |
| Scripting | `ember-runtime/src/bindings_nav.rs` | The `nav` module, agent methods and `on_destination_reached()` ([scripting-api.md](scripting-api.md#navigation)). |
| Editor | `ember-editor/src/core/navigation.rs` | `nav.bake`, `nav.info`, `nav.clear`, `nav.path`, `nav.debug` ([rpc.md](rpc.md)) and debug geometry for the viewport. |

## Components

All are plain data in `ember-core/src/navigation.rs`, saved in scenes,
undoable and reflected over RPC like every other component.

* **`nav_mesh_surface`** — the scene's navmesh: bake settings
  (`agent_radius`, `agent_height`, `max_slope_degrees`, `step_height`,
  `cell_size`, `cell_height`, `min_region_area`, `merge_region_area`,
  `max_edge_length`, `max_edge_error`, `detail_sample_distance`,
  `detail_max_error`, `tile_size`), which geometry to bake (`geometry`,
  `layers`), an optional bake box (`bounds`, half size around the entity; zero
  bakes everything), the baked asset (`baked_path`), the fallback
  (`bake_at_runtime`) and the cost of each area type (`area_costs`). The
  lowest-id entity with this component defines the scene's navmesh.
* **`nav_agent`** — `speed`, `acceleration`, `angular_speed` (degrees/s; 0
  never turns), `radius`, `height`, `stopping_distance`, `area_mask`,
  `avoidance_priority` (0 most important … 99), `avoidance`, `auto_move`,
  `base_offset` (height of the entity origin above the surface, e.g. half a
  capsule).
* **`nav_obstacle`** — `shape` (`Box(half_extents)` or
  `Cylinder(radius, height)`, local space, scaled with the entity), `center`,
  `carve`, `move_threshold`.
* **`nav_link`** — `start`, `end` (local space, so links move with their
  entity), `bidirectional`, `cost` (multiplier of its length), `area`,
  `radius` (how far each end may be from the mesh), `teleport`.
* **`nav_area`** — `area` id for the entity's baked geometry, or with
  `volume` (half size) a box that paints the walkable surface inside it.

### Settings guide

Start from the defaults (agent 0.4 m × 1.8 m, 45°, 0.4 m steps, 0.2 m cells).
`cell_size` around half the agent radius and `cell_height` around half the
cell size are the usual trade-off; halving the cell size makes bakes about four
times slower. `tile_size` (cells) bounds memory and decides how much a carving
obstacle rebakes: 32–64 for dynamic scenes, up to 128 for large static worlds.
Invalid values are rejected by name (`agent_height must be at least 3 cell
heights`, …).

Doorways and gaps: the bake erodes the walkable area by `agent_radius` from
every wall, so an opening is walkable only when it is wider than the agent's
diameter plus about a cell on each side. With the defaults a 1.0 m doorway
closes (the path stops at the wall, `partial: true`); 1.2 m, the editor's
**Wall with Door** default, is the narrowest that stays open. For a bigger
agent widen the doors, or bake a separate surface with smaller agents.

## What gets baked

Geometry is **static** when neither the entity nor an ancestor has a rigid
body other than `Fixed`. Entities with a `nav_agent` or `nav_obstacle` (and
their children) are never baked.

* `geometry: Colliders` (default): static, non-sensor colliders whose
  `layers` intersect the surface's `layers` mask — box, sphere, capsule and
  cylinder shapes and mesh colliders (triangle meshes, convex hulls,
  heightfields, inline point and triangle lists, glTF collision meshes),
  sized exactly as the physics sizes them. What agents walk on
  is what they collide with.
* `geometry: Meshes`: static mesh renderers (render geometry), for levels
  without colliders.
* `geometry: Both`.

Primitive shapes and convex hulls are baked as **solids**: their inside is
filled, so the floor under a crate never becomes a walkable island inside it.
Triangle meshes and heightfields are surfaces.

## Baking and loading

* In the editor, `nav.bake` (or the GUI's bake button) bakes the edited scene
  and writes `baked_path` (default `navmesh/<scene>.navmesh`), recording the
  path in the surface as an undoable edit. `nav.info` reports `stale: true`
  once geometry or settings change after a bake.
* At play start the asset is loaded and validated. If there is none (or it is
  damaged) and `bake_at_runtime` is on (the default), the scene is baked on the
  spot; the console says which happened. With `bake_at_runtime` off and no
  asset, navigation is unavailable: a warning is logged, queries return empty
  results and `set_destination` returns `false`.
* `.navmesh` files ship with exported games like any other asset.

In the GUI editor, the NavMesh Surface inspector shows the bake summary
("Baked: N polygons in M tiles") with Bake and Clear buttons, also found
under Edit › Navigation and in the command palette. The scene view overlays
the baked navmesh (polygon outlines and an area-coloured fill, links,
obstacles) while a navigation component is selected, or always with View ›
Navigation mesh. The overlay is rebuilt only when `nav_revision` changes or
obstacles and links move. Every navigation component has its own inspector
title and icon. `nav_obstacle.shape` switches between box and cylinder, and
`nav_area.volume` is an optional box size.

## The pipeline

Baking follows Recast. Per tile (with a border of padding cells borrowed from
the neighbours):

1. **Voxelise** triangles into a heightfield of solid spans; solids fill their
   columns. Triangles steeper than `max_slope_degrees` are not walkable.
2. **Filter**: low obstacles within `step_height` become walkable (stairs,
   curbs), ledges with drops deeper than `step_height` and spans with less than
   `agent_height` of head room are removed.
3. **Compact** the walkable open space, connect neighbours within
   `step_height`, cut holes for carving obstacles and `nav_area` volumes of
   area 0, **erode** by `agent_radius`, paint area volumes.
4. **Watershed regions** over the distance field; islands smaller than
   `min_region_area` are dropped and small regions merged.
5. **Contours** traced along region borders, simplified within
   `max_edge_error` and `max_edge_length`; regions with holes are bridged.
6. **Polygons**: ear-clipped and merged into convex polygons (≤ 6 vertices).
7. **Detail meshes** sample the surface every `detail_sample_distance` and keep
   it within `detail_max_error`, so heights on slopes and terrain are right.

Tiles are baked in parallel and stitched by matching their border edges;
the result never depends on thread count or order (bakes are byte-identical).
Work is bounded: more than `max_cells` voxel columns, `max_spans_per_tile`
spans in a tile or `max_triangles` input triangles is a typed error, never an
out-of-memory abort.

## Queries

A* runs over the polygon graph (costs: distance × area cost; the heuristic
uses the cheapest included area, so it stays admissible), then the corridor
is string-pulled with the funnel algorithm and shortcut wherever a walkability
raycast proves a straight line exists. When the goal is unreachable (or off
the mesh) the path leads to the explored polygon closest to it and is marked
**partial**. Other queries: nearest point, walkability raycast (stops at the
mesh edge, returns the wall normal), random points (area-weighted, optionally
reachable within a radius) and path length.

**Area types** 0–31: 0 is never walkable, 1 is the default. Costs come from
`nav_mesh_surface.area_costs` and `nav.set_area_cost`; agents exclude areas
with `area_mask`.

**Off-mesh links** attach each end to the nearest polygon within `radius`;
A* uses them like edges. Agents traverse them in a straight line at their
speed (or instantly with `teleport`); `is_on_nav_link()` tells scripts to play
a jump or climb animation.

## Agents and crowds

Each fixed step (after `on_fixed_update`, before physics) the runtime:

1. syncs every agent from its entity (physics may have pushed it),
2. re-plans agents whose destination changed or whose corridor became invalid
   (a carved tile, a moved link) — at most 64 searches per step,
3. steers towards the next path corners, slowing down to stop at
   `stopping_distance`; separation pushes crowding agents apart; **ORCA**
   (optimal reciprocal collision avoidance) picks the velocity closest to the
   desired one that avoids every neighbour (and non-carving obstacle) for 1.5 s,
   sharing the effort by `avoidance_priority`,
4. integrates with the `acceleration` limit, resolves overlaps and slides
   along walls on the mesh,
5. moves the entity: through its **character controller** if it has one,
   its **velocity** if it has a dynamic rigid body, its **transform**
   otherwise (kinematic bodies follow their transform),
6. calls `on_destination_reached()` once per destination. Agents pushed off
   their goal after arriving drift back to it; an agent whose last metre is
   blocked by a crowd arrives once within a radius of its stopping distance.

Agents update in ascending entity id order and all velocities are computed
before any agent moves, so crowds are deterministic.

## Obstacles

Carving obstacles rebake the tiles under them when they move farther (or turn
more) than `move_threshold`; the geometry is collected the first time an
obstacle carves. Agents whose corridors crossed the rebaked tiles re-plan.
Removing or moving the obstacle away restores the exact original tiles. If the
baked asset no longer matches the scene's extent, carving is disabled with a
console warning (rebake to fix) and obstacles only steer agents.

## File format

`.navmesh` files are little-endian: magic `EMBNAVMS`, format version, bake
settings, input fingerprint, tile grid, area costs, tiles (vertices, polygons
with neighbour and portal flags, detail meshes) and an FNV-1a checksum. The
decoder checks every count against the remaining bytes before allocating,
validates every index and float and the settings, and returns a typed error for
anything wrong; it never panics (fuzz-tested). Off-mesh links are not stored;
they come from the scene.

## Performance

Measured on a 20-thread desktop (`cargo test --release -p ember-navigation
--test perf -- --ignored --nocapture` and `cargo test --release -p
ember-runtime --test navigation -- --ignored --nocapture`):

| Workload | Time |
|----------|------|
| Sandbox navigation lab (bounds as authored) | 2.5 ms |
| Whole sandbox scene | 3.8 ms |
| 200 m × 200 m level (rolling terrain + 307 buildings, 23.7k triangles, 256 tiles of 64 cells at 0.2 m) | 62 ms on all cores, 489 ms on one |
| 1,000 path queries between random points on it (mean path 102 m) | 78 ms total, 0.08 ms each |
| Crowd of 1,000 agents on it | 4.8 ms per update |

## Known limitations

* Off-mesh links are traversed in a straight line; there is no built-in
  parabolic jump or climbing animation (scripts can check `is_on_nav_link()`).
* One navmesh per scene, baked for one agent size; agents with a different
  radius use it as is (their avoidance radius still applies).
* Carving obstacles rebake whole tiles synchronously in the fixed step (about
  1–3 ms per 64-cell tile); many fast-moving carving obstacles should be
  non-carving instead.
* Area volumes are boxes; there are no convex-polygon volumes.
* Agents face their motion by yaw only and replace the entity's rotation with
  an upright one.
