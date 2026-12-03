---
name: ember-game-builder
description: Use when asked to build, modify, test or export a game with the Ember editor (e.g. "make me Tetris/Pong/a platformer"). Drives the editor through its JSON-RPC API with ember-ctl - creating entities and Spark scripts, running play mode with simulated input, verifying state and screenshots, and exporting.
---

# Building games with the Ember editor API

Everything a human can do in the editor is available over JSON-RPC
(`docs/rpc.md`). Use the `ember-ctl` client; it handles auth.

## 0. Start

```sh
cargo build -p ember-editor -p ember-runtime          # builds ember-editor, ember-ctl, ember-player
ember-editor new games/pong --name "Pong" --template empty  # blank project (default: the starter game)
ember-editor --project games/pong --headless &        # or without --headless to watch in the GUI
alias ectl='target/debug/ember-ctl -p games/pong'
ectl editor.info
ectl rpc.methods                                      # full method list
ectl script.api                                       # Spark engine API reference
```

The user may already have the GUI editor open: then just use `ectl` against
that project — changes appear live.

## 1. Plan the game
Decide entities (camera, light, actors, walls), which need physics
(`rigid_body` + `collider`) vs. pure script movement, and one Spark script per
behaviour. Prefer `kinematic`/script-driven movement for grid games (Tetris,
Snake) and dynamic bodies for physics games.

## 2. Build the scene
```sh
ectl entity.create '{"name": "Paddle", "components": {
  "transform": {"translation": [0, 0.5, 6], "scale": [3, 0.5, 0.5]},
  "mesh_renderer": {"mesh": {"Primitive": "Cube"}, "material": {"base_color": [0.2, 0.6, 1, 1]}},
  "rigid_body": {"body_type": "KinematicPosition"},
  "collider": {"shape": {"Box": {"half_extents": [0.5, 0.5, 0.5]}}},
  "tags": ["paddle"]}}'
ectl component.patch '{"id": 7, "component": "transform", "value": {"translation": [1, 0.5, 6]}}'
ectl component.list                 # defaults/shapes of every component
ectl scene.set_settings '{"patch": {"gravity": [0, 0, 0]}}'
```
Physics extras are plain components too: `joint` (Fixed/Hinge/Slider/Ball/
Distance/Spring between two bodies), `character_controller` (kinematic
walkers moved with `move_and_slide`) and `mesh_collider` (TriMesh/ConvexHull
of a mesh, or a Heightfield). Name collision layers with
`ectl physics.set_layers '{"layers": ["default", "player", "enemy"]}'` and set
`collider.layers`/`collider.mask` bits.
Reusable objects: build once, `prefab.create` (the entity becomes a linked
instance), place more with `prefab.instantiate`, spawn from scripts with
`world.instantiate("prefabs/x.prefab.ron", pos)`. Edits to an instance are
overrides (`prefab.overrides`); push them to every copy with `prefab.apply`
or undo them with `prefab.revert`; edit the prefab itself with
`prefab.edit` / `scene.save` / `prefab.close`.

## 3. Write scripts
```sh
ectl script.write '{"path": "scripts/paddle.spk"}' --file source=paddle.spk   # source text from a local file
ectl component.set '{"id": 7, "component": "script", "value": {"path": "scripts/paddle.spk"}}'
ectl script.check '{}'              # compile everything; diagnostics have line/col
```
`script.write` refuses code with errors (returns diagnostics) unless
`"force": true`. See the `spark-scripting` skill for the language.

## 4. Play and verify (deterministic)
```sh
ectl play.start
ectl input.key '{"key": "Right", "down": true}'
ectl play.step '{"frames": 30}'
ectl input.key '{"key": "Right", "down": false}'
ectl entity.get '{"id": 7}'                 # transform, world_transform, live script_fields
ectl script.fields '{"id": 7}'
ectl script.set_field '{"id": 7, "name": "lives", "value": 1}'   # stage a situation live
ectl input.mouse_motion '{"dx": 40, "dy": 0}'   # mouse-look (relative motion)
ectl input.scroll '{"y": -1}'                   # mouse wheel
ectl log.read '{"since": 0}'                # prints and runtime errors (with line numbers)
ectl render.screenshot '{"path": "/tmp/shot.png", "camera": "game"}'   # then look at the PNG
ectl play.stop                              # discards play-mode changes
```
Expose game state as `export var` fields (score, lives, game_over) so you can
assert on it via `script.fields`. Always check `log.read` for errors after
stepping. Scripts hot-reload on `script.write` while playing.

## 5. Save and ship
```sh
ectl scene.save
ectl script.check '{}'
ember-editor export --project games/pong --out dist/pong   # needs ember-player built
ember-editor export --project games/pong --out dist/pong-win --target windows  # needs a Windows player (`ectl export.targets` says how)
```

## Pitfalls
- Entity ids come back from `entity.create`; names are not unique.
- Enum JSON: `{"Primitive": "Sphere"}`, `{"Sphere": {"radius": 0.5}}`, `"Dynamic"`.
- Colliders scale with the entity's transform scale.
- `play.step` uses dt = 1/60 by default; physics runs at the project's fixed rate.
- `world.destroy` is deferred to the end of the frame (`valid()` turns false immediately).
- Headless play mode runs in real time: `play.pause` first, then `play.step`, for
  deterministic sequences and screenshots.
