# Strata

An endless block-world sandbox: rolling hills, frost-capped ridges, dune
lowlands and forests that go on in every direction, streamed in around you
as you walk or fly, that you can dig into and build on. It is Ember's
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
  `chunk_heights` computes a whole chunk's heights with each noise lattice
  value hashed once (and gives exactly `ground_height`'s numbers, which a
  test checks). Its `test` blocks run in the editor's Test Runner.
* `scripts/terrain.spk` (on "World") streams the world:
  * **Streaming.** Chunks within `view_distance` (10 chunks, 160 blocks)
    of the player are generated and meshed nearest first, a few per frame;
    chunks two beyond the view are dropped, and their block arrays and
    entities go to the next chunks that load, so memory, entities and GPU
    meshes stay bounded wherever the player goes. Chunks just outside the
    view stay meshed but hidden, so turning back shows them at once.
  * **No edges.** Block coordinates are ints. The engine's float
    coordinates stay small through a floating origin: chunk entities sit
    at their corner minus the origin, and when the player is
    `recenter_distance` (256) blocks from the engine's zero the origin,
    every chunk and the player move back together by whole chunks. Physics
    and rendering always work near zero at full precision, billions of
    blocks out (the limit is ±34 billion blocks, where chunk coordinates
    stop fitting their 32-bit half of a chunk key).
  * **Meshing.** A chunk and a one-block border copied from its
    neighbours make a padded grid, so the hot loop reads fixed offsets
    with no bounds checks; each block face that touches air becomes a quad
    with atlas coordinates and per-corner ambient occlusion in its vertex
    colours. Layers under the lowest ground of the 3 × 3 chunks are buried
    and skipped. The hot functions keep their arrays in locals so the JIT
    compiles them.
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
  bleed one tile into the next.

`crates/ember-runtime/tests/voxel.rs` plays it headless: the view streams
in with colliders only near the player, the player walks, breaks, places
and flies, runs until the origin moves and chunks are recycled, teleports
three billion blocks out and digs there, and its edits and position
survive a restart. With `--ignored` it measures streaming while flying at
36 m/s:

```sh
cargo test --release -p ember-runtime --test voxel -- --ignored --nocapture
```
