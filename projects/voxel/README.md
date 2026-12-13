# Strata

An endless block-world sandbox: rolling hills, frost-capped ridges, dune
lowlands and forests that go on in every direction, streamed in around you
as you walk or fly, that you can dig into and build on, and that you can
see 2048 blocks (128 chunks) out to the horizon. It is Ember's
worked example of **meshes built by scripts at run time**
(`entity.set_mesh_data`, see "Generated meshes" in
`docs/scripting-api.md`) and of streaming a world that has no edges.

```sh
cargo run --release -p ember-runtime --bin ember-player -- --project projects/voxel
```

| Input | Action |
|-------|--------|
| Mouse | Look |
| WASD, Space, Shift | Move, jump, run |
| F | Fly / walk (flying: Space up, C down, Shift fast) |
| Left / right click | Break / place a block |
| 1–9, mouse wheel | Choose the block to place |
| F5 | Save (the edits and where you are come back the next time) |
| F3 | Streaming statistics |

## How it works

* `scripts/blocks.spk` (a module): block types, the chunk layout
  (16 × 64 × 16 blocks), the atlas and the terrain noise. The terrain is a
  pure function of the seed and the column, so any chunk can be generated
  on its own, in any order, as often as it comes back into view;
  `height_grid` computes a whole grid of heights with each noise lattice
  value hashed once: a chunk's (exactly `ground_height`'s numbers, which a
  test checks), or a far-land tile's at a coarser step, where octaves too
  fine for the step are averaged out instead of aliasing. Its `test`
  blocks run in the editor's Test Runner.
* `scripts/horizon.spk` (a module): the far land. Beyond the chunks the
  land is drawn from its ground heights alone, in tiles of a quadtree:
  a level-l tile is 16 << l blocks wide and drawn as 32 × 32 stepped
  cells of its surface block (single blocks next to the chunks, 8-block
  cells at the edge of the view), with tree crowns as raised leaf cells.
  A tile closer than `lod_detail` (4) times its size splits into four, so
  a cell always covers about the same few pixels on screen; a level-1
  tile within the detail range splits into its chunks. A test walks the whole view to check that every point
  is drawn by exactly one tile or chunk. Tiles hang skirts to the bottom
  of the world along their borders, which hides the cracks where tiles
  of different levels meet. Like the chunks (below), tiles are greedy
  meshed: equal neighbouring tops merge into rectangles and equal walls
  into runs, each one quad repeating its block's tile once a block.
* `scripts/terrain.spk` (on "World") streams the world:
  * **Streaming.** Chunks within `detail_distance` (12 chunks, 192
    blocks) of the player are generated and meshed nearest first, a few
    per frame; chunks five beyond that are dropped, and their block arrays
    and entities go to the next chunks that load, so memory, entities and
    GPU meshes stay bounded wherever the player goes.
  * **Far land.** Out to `view_distance` (128 chunks, 2048 blocks) the
    view is about 700 far-land tiles, planned again whenever the player
    enters a new chunk and built nearest first from a pool of entities,
    for up to `tile_budget_ms` (2 ms) a frame (`fill_budget_ms`, 8 ms,
    while most of it is missing, after starting or a teleport). Nothing
    leaves the screen before what replaces it is built: a chunk that
    leaves the detail range stays until the tile over it is built, a tile
    that splits stays until its finer tiles and chunks are, a tile that
    merges until its parent is. Then the two cross-fade over `fade_time`
    (0.6 s) instead of popping: the new one is drawn at `fade = t` and
    the old one at `-t`, the renderer's dithered fade, which splits the
    pixels between them so neither flickers nor leaves a pixel empty. So
    the view never opens a hole, even flying at full speed (a test checks
    every few frames, counting the dither of every cross-fade). Fog fades
    the land into the sky at the edge.
  * **No edges.** Block coordinates are ints. The engine's float
    coordinates stay small through a floating origin: chunk entities sit
    at their corner minus the origin, and when the player is
    `recenter_distance` (256) blocks from the engine's zero the origin,
    every chunk and tile and the player move back together by whole
    chunks. Physics
    and rendering always work near zero at full precision, billions of
    blocks out (the limit is ±34 billion blocks, where chunk coordinates
    stop fitting their 32-bit half of a chunk key).
  * **Meshing.** A chunk and a one-block border copied from its
    neighbours make a padded grid, so the hot loop reads fixed offsets
    with no bounds checks; each block face that touches air gets atlas
    coordinates and per-corner ambient occlusion in its vertex colours.
    Layers under the lowest ground of the 3 × 3 chunks are buried and
    skipped. Faces are then **greedy meshed**: neighbours of the same
    block, direction and corner shading merge into one quad, which the
    block material (an atlas material, `atlas: (columns: 4, rows: 4,
    inset: 0.25)`) textures with its block's tile repeated once a block.
    A quad can only blend its four corners' shades, so evenly shaded
    faces merge into rectangles, faces shaded along one axis (the foot of
    a wall) into runs, and inner corners stay single. Merged quads reach
    a hair past their edges, which closes the one-pixel slivers the GPU
    can leave where a long edge meets the corners of smaller quads (a
    T-junction). That is about a third fewer triangles near by and in the
    far land. The hot functions keep their arrays in locals so the JIT
    compiles them. The meshers reuse their arrays, writing in place and
    pushing only past the end (a push is the slow way to grow an array in
    compiled code).
  * **Colliders** exist only on the 3 × 3 chunks around the player (the
    ring around that is built ahead, one chunk per frame), and follow
    every rebuilt mesh.
  * **Edits** rebuild their chunk and the neighbours they touch at once.
    Only edits are kept (and saved, with the seed and the player's column);
    the terrain always comes back from the seed.
* `scripts/player.spk` (on "Player"): a character-controller capsule with
  mouse look and flight. The block under the crosshair is found by
  stepping through the grid along the view ray (Amanatides & Woo), in
  origin-relative cells with int world coordinates, so it is exact at
  edges at any distance; a block is never placed inside the player. The
  player waits in the air until the ground under it has streamed in.
* `tools/make_atlas.py` regenerates `assets/textures/atlas.png` and the
  hotbar icons. Every texture is procedural and original; each 16 px tile
  sits in a 32 px cell with its edges repeated outwards, so mipmaps never
  bleed one tile into the next. The atlas material stops at the mipmap
  where that margin is half a texel, so even the far land's densely
  repeated tiles never sample a neighbouring cell (the cells are also
  grouped by colour in quarters and the spare cells repeat a tile of
  their quarter).

`crates/ember-runtime/tests/voxel.rs` plays it headless: the view streams
in with colliders only near the player and the far land fills it out to
the horizon, the player walks, breaks, places and flies, runs and flies
fast while no hole ever opens in the view (nor a pixel in a cross-fade),
runs until the origin moves and
chunks are recycled, teleports three billion blocks out and digs there,
and its edits and position survive a restart. With `--ignored` it measures streaming while flying at
36 m/s and the GPU cost of the landed view at 1080p:

```sh
cargo test --release -p ember-runtime --test voxel -- --ignored --nocapture
```
