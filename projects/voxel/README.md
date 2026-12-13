# Strata

A small block-world sandbox: rolling hills, frost-capped ridges, dune
lowlands and trees, all generated at start-up, that you can walk on, dig
into and build on. It is Ember's worked example of **meshes built by
scripts at run time** (`entity.set_mesh_data`, see "Generated meshes" in
`docs/scripting-api.md`).

```sh
cargo run -p ember-runtime --bin ember-player -- --project projects/voxel
```

| Input | Action |
|-------|--------|
| Mouse | Look |
| WASD, Space, Shift | Move, jump, run |
| Left / right click | Break / place a block |
| 1–9, mouse wheel | Choose the block to place |
| F5 | Save (the edits come back the next time the game starts) |

## How it works

* `scripts/blocks.spk` (a module): block types, world size, the atlas
  layout and the terrain noise (seeded value noise, so the same seed always
  gives the same world). Its `test` blocks run in the editor's Test Runner.
* `scripts/terrain.spk` (on "World"): keeps the 128 × 48 × 128 world in one
  array, generates it 1024 columns a frame, and meshes it as 64 chunks of
  16 × 16 blocks. A chunk's mesh is one quad per block face that touches
  air, with texture-atlas coordinates and per-corner ambient occlusion in
  the vertex colours. The mesh collider each chunk adds once follows every
  rebuilt mesh. An edit rebuilds its chunk and the neighbours it touches
  before anything else; only the edits are saved, never the terrain.
* `scripts/player.spk` (on "Player"): a character-controller capsule with
  mouse look. The block under the crosshair is found by stepping through
  the grid along the view ray (Amanatides & Woo), so it is exact at edges
  and needs no physics query; a block is never placed inside the player.
* `tools/make_atlas.py` regenerates `assets/textures/atlas.png` and the
  hotbar icons. Every texture is procedural and original; each 16 px tile
  sits in a 32 px cell with its edges repeated outwards, so mipmaps never
  bleed one tile into the next.

`crates/ember-runtime/tests/voxel.rs` plays it headless: the world meshes
into chunks with colliders, the player walks, breaks and places blocks,
and saves.
