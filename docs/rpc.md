# Editor control API (JSON-RPC 2.0)

The Ember editor — windowed or `--headless` — runs a JSON-RPC 2.0 server so
that tools and AI agents can drive *every* editor feature: inspect and edit
scenes, write and compile Spark scripts, run play mode deterministically with
simulated input, take screenshots and export games.

## Connecting

* Transport: TCP on `127.0.0.1` only, one JSON object per line (UTF-8,
  newline-terminated, max 16 MiB per request).
* On start the editor writes `<project>/.ember/editor.json`:
  `{"port": 41234, "token": "…", "pid": 1234}` (removed on exit).
* Each connection must first call `session.auth` with that token (unless the
  editor was started with `--no-auth`).
* Requests are executed on the editor's main thread, one at a time, so every
  call sees a consistent state.

The `ember-ctl` client does all of this for you:

```sh
ember-editor --project my_game --headless &     # or without --headless for the GUI
ember-ctl -p my_game editor.info
ember-ctl -p my_game entity.create '{"name": "Ball", "components": {"mesh_renderer": {"mesh": {"Primitive": "Sphere"}}, "rigid_body": {}, "collider": {"shape": {"Sphere": {"radius": 0.5}}}}}'
ember-ctl -p my_game play.start
ember-ctl -p my_game play.step '{"frames": 120}'
ember-ctl -p my_game entity.get '{"id": 5}'
ember-ctl -p my_game render.screenshot '{"path": "/tmp/shot.png"}'
```

Raw protocol example:

```json
{"jsonrpc": "2.0", "id": 1, "method": "session.auth", "params": {"token": "…"}}
{"jsonrpc": "2.0", "id": 1, "result": {"authenticated": true}}
{"jsonrpc": "2.0", "id": 2, "method": "entity.list", "params": {"tag": "enemy"}}
{"jsonrpc": "2.0", "id": 2, "result": [{"id": 7, "name": "Goblin", "parent": null, "components": ["name", "tags", "transform"]}]}
```

## Security model

* The server only listens on the loopback interface.
* The session file is created with permissions `0600` (owner only) on Unix;
  holding the token is equivalent to being the user running the editor.
  Methods that accept paths (`render.screenshot`, `export.game`) may write
  outside the project for that reason, just like the user's own shell.
* `asset.write`, `script.write` and `scene.save` only accept normalized
  project-relative paths and refuse hidden files/directories (`.git`,
  `.ember`, ...).
* Requests are limited to 16 MiB and at most 32 connections are served at
  once.

## Errors

| Code | Meaning |
|------|---------|
| -32700 | Parse error (invalid JSON) |
| -32600 | Invalid request |
| -32601 | Unknown method |
| -32602 | Invalid params (missing/ill-typed parameter, unknown entity or component) |
| -32603 | Internal error |
| -32000 | Operation failed (e.g. script compile errors — `data.diagnostics` lists them with line/column; saving over a file that changed on disk — `data.conflict: true`) |
| -32001 | Not authenticated |

## Values

* Entity ids are integers. Components use the snake_case names and JSON
  shapes of the scene format (`transform`, `mesh_renderer`, `rigid_body`, …);
  `component.list` returns every component with its default value.
* Vectors are arrays (`[x, y, z]`), quaternions `[x, y, z, w]`, colors
  `[r, g, b, a]` in linear space.
* Enum values use externally tagged JSON: `{"Primitive": "Cube"}`,
  `{"Box": {"half_extents": [0.5, 0.5, 0.5]}}`, `"Dynamic"`.
* Script field values in `script.fields` / `entity.get` are plain JSON;
  entity references appear as `{"entity": 12}`.

## Play mode

`play.start` copies the edited scene into a running game; edits made through
the API while playing affect the running game only and are discarded by
`play.stop`. `play.step` advances an exact number of frames (default dt
1/60 s) and works while paused, which makes automated tests deterministic.
`input.key` / `input.mouse_*` / `input.scroll` feed the game's input exactly
like a keyboard: press a key, step frames, release it. For first-person
mouse-look use `input.mouse_motion` (relative motion, like a locked cursor);
`input.mouse_move` sets an absolute cursor position. `script.set_field`
changes a live exported field to stage a situation (give the player 1 HP,
disable a spawner) without editing the scene.

Gamepads are simulated the same way: `input.gamepad_connect` plugs in a
virtual pad and returns its id, `input.gamepad_button` / `input.gamepad_axis`
drive it and `input.gamepad_disconnect` unplugs it (held buttons are
released, as with a real cable pull). `input.text` types text for name-entry
fields, and `input.action` reports the state of an input action (from the
project's `input.ron`) after the last frame (with `player`, one local
player's instance), so a test can check bindings without a script.

`input.actions` lists the project's action map and `input.set_action`,
`input.remove_action`, `input.set_context` and `input.remove_context` edit
`input.ron` with the same validation the game applies (a running game
hot-reloads it). `input.rebind` / `input.reset_bindings` change the running
game's bindings the way its controls menu would, leaving the file alone.
The editor's **File > Input Actions…** dialog makes the same edits.

### Online games in play mode

`play.set_clients {count: 2}` makes the next `play.start` host the game on a
free UDP port of this machine and join two headless clients to it, each a
complete game inside the editor stepped with the host (`play.step` steps
them too). `play.clients` shows who is connected, `play.client_entities`
what a client sees (every networked entity, its owner and whether it is the
client's own) and `play.client_call` runs a script function in a client, so
a test can drive a two- or three-player game deterministically. With
`windows: true` the clients are `ember-player` windows instead (for people
to play; they cannot be inspected). `loss`, `latency_ms`, `jitter_ms`,
`duplicate` and `reorder` simulate a bad network. See `docs/multiplayer.md`.

### Save games in play mode

Play mode never touches the shipped game's save files by default: saves and
preferences go to an in-memory store that lives as long as the editor (so
"save, stop, play again, load" works). `save.mode` switches to
`"project"` (slots in `<project>/.ember/saves`, preferences in
`<project>/.ember/prefs`, persistent) or `"user"` (the real per-user
directory of the exported game). A running game switches at once and keeps
its current save document and preferences; slots are then read from and
written to the new store.
`save.list`, `save.read` and `save.clear` inspect and reset whichever store
is selected, with or without a running game; `save.write` seeds a slot (or
the preferences) in the form `save.read` returns, so a test can start from a
prepared save, and `save.delete` removes one slot. `save.working` returns
the running game's document before it is committed. The editor's Saves
panel (View → Saves, or Play → Saves Inspector) shows the same data.
## Animation

`model.import` brings a glTF/GLB model into the scene; if it has animations its
root gets an `animator` component (`source`, `nodes`, `autoplay`, `speed`,
`looping`, `root_motion`, `events`), editable with `component.patch` like any
other component (e.g. `{"autoplay": "walk"}` or an event marker
`{"events": [{"clip": "walk", "name": "step", "time": 0.4}]}`).
`animation.clips` lists the clips, `animation.preview` poses the model at a
clip time (undoable in edit mode, a seek in play mode) and `animation.state`
reports layers, times and crossfade weights while playing.

Animation graphs (`.animgraph.ron` state machines, see `docs/animation.md`)
are created with `animgraph.create` (from a model's clips), read and written
whole with `animgraph.get` / `animgraph.set` (one undo step per write; while
playing the running animators reload it) and attached with
`animgraph.assign` (the animator's `graph` field). In play mode
`animgraph.state` shows each layer's current state, transition progress and
blend weights, and `animgraph.set_parameter` drives the parameters like a
script would. Without playing, `animgraph.preview` runs the
graph (or one clip) on its model in a preview world of its own: set
parameters, step time, scrub a clip, toggle root motion, and read the
same state back.

`play.pause` also pauses game audio (sounds on unpausable buses such as `ui`
keep playing) and `play.stop` silences everything. `audio.state` shows every
voice, bus and cached clip of the running game, so tests can check what is
audible without a sound card; `audio.set_bus` drives the mixer.
## Material graphs

Node materials (`.matgraph`, see [materials.md](materials.md)) are created with
`matgraph.create`, read and written whole with `matgraph.get` / `matgraph.set`, or
edited node by node with `matgraph.add_node`, `matgraph.set_node`, `matgraph.connect`,
`matgraph.disconnect` and `matgraph.remove_nodes` (one undo step each).
`matgraph.nodes` lists every node kind with its pins. Every write returns the graph's
`check`: its errors on their nodes, its parameters and the generated WGSL.
`matgraph.create_material` makes a material asset that uses the graph; set its
parameters with `material.write` (`shader_params`) or make instances with
`material.create_instance`.

## Mesh painting

The paint methods use the scene view's paint brush (see
[editor-reference.md](editor-reference.md#mesh-painting)): `paint.stroke` dabs a brush
along world-space points onto the objects' vertex colours or onto a PNG texture their
materials use, `paint.fill` fills, `paint.sample` reads a colour back (the eyedropper),
`paint.textures` lists what can be painted and `paint.create_texture` makes and assigns a
fresh texture. Each call is one undo step; texture writes are undone with the file.

## Animation retargeting

The `retarget.*` methods drive the Retarget Animations window (see
[animation.md](animation.md#retargeting)): `retarget.preview` shows a source model and a
target model side by side playing the same clip, the target's retargeted with a bone map
that is not saved yet (repeat the call with a changed `bone_map` to see a fix);
`retarget.apply` stores the source in the target's import settings and `retarget.bake`
writes the retargeted clips to a .glb of their own. `model.retarget_report` gives the same
bone match without a preview.

## Sequences

Cinematics (`.sequence`, see [sequencer.md](sequencer.md)) are created with
`sequence.create` and read or written whole with `sequence.get` / `sequence.set`.
`sequence.key_transform`, `sequence.key_property`, `sequence.key_setting` and
`sequence.add_camera_cut` key what the scene holds now at a time, creating the track
the first time (one undo step each); `sequence.fields` lists what an entity can key.
`sequence.sample` reads the values at a time, `sequence.preview` shows them in the
editor viewport without changing the scene, and `sequence.render` renders the
sequence to frames (and a video with ffmpeg). In play mode `sequence.control` plays,
pauses, stops and seeks a Sequence Player.

## Look development

Material assets (`.material.ron`, every field of a mesh renderer's `material`) are
created with `material.create`, read with `material.read` and patched with
`material.write` (only the given fields change; unknown fields are rejected). A
mesh renderer references one through its `material_asset` field (set it with
`component.patch`); running editors and games hot-reload edited files.
`material.extract_gltf` turns a glTF model's materials into material assets and
its textures into PNG files next to it (or in `out_dir`); with `assign` the
model's import settings bind them (its material remap, matched by glTF material
name): every instance of the model, in every scene, renders with them. An instance
overrides a primitive through its `material_slots` (keyed by glTF material in
`material_slot_names`, its name or a generated `#<n>` / `#<n>:<name>` key for
unnamed and duplicate names, so a re-exported model with its primitives in another
order keeps them); `assign` with entity ids writes those too. A mesh renderer's `material_overrides`
(`metallic`, `roughness`, `emissive`, `emissive_strength`, `normal_scale`,
`occlusion_strength`, `uv_transform`) replace single parameters of whatever
material applies, keeping its textures; `material.effective` reports the values
an entity really renders with.

Custom material shaders: a material's `shader` names a built-in preset
(`builtin:ramp`, `builtin:triplanar`, `builtin:vertex_blend`, `builtin:wind`,
`builtin:dissolve`; listed by `shader.presets`) or a project `.wgsl` file, and its
`shader_params` map holds the values of the parameters the shader declares and its
`shader_textures` map the texture paths of the textures it declares.
`shader.check` compiles a shader as the runtime will and returns its parameters and
textures or its error with the line; `shader.create` writes an editable copy of a preset (or a
starter template). See [custom-shaders.md](custom-shaders.md).

`asset.import` copies outside files into the project. Models keep import
settings (`<model>.import.ron`: `scale` and `up_axis`, baked into the model so
every instance follows a change; the extracted or assigned `materials` every
instance renders with unless it sets a slot; normals, tangents, mesh
optimisation and generated levels of detail, applied every time the model
loads; generated colliders, applied by later placements); read and change them
with `model.import_settings` / `model.set_import_settings`. `model.dimensions`
reports a model's size with a scale suggestion when it looks implausible, and
`model.split` turns a kit of separate top-level objects into one prefab each. Textures have import settings too
(`<image>.import.ron`: colour space, largest size, mipmaps), read and changed
with `texture.import_settings` / `texture.set_import_settings`; see
`docs/renderer.md` ("Import settings").

`render.screenshot` accepts `view` to capture a debug view (`unlit`, `normals`,
`roughness`, `metallic`, `ambient_occlusion`, `lighting_only`,
`indirect_lighting`, `reflections`, `wireframe`, `overdraw`, `light_complexity`,
`lightmap_density`, `false_color`;
`render.debug_views` lists them), e.g.
`ember-ctl -p my_game render.screenshot '{"camera": "editor", "view": "normals"}'`.
Fog, color grading, eye adaptation and MSAA are scene settings
(`scene.get` / `scene.set_settings`, `environment.fog`, `environment.grading`,
...); spot lights are the `spot_light` component.

Stylised materials (`material.stylized`: toon bands, rim light, outlines), camera
depth of field (`camera.depth_of_field`), reflection probes (`reflection_probe`)
and post-process volumes (`post_process_volume`) and decals (`decal`) are component data, authored with
`entity.create` / `component.patch`. Probes capture themselves when they appear or
move; `render.bake_probes` recaptures them all after the surroundings changed.
Color gradings start from built-in presets (`render.grading_presets`), are applied
to the scene, a volume or a camera with `render.apply_grading`, and are saved and
reused as `.grading.ron` profiles (`render.save_grading`, then
`render.apply_grading` with `profile`).

Area lights (`area_light`: rectangle or disc panels) and irradiance volumes
(`irradiance_volume`: a box of baked light probes for bounce light) are components
too. A volume does nothing until it is baked: `lighting.bake` queues the bake,
`lighting.bake_status` reports its progress (the editor's renderer captures a few
probes per frame, so poll it), and the result lands in an `.irradiance` file next to
the scene that the volume's `data` then points to (a dynamic volume's bake also saves
what its probes see in a `.surfaces` file beside it, so the game relights it at once). Volumetric fog,
screen-space reflections and screen-space GI are scene settings (`environment.volumetric_fog`,
`environment.ssr`, `environment.ssgi`), also reachable with `lighting.environment` /
`lighting.set_environment`:

```sh
ember-ctl -p my_game entity.create '{"name": "Room GI", "components": {"irradiance_volume": {"size": [8, 3, 8], "probe_counts": [6, 2, 6]}}}'
ember-ctl -p my_game lighting.bake
ember-ctl -p my_game lighting.bake_status      # until "state": "finished"
ember-ctl -p my_game lighting.set_environment '{"volumetric_fog": {"enabled": true, "density": 0.03}}'
ember-ctl -p my_game lighting.set_environment '{"ssgi": {"enabled": true, "quality": "Low"}}'
ember-ctl -p my_game component.patch '{"id": 12, "component": "irradiance_volume", "value": {"update": "Realtime"}}'
```

## Particles and level of detail

Particle emitters (`particle_emitter`) and LOD setups (`lod`) are components, so
`entity.create` / `component.patch` author them. In edit mode the editor plays
every emitter live (a preview that never reaches the scene file or the undo
history); `particles.preview` turns it on or off and steps it deterministically
(`{"step": 0.5}` simulates half a second in 1/60 s frames). A step pauses the
real-time preview until `{"enabled": true}`, so automated screenshots of effects
are reproducible. `particles.control` plays, stops, restarts, clears or bursts
one emitter: the preview in edit mode, the running game in play mode.
`particles.modules` lists an emitter's module stack (what runs, in which order),
`particles.module_catalog` the modules that can be added, and
`particles.add_module` / `remove_module` / `move_module` / `enable_module` /
`set_module` edit it, each as one undo step (see
[vfx.md](vfx.md#the-module-stack)).
`lod.info` reports an entity's levels, culling settings and distance from the
editor camera; `lod.preview` draws one level in the editor's views and
screenshots (a transient override that is never saved; the component's
authored `force_level` is untouched) or returns to automatic selection with
`null`.

## Game UI

UI elements are entities with `ui_*` components (see [ui.md](ui.md)), so the
generic `entity.*` / `component.*` methods edit them. The `ui.*` methods add
what a visual UI editor needs: `ui.create` builds elements from presets,
`ui.layout` returns every element's computed screen rect, corners, anchor
points and pivot for any game-view size and DPI (selection outlines,
handles, layout checks), `ui.hit` picks the element under a point,
`ui.set_rect` turns a dragged rect back into position and size, and
`ui.anchor_preset` applies Unity-style anchor presets. Coordinates are game
view pixels with the origin at the top-left corner. In play mode,
`input.mouse_*` clicks widgets, `input.key` navigates (arrows, Tab, Enter,
Escape), `input.text` types into the focused text field, and `ui.state`
reports focus, hover, pointer capture and this frame's UI events. Edit-mode
screenshots from the game camera include the UI.

## Script debugger

The `debug.*` methods drive the Spark debugger of the running game.
Breakpoints (`debug.set_breakpoints`, `debug.toggle_breakpoint`), the
pause-on-error switch and the watch list belong to the project: they are
saved in `<project>/.ember/debug.json` and applied to every `play.start`
and, when they change, to the running game. Breakpoint lines refer to the
script file on disk (`script.write` moves them with their statements), and
a line without code moves to the next line with code; the returned lines
are the ones in effect. A hook that reaches a
breakpoint stops the game *in the middle of its frame*: `play.state`
reports `debug_paused: true`, a `play.step` in progress ends there, further
`play.step` calls are refused, and the editor keeps
running (rendering, answering requests) while `debug.stack`,
`debug.locals` and `debug.evaluate` inspect the paused call. `debug.continue`
and `debug.step_over` / `step_into` / `step_out` run it on; the rest of the
frame follows unless another breakpoint is hit, and each returns the new
`debug.state`. Stepping over the end of a hook stops at the next script line
the game runs (usually in the next hook or frame); stepping *out* of a hook
continues instead, since no script called it. A function another script
called through a script handle is debugged in place: its breakpoints stop
the game, `pause.frames` lists its frames above the caller's (each with its
`path`; `pause.entity` and `pause.script` are the called function's),
`debug.locals`/`debug.evaluate` take a frame of either, and stepping out of
it (or past its end) stops at the calling line. A function a signal or a
message called has no caller on the stack either (both are delivered after
the sending call returns): `pause.origin` says where it came from
(`{kind: "signal"|"message", name, source, source_name, script, frames}`,
the sender's stack at the emit or send, recorded while breakpoints are
set), and stepping past its end continues the game unless the next
receiver of the same emission or broadcast runs. A breakpoint can be
conditional, stop only on some hits, or log instead of stopping (a
logpoint), with `debug.set_breakpoint_rule`; a rule that says "do not stop"
lets a step in progress finish where it would have. Only hooks the frame
dispatches can pause: global initializers and code run on behalf of an edit
(destroying an entity while paused runs its `on_destroy` to completion)
ignore breakpoints, and hot-reloaded scripts take effect once the paused
frame has finished. Loading another scene or destroying the paused entity
abandons the paused call (the rest of it never runs; the console says so).
Watch expressions are Spark expressions over the paused frame: variables,
the script's constants and enum variants (`hp < MAX_HP`,
`state == State.Idle`), fields, entity properties (`other.name`,
`self.position.y`), public script variables through handles
(`h.health` for `h = other.script(health)`), indexing (`enemies[i].hp`), operators
(`hp * 2 > max_hp`), `f"..."` strings and pure builtins (`dir.length()`,
`math.sqrt(x)`, `items.len()`); array, map and struct literals are not
supported. They never run code that
could change the game, so script functions and engine functions or methods
(`world.find()`, `e.has_tag()`) are refused with a message. A typical
session:

```sh
ember-ctl -p my_game debug.set_breakpoints '{"path": "scripts/player.spk", "lines": [42]}'
ember-ctl -p my_game debug.set_breakpoint_rule '{"path": "scripts/player.spk", "line": 42, "condition": "health <= 0"}'
ember-ctl -p my_game debug.set_breakpoint_rule '{"path": "scripts/player.spk", "line": 50, "log": "hit by {other.name}, health {health}"}'
ember-ctl -p my_game play.start
ember-ctl -p my_game play.step '{"frames": 10}'
ember-ctl -p my_game debug.state          # pause.frames[0] = {path, line, ...}
ember-ctl -p my_game debug.locals '{"frame": 0}'
ember-ctl -p my_game debug.evaluate '{"expr": "health"}'
ember-ctl -p my_game debug.step_over
ember-ctl -p my_game debug.continue
```
## Level design

`level.raycast` and `level.nearest_vertex` answer the questions the scene
view's snapping asks (what surface is under the cursor, which vertex is
closest) on the CPU copy of the meshes, so they work headless.
`level.snap_vertex` moves objects so one of their vertices lands exactly on a
scene vertex (in the viewport: hold **V** and drag the selection from the
vertex it highlights), and `level.place_on_surface` rests objects on the surface under a ray,
optionally turning them to its normal. `level.blockout_create` builds
parametric stairs, ramps and walls with a door or window opening (a root
with the `blockout` component plus generated parts); `level.blockout_set`, or `component.set`/`component.patch`
on `blockout`, changes the parameters and rebuilds the parts.
`level.resize_face` and `level.extrude_face` are the brush edits of the
resize tool: pull one face of a box to an exact size (the opposite face
stays), or grow a new box out of a face (Shift+drag a face in the view).
`level.scatter` paints prefab instances onto surfaces like the scene
view's scatter brush (or erases them), one undo step per stroke.
`entity.duplicate_array` makes `count` copies, each `offset` further along,
as one undo step.

The `mesh.*` methods are the scene view's mesh edit mode. `mesh.convert`
turns a blockout piece or built-in shape into an editable mesh (stored in
the scene in the mesh renderer, `MeshSource::Editable`, with a
triangle-mesh collider that follows it); `mesh.get` lists its vertices,
faces and edges by index, and the element operations (`mesh.extrude`,
`mesh.inset`, `mesh.bevel`, `mesh.loop_cut`, `mesh.merge`, ... or any of
them through `mesh.op`) each make one undo step and return what they made
as the new selection. `mesh.create` makes a box or cylinder that is an
editable mesh from the start (the scene view's Draw tool; walls, platforms,
ramps and stairs it draws are `level.blockout_create` pieces).
`mesh.boolean` subtracts, unites or intersects two pieces (cut a doorway
into a deck):

```sh
ember-ctl -p my_game mesh.create '{"shape": "box", "size": [4, 3, 0.5], "position": [0, 0, 6]}'
ember-ctl -p my_game mesh.convert '{"id": 12}'
ember-ctl -p my_game mesh.extrude '{"id": 12, "faces": [2], "distance": 1.0}'
ember-ctl -p my_game mesh.boolean '{"target": 12, "cutter": 15, "op": "subtract"}'
```

## Data safety

No editor operation discards file contents or unsaved work silently:

* **Saving over an outside change.** `scene.save` refuses (error
  `data.conflict: true`) when the scene, or the prefab open for editing,
  changed on disk since the editor opened or saved it (only a change of
  contents counts, not a newer modification time). `scene.disk_diff` lists
  what differs by entity; `scene.reload` takes the file's version as one
  undo step (undo brings the editor's version back); `scene.save` with
  `overwrite: true` replaces the file. Saving to another path where a file
  exists is refused the same way.
* **Replacing the open document.** `scene.open` and `scene.new` refuse
  (error `data.unsaved: true`) while there are unsaved changes, unless
  called with `discard: true`.
* **Undo of file operations.** Undoing `asset.rename` moves the file or
  folder back as it is now, so edits made after the rename survive (redo
  likewise). The move happens first: when it fails, the undo fails and
  nothing changes. Prefab files written by undoable steps are restored only if
  they still hold what the step wrote; a file changed since is kept and the
  log says so.
* **Save point.** The dirty flag (`editor.info`) follows the undo history:
  undoing back to the saved state makes the document clean again.
* **Cut is a move.** `entity.cut` + `entity.paste` into the same scene
  keeps the entities' ids, so references to them stay valid. A second paste
  of the same text makes copies with new ids.
* **Missing prefabs.** `prefab.problems` lists instances whose prefab file
  was moved or deleted outside the editor (they keep their last version);
  `prefab.relink_candidates` suggests files with the same name first and
  `prefab.relink_all` relinks every instance in one undo step
  (`prefab.unpack` turns one into plain entities).
* **Autosave and recovery.** The GUI copies unsaved documents (scene,
  prefab, script tabs) every 30 seconds to `.ember/recovery/<session>/`
  (`editor.autosave` does it on demand), never to their own files. Each
  running editor locks its session folder; a folder left by a crash is
  listed by `recovery.list` and restored with `recovery.restore` (the scene
  as an unsaved document that still asks before overwriting a file changed
  since, prefabs as `name (recovered).prefab.ron` copies, script texts in
  the result, kept in the autosave until saved) or deleted with
  `recovery.discard`. Where file locks do not work, a session keeps a
  heartbeat file instead. At most five crashed
  sessions are kept.

## Scene view

The `camera.*` methods drive the editor camera the way the scene view's
keys do (default keys in brackets): `camera.view` switches to the
orthographic Top/Front/Right (and opposite) views (Alt+J/H/K,
Alt+Shift+J/H/K; Alt+G back to perspective),
`camera.bookmark_save`/`camera.bookmark_restore` are Ctrl+1..9 and 1..9 (the
views are saved per project in `.ember/viewport.ron`), `camera.frame` is F.
`viewport.grid` sets the grid height, which is also where new objects land
when nothing is under the cursor. `selection.box` selects through the editor
camera exactly like dragging a box (models, prefab instances and other
selection roots are selected whole only when all of their parts are inside;
a selected one drills down to the next, like clicking does; locked entities
are skipped). `level.placement_point` and `level.place_prefab` are
the placement palette: the surface under a ray, rounded to the grid within
the surface. `level.bounds` and `level.measure` answer what the dimension
labels and the ruler (M) show.

```sh
ember-ctl -p my_game camera.view '{"view": "top"}'
ember-ctl -p my_game camera.bookmark_save '{"slot": 1}'
ember-ctl -p my_game level.place_prefab '{"path": "prefabs/crate.prefab.ron", "origin": [0, 10, 0], "direction": [0, -1, 0], "snap": 0.5}'
```

## Data assets

A data asset (`.data.ron`) holds the values of a struct of a game script
(see [Data assets](scripting-api.md#data-assets)). `data.schemas` lists
the structs a file can follow with their field types and defaults,
`data.create` makes one, `data.get` reads it with its schema and the
values a script's `data.load` returns, and `data.set` sets fields by type
(one undo step; a running game hears of it through `on_data_changed`):

```sh
ember-ctl data.create '{"path": "items/sword.data.ron", "script": "scripts/items.spk", "schema": "Item"}'
ember-ctl data.set '{"path": "items/sword.data.ron", "values": {"damage": 12, "tint": [1, 0.5, 0], "rarity": "Rare"}}'
```

## Editor preferences

The `prefs.*` methods read and change the user's editor preferences (the
file the Preferences window edits: `editor_prefs.json` in the user's
configuration folder, shared by every project): the UI and camera settings,
the recent projects, the keymap and the external script editor. A change
writes only the settings it touches into the file as it is on disk, so it
never undoes what another editor or the launcher saved, and an open editor
window takes it over at once. Shortcut remaps are checked like in the
shortcut editor (clipboard chords and fixed keys are refused) and
`prefs.keymap` lists the warnings the dialog shows, such as a plain letter on
Debug Pause, which a running game could no longer use.

```sh
ember-ctl -p my_game prefs.set '{"values": {"camera_speed": 2.0, "snap_translate": 0.25}}'
ember-ctl -p my_game prefs.bind '{"command": "debug_pause", "keys": ["F6", "Ctrl+Alt+P"]}'
ember-ctl -p my_game prefs.external_editors   # installed editors found on PATH
```

## Editor plugins

The `plugin.*` methods reach the project's editor plugins (Spark files in
`editor/` and `addons/<name>/`, see [Editor plugins](editor-plugins.md))
like the GUI does: `plugin.run` is a Tools menu item, a palette command or
Run Tool; `plugin.inspector` runs their inspector sections and sends what a
user would click or type; `plugin.set_enabled` and `plugin.reload` are the
Plugins section of Project Settings. Plugin changes to the scene are one
undo step per call, and a call that fails is undone and stops its plugin.

```sh
ember-ctl -p my_game plugin.list
ember-ctl -p my_game plugin.run '{"path": "editor/ring_tool.spk", "function": "spawn_ring"}'
ember-ctl -p my_game plugin.inspector '{"id": 412}'     # sections and widget keys
ember-ctl -p my_game plugin.inspector '{"id": 412, "events": [{"plugin": "addons/door_tools/door_tools.spk", "key": "Door\u001fOpen door\u001f0"}]}'
```

## Methods

| Method | Params | Description |
|--------|--------|-------------|
| `session.auth` | `token: string` | Authenticate this connection (token from .ember/editor.json). |
| `rpc.methods` | — | List all methods with parameters and descriptions. |
| `editor.info` | — | Project, scene, play state, selection, dirty flag, entity count. |
| `editor.quit` | `save?: bool` | Quit the editor (optionally saving the scene first). |
| `editor.autosave` | — | Write recovery copies of the unsaved scene or prefab to `.ember/recovery/<session>/` now (the GUI does this every 30 seconds, with its unsaved script tabs). Never writes the documents' own files; with nothing unsaved the session's copies are removed. Returns {documents, session}. |
| `recovery.list` | — | Sessions that ended without cleaning up (a crash) and left copies of unsaved work, newest first. Running editors are not listed. Returns {sessions: [{id, updated, entries: [{kind (scene\|prefab\|script), path, file, base_hash}]}]}. |
| `recovery.restore` | `id: string` | Restore a crashed session: its scene opens at its own path as an unsaved document (saving over a file changed since asks first); prefabs and further scenes are written next to their file as `name (recovered).prefab.ron`; script buffers are returned, not written, and kept in this session's autosave until the script is saved (a GUI opens them as unsaved tabs). Refuses while the open document has unsaved changes. Returns {scene, copies: [[original, copy]], scripts: [{path, text, changed_on_disk}], skipped}. |
| `recovery.discard` | `id: string` | Delete a crashed session's recovery copies. Returns {}. |
| `project.files` | `prefix?: string` | List project asset paths. |
| `asset.read` | `path: string` | Read a text asset. Returns {text}. |
| `asset.write` | `path: string, text?: string, base64?: string` | Write a text or binary asset inside the project. |
| `asset.rename` | `from: string, to: string` | Rename/move an asset file or folder and update references to it in the open scene and in other scene, prefab and script files. Undo moves the file or folder back as it is now (edits made after the rename are kept) and points the references back; it refuses while something else occupies the old name. Returns {path}. |
| `asset.delete` | `path: string, force?: bool (false)` | Delete an asset file or folder (recursively) by moving it into the project's trash (`.ember/trash`, emptied of entries older than 7 days when the project opens); `history.undo` puts it back (references are left alone, so they work again), also for a delete made in play mode once play stops; if something new was created at the path since, the undo is refused and the error names the trash copy to recover by hand. Refused when `.ember` or `.ember/trash` is a link or a file (the editor never deletes into or empties a folder outside the project), and while scenes, prefabs or scripts reference it (the error names the first places; `asset.usages` lists them all) unless `force` is true. Returns {deleted, usages}, `usages` being the references that are now broken. References built at run time in scripts (`"audio/" + name`) cannot be detected. |
| `asset.mkdir` | `path: string` | Create a folder in the project. Returns {path}. |
| `asset.dirs` | — | All project folders (including empty ones). Returns {dirs}. |
| `asset.usages` | `path: string` | Where an asset (or anything in a folder) is referenced: scenes (the open one as edited, `unsaved: true` when it differs from the file), prefabs, scripts, materials and other project files. A reference is the project-relative path as a quoted string (also `"path#part"`), the same rule `asset.rename` uses. Returns {path, count, usages: [{file, kind (scene\|prefab\|script\|material\|other), line, col, target, text, unsaved}]}. |
| `asset.preview_sound` | `path: string` | Play a sound file (wav, ogg, mp3, flac, at most 64 MiB) without entering play mode, stopping any other preview (and stopped by `play.start`). Returns {path, duration}. |
| `asset.stop_preview` | — | Stop the sound preview. Returns {stopped} (false if nothing was playing). |
| `asset.preview_state` | — | The sound preview: {playing, path, position, duration} (seconds). |
| `scene.info` | — | Scene path, name, settings and entity count. |
| `scene.open` | `path: string, discard?: bool (false)` | Open a scene (stops play mode). Refused while the open scene or prefab has unsaved changes (error data {unsaved: true}): save them first, or pass `discard: true` to drop them. |
| `scene.new` | `path: string, name?: string, discard?: bool (false)` | Start a new empty scene at path (unsaved). Refused while the open scene or prefab has unsaved changes, like scene.open, unless `discard: true`. |
| `scene.save` | `path?: string, overwrite?: bool (false)` | Save the edited scene (or the prefab open for editing). When its file changed on disk since the editor opened or saved it (by content, checked on every save), nothing is written and the error has data {conflict: true}: compare with scene.disk_diff, take the file with scene.reload, or save again with `overwrite: true` to replace it. Saving to another `path` where a file exists is refused the same way. Returns {path}. |
| `scene.disk_diff` | — | Compare the open document (scene, or prefab open for editing) with its file on disk, by entity. Returns {path, changed_on_disk, unsaved, only_on_disk: [name], only_in_editor: [name], different: [name], settings_differ, details_differ (name or leading comments), text_differs (any difference, formatting and comments included), overwrites_reloaded, more} (each list holds at most 50 names; `more` counts the rest). `overwrites_reloaded` is true after `history.undo` of a "Reload from disk" (until the document is saved, reloaded or the reload redone): the file still holds the version the reload took, and `scene.save` replaces it with the editor's. |
| `scene.reload` | — | Replace the open document with its file on disk as one undo step (undo brings the editor's version back); the document is clean afterwards. Returns {path}. |
| `scene.get` | `format?: "json"\|"ron"` | The whole active scene document. |
| `scene.sky_preset` | `preset: "day"\|"sunset"\|"night"\|"overcast"\|"space"\|"studio"` | Apply a lighting mood in one undo step: the physical sky (Studio: a neutral grey gradient), the exposure, and the sun's elevation, intensity and colour (a sun is created when the scene has none; it keeps its compass direction). Returns `{sun, rebake}`: `rebake` is a note when static irradiance volumes or lightmaps were baked under the previous lighting (`null` otherwise). |
| `scene.time_of_day` | `hours?: number` | The time of day of the scene's sun: with `hours` (0–24) the sun is placed on the time-of-day path (rising due east at 6:00, highest due south at noon, setting due west at 18:00, below the horizon at night; the physical sky follows) in one undo step, a sun being created when the scene has none. Returns `{sun, hours, elevation, azimuth}` (sun and hours null without a sun). |
| `scene.set_settings` | `patch: object` | Merge a partial SceneSettings object (gravity, environment...). Unsupported values are refused with an invalid-params error naming the setting: MSAA other than 1/2/4/8, cascades outside 1–4, shadow sizes outside the renderer's range (a shadow tile larger than its atlas), and any number anywhere in the settings that is not finite (`1e300` overflows `f32`). Only values the patch changes are checked: a stored unsupported value the patch leaves alone never blocks it (scene loads repair such values, with a warning). Exposure is `environment.exposure_ev` (stops); settings returned here and by `scene.get` no longer contain the old linear `environment.exposure`. Old clients may still send it: alone it is converted to `exposure_ev = log2(exposure)`, next to `exposure_ev` it is ignored. |
| `project.settings` | — | The settings of **File → Project Settings**: `{name, version, escape_menu, icon, company, copyright, window: {mode, width, height, vsync, resizable, run_in_background}, splash: {image, seconds, made_with_ember, background}}` (`escape_menu`: `"Auto"` (the built-in pause menu unless the game uses Escape), `"Always"` or `"Off"`; `window.mode`: `"Windowed"`, `"Borderless"` or `"Exclusive"`; `icon` and `splash.image`: project images, `""` for none). |
| `project.set_settings` | `name?: string, version?: string, escape_menu?: string, icon?: string, company?: string, copyright?: string, window?: {mode?, width?, height?, vsync?, resizable?, run_in_background?}, splash?: {image?, seconds?, made_with_ember?, background?: [r,g,b]}, steam?: {app_id, achievements: [{id, name, description, hidden}], stats: [{id, kind: Int\|Float, default}], leaderboards: [string], dlc: [{app_id, name, owned_in_editor}], cloud_saves, restart_through_steam}` | Change project settings (omitted ones are kept; the shape of `project.settings`) and save `ember.project.ron`. The name must not be empty; names and versions are at most 120 characters, company and copyright 200; icon and splash images must be PNG/JPEG files in the project; the window is 320 to 16384 pixels; the splash shows 0.5 to 10 seconds; `steam` replaces the whole Steam section (API names are letters, digits and `_`, unique; DLC need an App ID). The window title follows the name. Returns the settings and `{changed}`. |
| `steam.simulated` | | The editor's simulated Steam (what `steam.*` answers in play mode, see [shipping.md](shipping.md#steam)): `{app_id, offline, user, achievements: [{id, name, description, unlocked}], unlocked, stats: [{id, kind, value, stored}], stores, rich_presence, overlay, leaderboards: {name: [{rank, name, score}]}, cloud_saves, cloud_slots, owned_dlc}`. It lasts the editor session. |
| `steam.reset` | | Forgets what games did to the simulated Steam (achievements, stats, leaderboards, rich presence, overlay requests, cloud files); keeps the settings. Returns `steam.simulated`. |
| `steam.set_offline` | `offline: bool` | Pretends the Steam client is not running (`steam.available()` is false in play mode, every call a no-op), to test a game outside Steam; `false` undoes it. Returns `steam.simulated`. |
| `physics.layers` | | The project's named collision layers: {layers: [name], bits: {name: bit}}. |
| `physics.set_layers` | `layers: [string]` | Replace the collision layer names (max 32, unique, [A-Za-z0-9_-]); saves the manifest. |
| `entity.list` | `name?: string, tag?: string, component?: string` | Entities [{id,name,parent,components}] of the active world, optionally filtered. |
| `entity.get` | `id: int` | Full record of an entity (all components) plus world transform and live script fields. |
| `entity.create` | `name?: string, parent?: int, components?: object` | Create an entity; components maps component name -> value (partial objects allowed). Returns {id}. |
| `entity.delete` | `id: int` | Delete an entity and its children. Returns {removed}. |
| `entity.duplicate` | `id: int` | Duplicate an entity subtree. Returns {id}. |
| `entity.set_parent` | `id: int, parent: int\|null` | Re-parent keeping the world transform. Members of a linked prefab instance cannot move to another parent (unpack the instance or edit the prefab); the instance root and entities added to an instance can. |
| `entity.rename` | `id: int, name: string` | Rename an entity (undoable). |
| `entity.delete_many` | `ids: [int]` | Delete several entities and their children as one undo step. Returns {removed}. |
| `entity.duplicate_many` | `ids: [int]` | Duplicate several entity subtrees as one undo step. Returns {ids}. |
| `entity.move` | `ids: [int], parent?: int\|null, index?: int` | Reparent entities (keeping world transforms) and place them at a sibling position in the hierarchy (end if omitted), as one undo step. `index` counts the parent's children *without* the moved entities (so `index: 0` puts them first). Same prefab rule as `entity.set_parent`. |
| `entity.children` | `id?: int` | Children of an entity (roots when omitted) in hierarchy display order. Returns {ids}. |
| `entity.copy` | `ids: [int]` | Serialize entity subtrees for the clipboard. Returns {text}. |
| `entity.paste` | `text: string, parent?: int` | Paste entities from `entity.copy` text as one undo step. Returns {ids}. |
| `entity.cut` | `ids: [int]` | Cut entity subtrees: like entity.copy followed by deleting them (one undo step), but the text also remembers the entities' ids, so the first entity.paste of it into the same scene moves them back with their ids and every reference to them stays valid. Returns {text}. |
| `entity.find` | `name?: string, tag?: string` | Ids of entities by exact name or tag. |
| `entity.group` | `ids: [int], name?: string ("Group"), snap?: number` | Group entities (descendants of other listed entities stay with their parent) under a new entity placed at the centre of their current world positions (rounded to multiples of `snap` in the parent's space when given, as Ctrl+G does with snapping on, so pieces on the grid keep on-grid positions inside the group), under the first entity's parent; world transforms are kept; one undo step; selects the group. Returns {id}. |
| `entity.create_folder` | `name?: string ("Folder", numbered), parent?: int (a folder; scene root when omitted), ids?: [int]` | Create a hierarchy folder: an organisational entity with no position or components (it always stays at the origin) that groups objects in the Hierarchy without moving them. `ids` are moved in keeping their world placement. Folders go at the scene root or in other folders. One undo step; selects the folder. Returns {id}. |
| `entity.active_folder` | `id?: int \| null` (a shown folder; `null` clears; omitted: only read) | Get or set the active folder (Blender's active collection): new objects from Create, the Place bar and prefabs or models dropped into the scene view go into it whatever is selected. A deleted or hidden folder is ignored until it is back. Returns {id: int \| null}. |
| `entity.set_flags` | `ids: [int], locked?: bool, select_as_group?: bool` | Set editor flags as one undo step: `locked` keeps the scene view from picking the entities and everything under them (hierarchy lock icon); `select_as_group` makes a click on a part in the scene view select the entity first (imported models and Ctrl+G groups have it). Omitted flags are unchanged. Returns {flags: [{id, folder, locked, select_as_group}]}. |
| `component.list` | — | All component kinds with their default values. |
| `component.get` | `id: int, component: string` | Read one component. |
| `component.set` | `id: int, component: string, value: object` | Replace a component (missing fields use defaults). |
| `component.patch` | `id: int, component: string, value: object` | Merge fields into a component (adds it if absent). |
| `component.remove` | `id: int, component: string` | Remove a component. |
| `collider.fit` | `id: int, shape?: "box"\|"sphere"\|"capsule"\|"cylinder"` | Size and centre the entity's collider on the visible meshes of it and its descendants (adds a collider when it has none; keeps its other settings). Without `shape` it keeps the collider's kind (a new one gets the primitive's shape, else a box). One undo step. Returns `{collider}`. |
| `prefab.create` | `id: int, path: string, overwrite?: bool` | Save an entity subtree as a prefab asset (`*.prefab.ron`); in edit mode the subtree becomes a linked instance of it and instances inside it become nested prefabs. An existing file is an error unless `overwrite: true`. Undoable (the file too). Returns {path}. |
| `prefab.create_variant` | `base: string, path?: string` | Create a prefab variant of the prefab `base` at `path` (default: `<base>_variant.prefab.ron` next to it, numbered when taken): a prefab whose root is a linked instance of the base (its root named `<name> Variant`). Changes made in the variant are overrides, so later edits of the base flow into the variant and its instances. To make a variant from an instance (keeping its overrides) use prefab.create on the instance root. Undoable (the file too). Returns {path}. |
| `prefab.base` | `path: string` | The prefab a variant derives from (its root is a linked instance of it). Returns {base: string \| null}. |
| `prefab.relink` | `id: int, path: string` | Point the instance the entity belongs to at another prefab file (a prefab renamed or moved outside the editor) and rebuild it; overrides carry over by prefab entity key. Undoable. Returns {root, path}. |
| `prefab.problems` | — | Linked instances whose prefab file is missing (moved or deleted outside the editor) or unusable. They keep their last version until relinked or unpacked. Returns {problems: [{root, path, missing, message}]}. |
| `prefab.relink_candidates` | `path: string` | Prefabs an instance of the lost prefab `path` could be relinked to: files with the same name first, then the others (at most 200). Returns {paths}. |
| `prefab.relink_all` | `from: string, to: string` | Relink every instance that links directly to `from` to the prefab `to`, as one undo step. Returns {ids}. |
| `prefab.instantiate` | `path: string, parent?: int, position?: [x,y,z], unique_name?: bool (false)` | Instantiate a prefab: a linked instance in edit mode, a plain copy in play mode. With `unique_name` the instance is named `Name (2)`, `Name (3)`, ... when the name is taken (as the editor does for instances dropped from Assets). Returns {id}. |
| `prefab.info` | `id: int` | Prefab link of an entity: {linked, root, path, key, is_root, overrides, children_locked} (`linked: false` for plain entities; `overrides` counts what the inspector shows, see `prefab.overrides`; `children_locked`: see `prefab.lock_children`). |
| `prefab.lock_children` | `id: int, locked: bool` | Lock (`true`) or unlock the children of the instance the entity belongs to (Godot's Editable Children off/on): a locked instance is one row in the hierarchy and a click on any of its parts selects the root, so its parts cannot be changed or deleted by accident. Selected parts give way to the root. Saved with the scene, never an override. Undoable. Returns {locked}. |
| `prefab.overrides` | `id: int, all?: bool` | Overrides of the instance the entity belongs to: [{key, entity, component, label, kind (modified\|added\|removed\|entity_removed\|entity_added), fields}]. `label` names the prefab entity by its name path below the prefab root (`Gate/Panel`), also when the instance deleted it (a deleted entity's prefab children are covered by its one `entity_removed` entry). The root's translation, rotation and name belong to the instance (as in Unity) and are never listed; a non-unit root scale is a normal override. `all: true` lists every override, the root's translation, rotation and name included. |
| `prefab.apply` | `id: int, key?: string, component?: string, field?: string` | Write the instance's overrides (all, one prefab entity's, one component's, and/or one field's: an override path from `prefab.overrides` such as `range` or `fields/speed`, which needs `component`) into the prefab and update every instance. The root's placement (translation, rotation) is never written into the prefab. Undoable (the prefab file too). Returns {applied}. |
| `prefab.revert` | `id: int, key?: string, component?: string, field?: string` | Revert the instance's overrides (same selection as prefab.apply); reverting everything also restores deleted and removes added entities. A deleted entity (and the prefab children deleted with it) comes back under its old id, so every reference to it (entity fields, signal connections, objects outside the instance) resolves again. The root keeps its placement and its name (unless `component` is `name`). Undoable. Returns {reverted}. |
| `prefab.unpack` | `id: int, completely?: bool` | Break the link of an instance root. Nested prefabs stay linked unless `completely`. Undoable. Returns {nested}. |
| `prefab.instances` | `path: string` | Instance roots in the edited world using the prefab: [{id, direct}] (`direct: false` = through a nested prefab). |
| `prefab.edit` | `path: string` | Open a prefab for editing (the scene waits with its undo history); scene.save saves the prefab and updates the scene's instances. Returns {root}. |
| `prefab.save` | — | Save the prefab open for editing and update the waiting scene's instances (undoable in the scene). Returns {path}. |
| `prefab.close` | `save?: bool` | Leave prefab editing (saving first if `save`, otherwise discarding unsaved changes) and return to the scene. |
| `asset.poll` | — | Hot reload now: reload changed scripts, sounds, models and prefabs (instances update). Returns {changed}. |
| `script.read` | `path: string` | Read a Spark script. |
| `script.write` | `path: string, source: string, force?: bool` | Compile and save a script (hot-reloads in play mode). Fails with diagnostics unless force. |
| `script.check` | `path?: string, source?: string` | Compile without saving: one script, given source, or the whole project. Returns {ok, diagnostics}; one script also lists its warnings. Each diagnostic has `path, line, col, end_col, severity` (`"error"`/`"warning"`), `message`, `help` (e.g. ``did you mean `speed`?``), `suggestion` (the replacement for `col..end_col`, or null), `replaces` (the text it replaces, or null) and `rendered`; an unused variable also has `unnecessary: true` (editors fade it) and, when deleting its statement changes nothing else, `removal: {line, end_line, text}` (the whole lines to delete, as they read when checked). |
| `script.find` | `query: string, case_sensitive?: bool (false), whole_word?: bool (false), limit?: int (1000, 1 to 5000; 0 is an error)` | Find text in every script of the project (literal, non-overlapping; whole words do not touch letters, digits, `_` or combining marks). Returns {matches: [{path, line, col, len, text, text_col, hash}], truncated}; `text` is the trimmed line, `text_col` the match's character offset in it and `hash` the content hash of the file as searched (pass it to `script.replace`). |
| `script.replace` | `query: string, replacement: string, case_sensitive?: bool (false), whole_word?: bool (false), paths?: [string \| {path, hash?}] (every script)` | Replace every match of `query` (exactly what `script.find` finds) in the scripts `paths`, typically the files kept from a `script.find` preview, or in every script of the project. A path given with the `hash` `script.find` returned is refused (a conflict naming it) when the file changed since, so nothing unseen is replaced. Every file is checked first: a refusal, or a file that would grow over the size limit, writes nothing. Files are saved like `script.write` with `force` (also when the result no longer compiles; `errors` says so), hot-reloaded in play mode, and breakpoints follow their lines. The whole replacement is one undo step (in play mode too, undone after stop like `asset.delete`): `history.undo` restores each file unless it was edited since (then it is kept and a warning is logged). Returns {replaced, files: [{path, count, errors}], unchanged: [path]}; `unchanged` lists named files without a match. |
| `script.members` | `path: string, offset: int, source?: string (the file on disk)` | Type-aware completion as the script editor shows it: the members available after the `.` that ends right before byte `offset`, resolved by the type checker (fields, properties and methods of the value's static type, including inferred locals and imported types; functions of a module; variants of an enum). Returns {known, receiver, members: [{name, kind (field\|property\|method\|variant\|function\|constant\|type), detail}]}; `known` is false when the receiver's type cannot be determined. |
| `script.symbol` | `path: string, offset?: int \| line+col?: int (1-based), source?: string (the file on disk)` | What the name at a position is, as hover and Go to Definition show it, resolved by the type checker (a local shadowing a global, `p.x` on the struct `p` is, `util.lerp` in the imported file). Returns {found, symbol: {kind, name, qualified, detail, doc, definition: {path, line, col, start, end} \| null, engine, renamable}, at: {path, line, col, start, end}}; `doc` is the comment block right above the declaration; engine and built-in symbols have no definition (their documentation is `script.api`). |
| `script.references` | `path: string, offset?: int \| line+col?: int, source?: string` | Find All References: every occurrence of the symbol at a position in the project's scripts, the declaration included (only names the checker resolves to it: never a same-named field of another struct or a word in a comment; a local's references stay in its file). Calls through script handles (`h.take_hit()`, `e.script(health).hp`) are references of the declaring script's symbol; for a `pub fn`, a signal or an `export var`, the Events connections and field values of scenes and prefabs that name it are listed too (`site`). Returns {found, symbol, references: [{path, line, col, start, end, text, declaration, site?: {document, open, entity, entity_path, what}}]}. |
| `script.rename` | `path: string, offset?: int \| line+col?: int, new_name: string, source?: string, preview?: bool (false)` | Rename Symbol: renames the symbol at a position everywhere it is used, calls through script handles included, and updates the scene and prefab Events connections (signal or function) and field values (`export var`) that name it. Refuses engine symbols, modules (rename the file), keywords, built-in type names and non-names. With `preview` nothing is written: returns {count, files: [{path, count, lines}], documents: [{path, sites}], open_sites, skipped, errors}, `errors` listing what the rename would break (a name clash; errors the files already had are not counted). Otherwise the scripts and documents are saved and the open document changed in memory, as one undo step (`history.undo`); returns {count, files: [path], errors}. |
| `script.exports` | `path: string` | The exported variables a script declares, compiled from disk: `[{name, type, default, asset?, extensions?, variants?}]` in declaration order. `asset` is the asset type of a path field (`export var enemy: prefab`) with the file `extensions` it accepts (what the inspector's file picker offers); `variants` lists an enum field's choices (the inspector's dropdown; set them by name, e.g. `script.set_field` with `"Chase"`). |
| `script.variables` | `id: int, index?: int (0)` | Every top-level variable of the running script at `index` of an entity's list (play mode): `[{name, type, value, exported, public, mutable}]` in declaration order, private `var`s and `let`s included (what the inspector shows live, read-only, under **Variables**). |
| `script.fields` | `id: int, index?: int` | Live exported field values of an entity's scripts (play mode) or their overrides; with `index`, of the script at that position of its list only (otherwise a name two scripts export is reported from the first). |
| `script.set_field` | `id: int, name: string, value: any, index?: int` | Set a live exported field of a running script (play mode), e.g. to stage a test: of the script at `index` of the entity's list, or of the first that exports `name`. |
| `script.api` | — | The Spark engine API reference (markdown). |
| `script.stats` | `reset?: bool` | Play-mode profiling: per script `{calls, instructions, time_us}` since play started or the last reset (`reset` clears after reading). |
| `play.start` | — | Enter play mode. |
| `play.stop` | — | Leave play mode (game state discarded). |
| `play.resolution` | `resolution?: string (free, W:H or WxH; omitted: only read)` | Get or set the game view's size while playing (Unity's Game view resolution menu): `free` (the whole scene view), an aspect such as `16:9` (letterboxed) or a resolution such as `1920x1080` (scaled down to fit, never up). The game sees it: `ui.screen_size()`, HUD layout, mouse positions and the camera's aspect follow it, from `on_start` on. Remembered per project by the GUI. Returns {resolution, label, presets: [{resolution, label}], screen: [w, h] (the running game's, or null)}. |
| `play.pause` | `paused: bool` | Pause or resume real-time play. |
| `play.step` | `frames?: int (1), dt?: float (1/60)` | Advance play mode deterministically (works while paused). |
| `play.state` | — | {playing, paused, frame, elapsed, entities, debug_paused, errors, latest_error} (debug_paused: a script is stopped in the debugger, see debug.state; errors: runtime errors the scripts raised so far, every occurrence; latest_error: {entity, path, line, col, message, hook, frame} or null, hook being the function the error cut short). |
| `play.set_clients` | `count: int (0-7), windows?: bool (false), loss?: float, latency_ms?: float, jitter_ms?: float, duplicate?: float, reorder?: float` | Play with N clients (online games, see `docs/multiplayer.md`): from the next `play.start` the game hosts on a free UDP port before any script starts and `count` clients join over loopback, headless inside the editor (stepped with the game) or, with `windows`, as `ember-player` windows that load the saved project. The optional bad network (fractions 0..1, delays up to 2000 ms) applies to every session. 0: a normal Play. Returns the settings. |
| `play.clients` | — | {settings: {count, windows, conditions?}, host: {status, port, peers}, clients: [{index, kind: "headless", id, status, peers, networked, errors} \| {index, kind: "window", pid, running}]} (host and clients only while playing). |
| `play.client_call` | `client: int, entity: string, function: string, args?: [bool\|int\|float\|string]` | Call a script function on the entity named `entity` in headless client `client`. Returns {value}. |
| `play.client_entities` | `client: int` | The networked entities headless client `client` sees: [{id, name, net_id, owner, mine, position}] (owner 1 is the host). |
| `model.import` | `path: string, parent?: int, position?: [x,y,z]` | Instantiate a glTF/GLB model's node hierarchy into the active world: one entity per node, a `skin` on skinned meshes and an `animator` on the root of animated models. Returns `{id}` of the root. |
| `animation.clips` | `id: int` | Clips of an entity's animator: `{source, clips: [{name, duration, channels, events}], warnings}` (works in edit and play mode). |
| `animation.preview` | `id: int, clip?: string, time?: float (0)` | Show a clip at a time (clamped to the clip). Edit mode: applies the pose to the edited scene as an undoable change (no `clip`: the model's rest pose); consecutive previews of the same animator replace each other in the history, so scrubbing leaves one undo step that restores the pose from before the first preview, and the clip library is cached until the asset file changes. Play mode: the running animator plays `clip` from `time` (no events fire for the skipped time). |
| `animation.state` | `id: int` | Play mode: the animator's `{source, speed, playing, layers: [{index, weight, mode, fading, clips: [{clip, time, duration, speed, looping, weight, finished}]}]}`. |
| `animgraph.create` | `path: string (ends in .animgraph.ron), model?: string` | Create an animation graph asset (fails if it exists). With a model: a state per clip, and when the model has walk and run clips a `speed` parameter and a "Locomotion" 1D blend space (idle, walk, run) as the entry state. Undoable. Returns `{path, graph, issues}`. |
| `animgraph.get` | `path: string` | Read a graph: `{path, graph, issues: [{at, message}]}`; `graph` is the RON as JSON (`model`, `parameters: [{name, kind: "Float"\|"Int"\|"Bool"\|"Trigger", default}]`, `layers: [{name, weight, additive, mask, entry, states: [{name, motion: {"Clip": {clip}}\|{"Blend1D": {parameter, points: [{clip, value}]}}\|{"Blend2D": {x, y, points: [{clip, position}]}}, speed, speed_parameter, looping, position}], transitions: [{from ("Any State" or "": any), to, duration, exit_time, conditions: [{parameter, op: "Greater"\|"Less"\|"Equal"\|"NotEqual"\|"IsTrue"\|"IsFalse", value}], can_restart}], any_state_position, entry_position}]`, `events: [{clip, name, time}]`). |
| `animgraph.set` | `path: string, graph: object, label?: string` | Write a whole graph (same JSON as `animgraph.get`; unknown fields are errors). One undo step; while playing it is reloaded into the running animators, which keep their parameters and states. Half-finished graphs save and come back with their `issues`; only graphs beyond the limits (8 layers, 128 states and 512 transitions per layer, 64 parameters, 32 clips per blend space) are refused. Returns `{path, changed, issues}`. |
| `animgraph.check` | `path: string` | Problems of a graph: structural issues plus the clips and mask bones its model lacks: `{issues: [{at, message}]}`. |
| `animgraph.clips` | `model: string` | Clips and node names of a glTF/GLB model (layer masks name nodes): `{clips: [{name, duration}], nodes: [string]}`. |
| `animgraph.assign` | `id: int, path: string, drive?: bool` | Set the animation graph of an entity's animator (`""` removes it). Undoable. With `drive: true` and a graph whose blend space uses a float `speed`, also drives `speed` by the entity's horizontal speed (an Animator parameter driver; only when the animator drives nothing yet). Returns `{driven}`. |
| `animgraph.users` | `path: string` | Entities of the active world whose animator plays the graph: `{ids}`. |
| `animgraph.preview_blend` | `id: int, path: string, state: string, layer?: int (0), x: float, y?: float (0), phase?: float (0)` | Edit mode: pose the entity's model as a blend state at a parameter position and cycle phase (0–1). Undoable; consecutive previews share one undo step. Returns `{weights: [{clip, weight}]}`. |
| `animgraph.state` | `id: int` | Play mode: the animator's running graph: `{path, parameters: [{name, kind, value}], layers: [{index, name, state, normalized_time, transition: {index, from, to, progress}\|null, blend: {position, weights: [[clip, weight]]}\|null, weight}], warnings}`. |
| `animgraph.set_parameter` | `id: int, name: string, value: number\|bool` | Play mode: set a parameter of the running graph (converted to its type; `true` sets a trigger). Returns `animgraph.state`. |
| `animgraph.preview` | `path: string, model?: string, close?: bool, motion?: string ("graph" or a clip name), root_motion?: bool, restart?: bool, playing?: bool, speed?: float (0-4), parameters?: {name: number\|bool}, seek?: float, step?: float` | The animation preview, no play mode needed: the graph's model (or `model`) plays the graph, or one clip, in a world of its own (floor, studio light), as the graph panel's Preview shows it. Opens it on first use; the other parameters apply in the order listed; `step` advances time while playing (at most 0.1 s per update, times the speed); `seek` (seconds) scrubs a clip and pauses. Returns `{graph, model, motion: {kind, clip}, playing, speed, root_motion, position, clips, state: animgraph.state\|null, playback: animation.state\|null}`; with `close`: `{closed}`. |
| `matgraph.create` | `path: string (ends in .matgraph), graph?: object` | Create a material graph (fails if it exists): the given graph, else a starter graph (a base colour and a roughness parameter wired to the Material Output). Undoable. Returns `{path, graph, check}`. |
| `matgraph.get` | `path: string` | Read a graph: `{path, graph: {description, preview: "Sphere"\|"Cube"\|"Plane", bounds, nodes: [{id, pos, kind, values}], links: [{from, output, to, input}], comments: [{text, pos, size, color}]}, check}`. A node's `kind` is e.g. `"Output"`, `"TexCoord"`, `{"Scalar": 0.5}`, `{"Math": "Multiply"}`, `{"Noise": "Voronoi"}`, `{"ScalarParameter": {name, default, min, max, group}}`, `{"TextureParameter": {name, kind: "Color"\|"Linear"\|"Normal", default, group}}`; `values` holds constants of unconnected inputs by pin. |
| `matgraph.set` | `path: string, graph: object, label?: string` | Write a whole graph (same JSON as `matgraph.get`; unknown fields are errors). One undo step; materials using it reload. Graphs with errors are saved and the errors returned; only graphs beyond the limits (512 nodes, 2048 links, 128 comments) are refused. Returns `{path, changed, check}`. |
| `matgraph.check` | `path: string` | Compile and validate a graph: `{errors: [{node, title, pin, message}], params: [{name, kind, default, range, group, node}], textures: [{name, kind, default, group, node}], wgsl, notes}` (`wgsl`: the generated custom shader, empty while there are errors). |
| `matgraph.nodes` | — | The node catalog: `[{category, title, kind, inputs: [{name, label, default}], outputs: [{name, label, type}]}]` (`kind` is the JSON to pass to `matgraph.add_node`). |
| `matgraph.add_node` | `path: string, kind: object\|string, x?: float, y?: float` | Add a node (parameters get a free name). Undoable. Returns `{id, check}`. |
| `matgraph.set_node` | `path: string, id: int, kind?: object\|string, values?: {pin: [x, y, z, w]}, x?: float, y?: float` | Change a node's kind (a parameter's name, default, range), the constants of its unconnected inputs or its position. Undoable. Returns `{check}`. |
| `matgraph.connect` | `path: string, from: int, output: string, to: int, input: string` | Link an output pin to an input pin, replacing the input's link; loops are refused. Undoable. Returns `{check}`. |
| `matgraph.disconnect` | `path: string, to: int, input: string` | Remove the link into an input pin. Undoable. Returns `{removed, check}`. |
| `matgraph.remove_nodes` | `path: string, ids: [int]` | Delete nodes and their links (the Material Output stays). Undoable. Returns `{removed, check}`. |
| `matgraph.create_material` | `graph: string, path?: string` | Make a material asset (default: next to the graph) whose shader is the graph, with the graph's parameters exposed to material instances under their groups, default textures assigned and a fitting alpha mode. Undoable. Returns `{path}`. |
| `matgraph.users` | `path: string` | Material assets whose shader is the graph: `{materials}`. |
| `matfunc.create` | `path: string (ends in .matfunc), layer?: bool` | Create a material function (fails if it exists): one float input wired to one float output, or with `layer` a material layer (Tint and Roughness inputs into Make Attributes, an attributes output). Edit it with the `matgraph.*` methods (they take `.matfunc` paths). Undoable. Returns `{path, graph, check}`. |
| `matfunc.list` | — | The project's material functions with valid interfaces: `[{path, layer, inputs: [{name, ty, default}], outputs: [{name, ty}]}]`. |
| `matfunc.users` | `path: string` | Material graphs and functions that call the function: `{graphs}`. |
| `matgraph.add_function` | `path: string, function: string, x?: float, y?: float` | Add a Function node calling a material function (its pins: `in1`, `in2`, … and `out1`, `out2`, … in the function's order). Undoable. Returns `{id, check}`. |
| `sequence.create` | `path: string (ends in .sequence), sequence?: object` | Create a sequence (fails if it exists): the given sequence, else an empty 5 s one at 30 fps. Undoable. Returns `{path, sequence}`. |
| `sequence.get` | `path: string` | Read a sequence: `{path, sequence: {description, duration, frame_rate, loop_start, loop_end, tracks: [{name, target, muted, kind}]}}`. A track's `kind` is `{"Transform": {position, rotation, scale}}` (three curves each), `{"Property": {component, field, channels}}`, `{"CameraCuts": {cuts: [{start, camera, blend}]}}`, `{"Animation": {sections: [{start, end, clip, offset, speed, looping}]}}`, `{"Audio": {sections: [{start, clip, volume}]}}` or `{"Event": {keys: [{time, name, function, argument}]}}`; a curve is a list of keys `{time, value, interp: "Constant"\|"Linear"\|"Ease"\|"Bezier", in_tangent, out_tangent}`. Targets are entity paths (`"Car/Body"`; empty: the Sequence Player's entity). |
| `sequence.set` | `path: string, sequence: object, label?: string` | Write a whole sequence (same JSON as `sequence.get`; unknown fields and non-finite numbers are errors, keys are sorted). One undo step. Returns `{path, changed}`. |
| `sequence.key_transform` | `path: string, entity: int, time: float` | Key the entity's local position, rotation (Euler degrees, unwrapped to the nearest turn of the curve) and scale at `time` (snapped to a frame), creating its transform track. The entity needs a name its siblings do not share. Undoable. Returns `{track}`. |
| `sequence.key_property` | `path: string, entity: int, component: string, field: string, time: float` | Key a number or vector field (dot path: `intensity`, `color`, `material.base_color`) of the entity's component with its current value, creating the property track. Undoable. Returns `{track}`. |
| `sequence.key_setting` | `path: string, field: string, time: float` | Key a numeric scene setting (dot path into `scene.settings`, e.g. `environment.exposure_ev`). Undoable. Returns `{track}`. |
| `sequence.add_camera_cut` | `path: string, camera: int, time: float, blend?: float (0)` | Cut to a camera entity at `time`, blending from the previous cut over `blend` seconds; creates the Camera Cuts track. Undoable. Returns `{track}`. |
| `sequence.fields` | `entity: int` | What sequences can key on an entity: `[{component, field, channels, value}]` for every number and vector of 2–4 numbers of its components. |
| `sequence.sample` | `path: string, time: float` | The values at `time`: `{tracks: [{index, name, target, value}], camera: {from, to, blend}\|null, events: [names firing in the frame ending at time]}`. |
| `sequence.preview` | `path: string, time: float, playing?: bool (false)` | Edit mode: show the sequence at `time` in the viewport (a copy of the scene is posed; the scene itself does not change) and play its sounds as the timeline does: with `playing`, the sections the playhead crossed since the last call (after a stop or a jump, every section under it, part-way through); without, a short scrub grain of each section under the playhead when `time` moved. `sequence.end_preview` stops them. Returns `{time, camera, warnings, sounds: [{clip, position, grain}]}`. |
| `sequence.end_preview` | — | Stop previewing: the viewport shows the scene again. |
| `sequence.render` | `path: string, out: string (folder), width?: int, height?: int, fps?: int, encode?: bool` | Render the sequence in the edited scene (unsaved edits included) to `000001.png`, … in `out` (relative to the project; defaults: the project's window size and the sequence's frame rate); `encode` also writes `movie.mp4` with ffmpeg when installed. Needs a GPU. Returns `{frames, folder, video, encode_error}`. |
| `sequence.control` | `entity: int, action: "play"\|"pause"\|"stop"\|"seek"\|"status", time?: float` | Play mode: drive the Sequence Player on the entity. Returns `{time, duration, playing}`. |
| `audio.state` | — | Play mode audio snapshot: device, `game_paused`, voice limit, music voice, listener, `stats` (stolen/dropped/recycled/virtualized/promoted/refused voices, streams, clip cache and resident bytes), `buses` (volume, dB, mute, pausable, paused, output gain, enabled and running effects), `voices` (clip, bus, state `playing`/`paused`/`bus_paused`/`stopping`, virtual, priority, volume, output gain, pitch, rate, position, owner entity, spatial gain, doppler ratio, attenuation) and `clips` (streamed, format, duration, bytes, voices, pinned). |
| `audio.set_bus` | `bus: string, volume?: float (linear), volume_db?: float, muted?: bool, fade?: float (s, 0)` | Change a mixer bus of the running game; returns its `audio.state` entry. |
| `input.key` | `key: string, down: bool` | Press/release a key in the running game (e.g. "W", "Space"). |
| `input.mouse_button` | `button: int, down: bool` | Press/release a mouse button (0 left, 1 right, 2 middle). |
| `input.mouse_move` | `x: float, y: float` | Move the cursor (pixels from the top-left). |
| `input.mouse_motion` | `dx: float, dy: float` | Relative mouse motion (as from a locked cursor) for mouse-look; the cursor stays put. |
| `input.scroll` | `x?: float (0), y: float` | Scroll the mouse wheel (lines; positive y is away from the user). |
| `input.mouse_scroll` | `dy: float, dx?: float (0)` | Scroll the mouse wheel (lines; positive `dy` scrolls up), seen by `input.scroll()` on the next frame. |
| `ui.presets` | | UI element presets for a Create menu: `[{name, label}]`. |
| `ui.create` | `preset: string, parent?: int` | Create a UI element from a preset (`canvas`, `world_canvas`, `panel`, `text`, `hud_text` (a big outlined score text in the top-left corner), `image`, `button`, `toggle`, `slider`, `text_field`, `dropdown`, `scroll_view`, `vertical_layout`, `horizontal_layout`, `grid_layout`) with sensible defaults. Non-canvas presets go under `parent` when it is a canvas or UI element, else under the first screen canvas (created if there is none). Undoable. Returns `{id}`. |
| `ui.layout` | `width?: float, height?: float, dpi?: float (1)` | The computed UI layout for a game view of that size (default: the running game's view, else 1920×1080): `{screen, dpi, canvases: [{id, name, scale, size, sort_order, world_space}], elements: [{id, name, canvas, parent, depth, rect, corners, local_rect, parent_rect, anchor_min, anchor_max, pivot, clip, controlled, interactable, alpha}], errors}`. Elements are in draw order; `rect` is the screen bounding box `[x, y, w, h]`, `corners` the four rotated corners, `anchor_*`/`pivot` screen points (for handles), `local_rect`/`parent_rect` canvas units, `controlled` means a parent `ui_layout` places it. |
| `ui.hit` | `x: float, y: float, width?, height?, dpi?, interactive?: bool (false)` | Topmost UI element under a screen point: `{id, chain: [id, ancestors…]}` (`id` null when none). With `interactive` only elements that receive pointer hits count (what a click would hit). |
| `ui.set_rect` | `id: int, rect: [x, y, w, h], width?, height?, dpi?` | Move/resize an element to a screen rect (before rotation), keeping its anchors and pivot. Fails for elements placed by a parent `ui_layout`. Undoable. |
| `ui.anchor_preset` | `id: int, preset: string, pivot?: bool, snap?: bool, width?, height?, dpi?` | Apply an anchor preset (`top_left`, `top`, `top_right`, `left`, `center`, `right`, `bottom_left`, `bottom`, `bottom_right`, `stretch_top`, `stretch_middle`, `stretch_bottom`, `stretch_left`, `stretch_center`, `stretch_right`, `stretch_all`) keeping the on-screen rect; `pivot` also moves the pivot, `snap` moves the element onto the anchors. Undoable. |
| `ui.native_size` | `id: int` | Size an image element to its texture (times its UV rect). Undoable. Returns `{size}`. |
| `ui.state` | | Play mode UI state: `{focused, hovered, pressed, pointer_over_ui, keyboard_captured, text_edit: {caret, selection}, dpi, events: [{entity, event}]}`. |
| `ui.focus` | `id?: int` | Play mode: focus a button, toggle, slider or text field (keyboard navigation starts there); without `id` the focus is cleared. |
| `input.gamepad_connect` | `name?: string ("Virtual Gamepad")` | Plug a simulated gamepad into the running game. Returns {pad} (the lowest free id, 0-7). |
| `input.gamepad_disconnect` | `pad: int` | Unplug a gamepad; buttons it held are released (scripts see the release). |
| `input.gamepad_button` | `pad: int, button: string, down: bool` | Press/release a gamepad button (`South`/`A`, `East`/`B`, `West`/`X`, `North`/`Y`, `LeftBumper`, `RightBumper`, `LeftTrigger`, `RightTrigger`, `Select`, `Start`, `Guide`, `LeftStick`, `RightStick`, `DPadUp`/`Down`/`Left`/`Right`). |
| `input.gamepad_axis` | `pad: int, axis: string, value: float` | Set a gamepad axis (`LeftX`, `LeftY`, `RightX`, `RightY`: -1..1, +Y up; `LeftTrigger`, `RightTrigger`: 0..1). Values are clamped. |
| `input.text` | `text: string` | Type text into the running game (seen by `input.text()` / `input.edit_text()` next frame, or by the focused UI text field, which then keeps it from scripts; `"\b"` is Backspace). At most 1024 bytes per frame (the game's per-frame text buffer). Returns `{typed}`: characters accepted (fewer if earlier text this frame filled the buffer; control characters are dropped). |
| `input.action` | `name: string, player?: int` | State of an input action at the last frame: {down, pressed, released, triggered, value, vector, bindings}; with `player`, that local player's instance (only its devices). |
| `input.actions` | — | The project's action map (`input.ron`): {path, contexts: {name: {priority, enabled, consume}}, actions: {name: {kind, bindings, threshold, context, interaction}}}. Bindings use the text form (`key:Space`, `stick:Right~invert_y`); `interaction` is `press`, `hold:S`, `tap:S` or `double_tap:S`. |
| `input.set_action` | `name: string, kind?: "button"\|"axis"\|"vector", bindings?: [string], threshold?: float, context?: string, interaction?: string` | Create or replace an action in the project's `input.ron` (omitted fields keep the existing value, or the default for a new action). Validated like the game validates it; the file is rewritten in canonical form (comments are not kept). A running game hot-reloads it. Returns the action. |
| `input.remove_action` | `name: string` | Remove an action from the project's `input.ron`. Returns {removed}. |
| `input.set_context` | `name: string, priority?: int, enabled?: bool, consume?: bool` | Create or replace a context in the project's `input.ron` (omitted fields keep the existing value, or the default). Returns the context. |
| `input.remove_context` | `name: string` | Remove a context that no action belongs to from the project's `input.ron`. Returns {removed}. |
| `input.rebind` | `name: string, bindings: [string]` | Replace an action's bindings in the running game, as its controls menu would (`input.ron` is unchanged; the game's `input.export_bindings` sees the change). All bindings are validated first. |
| `input.reset_bindings` | — | Restore every action of the running game to `input.ron`. |
| `save.mode` | `mode?: "memory"\|"project"\|"user"` | Where play mode keeps saves and prefs (see above). Sets it when given; a running game switches at once (keeping its working save and preferences); fails, changing nothing, when the store is unavailable. Returns {mode}. |
| `save.list` | `store?: "saves"\|"prefs" (saves)` | Slot names in the play-mode store. Returns {slots}. |
| `save.read` | `slot: string, store?: "saves"\|"prefs" (saves)` | Decoded contents of a slot: {exists, values: {key: {type, value}}}. Corrupt slots are an error. |
| `save.working` | `store?: "saves"\|"prefs" (saves)` | The running game's working save (what scripts set with `save.*`, before `save.commit`) or its preferences, in the `save.read` form: {playing, values}; values is empty when not playing. |
| `save.write` | `slot: string, values: {key: {type, value}}, store?: "saves"\|"prefs" (saves), meta?: {string: string}, schema?: int, merge?: bool (false)` | Write a slot of the play-mode store, e.g. to seed a save before `play.start`. Values use the `save.read` form: types `int`, `float`, `bool`, `str`, `vec2`, `vec3`, `list` (value: `[{type, value}]`) and `map` (value: `{key: {type, value}}`). With `merge`, the values and metadata are added to the existing slot. The prefs store has the one slot `"prefs"` (the default there). Returns {slot, keys}. |
| `save.delete` | `slot: string, store?: "saves"\|"prefs" (saves)` | Delete one slot of the play-mode store (and its backup). Returns {deleted}. |
| `save.clear` | `store?: "saves"\|"prefs" (both)` | Delete every slot of the play-mode store. Returns {deleted}. |
| `log.read` | `since?: int` | Log entries after sequence number `since`. A script's compile errors and warnings are logged once (source: the script, message: the checker's rendered text) whether the editor's check or the game's hot reload found them, and leave the log when the script compiles again, so the error count is the project's current problems. |
| `log.clear` | — | Clear the log. |
| `log.groups` | `since?: int` | The log as the console's collapse mode shows it: repeated messages grouped across the whole log, also when they come from different entities (the `entity #N:` prefix is set aside); warnings and errors also when only their numbers differ (`index 178`/`index 179` at the same script line: `message` is the latest, `varies` is true). Returns {groups: [{level, source, message, varies, count, entities, first_seq, last_seq}]} ordered by `last_seq` (a message that keeps repeating comes last, like new console output). |
| `history.undo` | — | Undo the last edit. |
| `history.redo` | — | Redo. |
| `history.list` | — | The undo history (what the Undo History panel lists): {done: [label], undone: [label], saved}; `done` is oldest first (its last step is what `history.undo` undoes), `undone` lists the redo steps, next first; `saved` is the number of done steps at which the scene is its saved file (the panel's **saved** tag; `null` when no state in the history is, e.g. after an edit made past an undone save). |
| `history.jump` | `done: int` | Undo or redo until exactly `done` steps are done (0 = the state before the oldest remembered step), as clicking a step in the Undo History panel does. Stops with the error of a step that cannot be undone or redone (the steps before it stay applied). Returns {steps: [label undone or redone, in order], done, undone}. |
| `selection.get` | — | The selection: {id: primary id or null, ids: [all selected ids]}. |
| `selection.set` | `id?: int\|null, ids?: [int]` | Select one entity (`id`, null clears) or several (`ids`, the last is primary). |
| `render.screenshot` | `path?: string, width?: int, height?: int, camera?: "game"\|"editor", view?: string` | Render the active world to a PNG (absolute or project-relative path), optionally in a debug view (see render.debug_views). Returns {path}. |
| `render.exposure_meter` | `camera?: "game"\|"editor"` ("editor") | Meter the exposure of the active world like the Exposure card: {scene_ev100 (the camera EV100 that exposes the view's average as middle grey), camera_ev100 (what the frame was exposed with, eye adaptation included), stops_over (scene − camera; positive renders brighter than metered), target_ev100 (eye adaptation's target, null when off), histogram: [{ev100, share}] (64 bins of the view's luminance)}. |
| `render.stats` | `draws?: bool (false)` | Statistics of the last rendered frame (the viewport, or the last render.screenshot in headless mode): {draw_calls, triangles, gpu_ms, gpu_passes: [{name, ms}] or null, gpu_details: [{name, group, ms}] or null, gpu_draws: [{mesh, instances, triangles, transparent, ms}] or null} (`gpu_details`: the passes timed inside the groups: each shadow cascade, the local-light shadows and, where the GPU writes timestamps inside passes, the forward pass's opaque, outline, sky & fog and transparent draws). GPU timing is off until asked for: a call turns it on for the next 120 frames, so the first call (or one after a pause) may return `gpu_passes: null`; call again after a frame or two (the viewport's statistics overlay keeps it on while shown). `null` also without GPU timestamp support. `draws: true` times each opaque and transparent forward draw as well (for the next 120 frames, or while the overlay's *Time each draw* is on): `gpu_draws` lists the 32 costliest of a frame, costliest first, `mesh` naming the primitive or `model path: node`; `null` when not asked for or the GPU cannot write timestamps inside passes. A draw's time is the span from the end of the work before it to its own end: the GPU overlaps draws, so it ranks them but is not the cost of the draw alone (see `docs/renderer.md`, *Frame statistics*). |
| `profiler.start` | `frames?: int (100000), deep?: bool (false)` | Start a frame profile of at most `frames` frames (replacing a running one): CPU scopes of the simulation steps, scripts (one span per hook call, named `path::hook`), physics, animation, scene extraction and renderer phases, GPU pass times and counters (draw calls, triangles, entities, physics bodies, memory). `deep` also times every Spark function a hook calls, as spans nested under it (scripts run slower meanwhile: the native-code tier is off). A frame ends with each editor tick and each frame of `play.step`. See `docs/profiling.md`. |
| `profiler.stop` | `path?: string (.ember/profile.json), skip?: int (0)` | Stop the profile, drop the first `skip` frames (warm-up), write a Chrome trace to `path` (open it in <https://ui.perfetto.dev>) and the summary table next to it (`.txt`). Returns `{frames, trace, summary_path, summary}`; `summary` rows are `{name, frames, calls_per_frame, avg, p50, p95, max}` in milliseconds per frame (`gpu: ` rows are GPU pass groups, `count: ` rows counters). Relative paths stay inside the project. |
| `profiler.record` | `on?: bool (true), deep?: bool (false), target?: "play_mode"\|"editor"` | Start (or with `on: false` stop) recording like the Profiler window's **Record** button: a capture that keeps the latest 600 frames until stopped. `target` (the window's **Target**, unchanged when omitted, `play_mode` at first) keeps only the frames in which the game advanced (`play_mode`: stopping the game keeps its frames) or every editor tick (`editor`). Returns `profiler.status`. |
| `profiler.status` | | `{recording, deep, target, skipped, frames, first, last}`: whether a capture runs, whether functions are timed, which frames the target keeps and how many it left out, and the frames kept for inspection (numbers of the oldest and newest, `null` when none). Frames of any running capture are kept, including one started with `profiler.start`. |
| `profiler.frames` | `last?: int (120)` | The latest kept frames, oldest first: `[{index, frame_ms, categories: {scripts, physics, animation, render, simulation}, other_ms, gpu_ms, counters}]`. Categories split the frame without double counting (each scope's self time goes to the nearest categorised scope around it); `other_ms` is the rest of the frame (editor UI, idle). |
| `profiler.frame` | `index?: int (latest), by_entity?: bool (false)` | One kept frame as a call tree: `{index, frame_ms, gpu: [{name, ms}], counters, tree}`; tree nodes are `{name, calls, total_ms, self_ms, children, entity?}` with same-named calls under one parent merged, costliest first (one root per thread when several recorded). `by_entity` splits each script hook into one node per entity (`entity` is its id), like the Profiler window's **Per entity** switch. |
| `profiler.hotspots` | `frames?: int (all kept), limit?: int (30), by_entity?: bool (false)` | Scopes ranked by self time over the latest `frames` kept frames: `[{name, self_ms, total_ms, calls, frames, entity?}]` (per-frame averages; `by_entity`: one row per script hook and entity). |
| `profiler.export` | `path?: string (.ember/profile.json)` | Write the kept frames as a Chrome trace and summary table (like `profiler.stop`) without stopping. Returns `{frames, trace, summary_path}`. |
| `render.debug_views` | — | Names of the debug views accepted by render.screenshot `view` (lit, unlit, normals, ...). |
| `material.create` | `path: string, material?: object, overwrite?: bool` | Create a .material.ron asset (fields of a mesh renderer's material; missing ones use defaults). Returns {path}. |
| `material.read` | `path: string` | Read a material asset. Returns {path, material, resolved, warning}: `material` as the file stores it (for an instance: its `parent` and `overrides`), `resolved` with its parents applied (what renders), `warning` why they could not be (null when fine). |
| `material.create_instance` | `parent: string, path?: string` | Create a material instance of `parent`: a new `.material.ron` that inherits every field it does not override (default path `<parent name>_instance.material.ron` next to it). Returns {path}. |
| `material.reset_override` | `path: string, field: string` | Make a material instance inherit `field` (or an entry such as `shader_params.tint`) from its parent again (one undo step). Returns {path, material} (with its parents applied). |
| `material.parameters` | `path: string` | The parameters a material instance of `path` shows (the list its root material exposes, or the standard PBR fields when it exposes none). Returns {parameters: [{field, name, group, overridden}]}; `field` is a material field or an entry such as `shader_params.tint`. |
| `material.set_parameters` | `path: string, parameters: [{field, name?, group?}]` | Expose parameters of a (non-instance) material to its instances, with the names and groups their inspectors show (like Unreal's material parameters; one undo step). Returns {parameters}. |
| `material.instance_for` | `id: int, primitive?: int` | Give one object its own variation of its material: creates a material instance of the asset `primitive` (default: the first drawn with an asset) renders with, named after the entity, and assigns it there (a model's embedded material is extracted first). Returns {path}. |
| `material.make_matte` | `id: int` | Fix materials that render like glossy plastic by accident (a non-metal, opaque material with roughness about 0, as many exporters write): gives those of the entity's mesh and of its model roughness 0.6, extracting the model's embedded materials first. Returns `{changed: [material paths]}`. |
| `material.write` | `path: string, material: object` | Patch a material asset with the given fields (running renderers hot-reload it). On a material instance the fields set become overrides unless the patch lists `overrides` itself. Returns {path, material}. |
| `shader.presets` | — | The built-in custom material shaders (toon ramp, triplanar, vertex colour blend, wind, dissolve, blockout grid). Returns {presets: [{id, name, reference, shader: {description, params, hooks, alpha_clip}}]}; a material uses one with `shader: reference`. |
| `shader.check` | `shader: string` | Compile a custom shader (`builtin:<id>` or a project .wgsl path) exactly as the runtime will. Returns {reference, shader?: {description, params, textures: [{name, kind, label}], hooks, alpha_clip}, error?: string, line?: int}; with an error, materials using it render magenta. |
| `shader.create` | `path?: string, preset?: string, overwrite?: bool` | Write a new .wgsl shader: an editable copy of a preset, or a starter template. Without `path`, a free shaders/<preset>.wgsl is chosen. Returns {path}. |
| `material.assign` | `id: int, path: string, primitive?: int` | Make a material asset the material of an entity's mesh renderer (one undo step): per-primitive slots are cleared, and the inline tint (base colour, emissive, fading alpha mode) and the per-parameter `material_overrides` are reset so the object looks like the asset. With `primitive`, only that primitive's material slot is set and the other primitives keep theirs (what dropping a material on a part of a model in the scene view does; a mesh with one primitive takes it whole). A missing or unparsable material file is refused before anything changes. Returns {path, replaced_slots}, or {path, primitive, slot} with `primitive`. |
| `material.extract_gltf` | `path: string, out_dir?: string, overwrite?: bool, reuse?: bool, assign?: bool \| int[]` | Extract a glTF model's materials to .material.ron files and its textures to PNGs. With `assign` the model's import settings bind them (its material remap: every instance in every scene renders with them unless it sets a slot of its own); a list of entity ids also makes them those instances' per-primitive material slots (one undo step). Existing files are reused unless `overwrite`. With `reuse` (like `asset.import`'s `reuse_materials`; default `false` here) a model material named like a material asset the project already has (or identical to one, for exporter default names like `Material.001`) uses that asset instead of a new copy. Returns `{materials, textures, reused` (the project's materials used instead of copies)`, assigned}` (the entities given slots). |
| `asset.preview` | `path: string, size?: int, out?: string` | Render the picture the asset browser shows for a material (on a sphere), a .glb/.gltf model, a prefab (everything it draws, framed; an error for one that draws nothing) or an .hdr sky to a PNG (`out`: a `.png` path, absolute or project-relative and not hidden, replaced atomically; default .ember/preview.png). `size` 16-1024, default 256. Returns {path, width, height}. |
| `asset.preview_environment` | `environment?: string` | Where material and model previews (thumbnails, the material inspector, `asset.preview`) are lit: "studio" (default: a neutral grey sky and a fixed white key light), "scene" (the open scene's sky, ambient light, exposure, tone mapping and first active directional light), "sky:day", "sky:overcast", "sky:sunset" or "sky:night" (a built-in sky preset with its sun and exposure) or the path of a project .hdr sky (with the studio key light). With `environment`, changes it (saved per project in .ember/viewport.ron). Returns {environment}. |
| `material.effective` | `id: int` | The material each primitive of an entity's mesh renderer renders with: [{source: slot\|asset\|inline\|remap\|model, label, material, base, warning}] (`remap`: the model's material asset from its import settings) (`material`: values after overrides and tint; `base`: the source material before them). |
| `data.schemas` | — | The structs of the project's game scripts that data assets can follow (no entities or functions in them): {schemas: [{script, name, fields: [{name, type, asset?, default, variants?\|fields?\|element?}]}]}. |
| `data.create` | `path: string (.data.ron), script: string, schema: string` | Create a data asset of struct `schema` declared in `script`, every field at its default. Refuses an existing file. Returns {path}. |
| `data.get` | `path: string` | A data asset: {path, script, schema, fields (as in data.schemas, null when the schema is missing), stored: {field: value} (what the file sets), values: {field: value} (what data.load returns: defaults filled in), problems: [string]}. |
| `data.set` | `path: string, values: {field: value\|null}` | Set fields of a data asset, each converted to its field's type (a vec3 or color is [x, y, z], an enum its variant name, a struct a map of its fields); null, or the declared default, resets a field. Nothing is written if one value does not fit. One undo step; a running game gets on_data_changed. Returns {stored}. |
| `asset.import` | `files: string[], dir?: string, scale?: number, up_axis?: "Y"\|"Z", extract_materials?: bool, reuse_materials?: bool, per_file?: {<file>: {scale?, up_axis?, extract_materials?}}` | Copy files from outside the project into it (a folder per type unless `dir`; free names on collision; a .gltf brings its buffers and images). A folder imports every file below it (hidden files and symbolic links skipped) into a new folder of its name under `dir` (or assets/), keeping its layout. A Wavefront .obj is converted to a .glb with its .mtl materials and textures embedded. Models store `scale`, `up_axis` and (with `extract_materials`) their extracted materials as import settings; extraction uses the project's material of the same name (or an identical one, for exporter default names like `Material.001`) instead of a new copy unless `reuse_materials` is false. `per_file` gives single files (by source path) their own values. Returns {imported, dependencies, materials, reused_materials, textures, warnings, converted}. |
| `model.import_settings` | `path: string` | A model's import settings: `{scale, up_axis, baked, materials, material_names, collision, normals, smoothing_angle, tangents, optimize, lod_count, lod_reduction, texture_max_size, texture_compression}`. Scale and up axis are part of the asset (baked into the model when it loads; `baked` is false only in settings files written before that, which applied them to placed instances' roots); `materials` is the model's material remap (by glTF material; every instance uses it unless it sets a slot of its own); `collision` (`"None"`\|`"Box"`\|`"ConvexHull"`\|`"Mesh"`) applies when it is placed in a scene; `normals` (`"Import"`\|`"Smooth"`\|`"Flat"`), `tangents` (`"Import"`\|`"Generate"`), `optimize`, generated levels of detail (`<node>_LOD<n>` nodes) and the embedded images' `texture_max_size` (int\|null) and `texture_compression` (`"Auto"`\|`"Off"`) apply every time it loads. `animation_sources` (listed when there are any): `[{model, clips?, bone_map?}]`, other models whose clips the model plays, retargeted onto its skeleton when it loads (`clips`: the ones taken, empty for all; `bone_map`: `{<this model's bone>: <source bone>\|""}` overriding the automatic matches; see [animation.md](animation.md#retargeting)). |
| `model.set_import_settings` | `path: string, settings: {scale?, up_axis?, materials?, collision?, normals?, smoothing_angle?, tangents?, optimize?, lod_count?, lod_reduction?, texture_max_size?, texture_compression?, animation_sources?}` | Change a model's import settings (missing fields keep their values; values are clamped: `smoothing_angle` 0-180, `lod_count` 0-4, `lod_reduction` 0.1-0.9). Scale, up axis, materials and geometry settings reload the model everywhere; a scale or up-axis change re-bases the root nodes of its placed instances in the open scene (one undo step) and in other scenes and prefabs (on disk), keeping parts moved by hand where they were; `collision` applies to placements made afterwards; geometry settings rewrite the `lod` of its instances in the open scene (one undo step) and in the project's other scenes and prefab files (rewritten on disk, listed in the console). A broken settings file is replaced (defaults plus the given fields, with a console warning). Returns the stored settings. |
| `model.retarget_report` | `path: string, source: string, bone_map?: {<bone>: <source bone>\|""}` | How the bones of model `path` match those of model `source` when it borrows its animations (`animation_sources`): `{bones: [[bone, source bone\|null]], source_bones, clips, warnings}`. Bones match by name, then by a canonical form (`mixamorig:LeftUpLeg` = `thigh_l`); `bone_map` overrides. |
| `retarget.preview` | `target: string, source: string, clips?: [string], bone_map?: {<target bone>: <source bone>\|""}, clip?: string, time?: number, playing?: bool, speed?: number (0–4), step?: number` | Open or update the retarget preview (the Retarget Animations window): model `source` playing a clip on the left and, retargeted with `bone_map` (unsaved), model `target` playing it on the right, in lockstep. `time` scrubs (and pauses), `step` advances that many seconds. Returns `{target, source, clip, time, duration, playing, speed, clips, retargeted` (the clips that retarget)`, matched, bones: [[bone, source bone\|null]], source_bones, warnings}`. |
| `retarget.close` | | Close the retarget preview. Returns `{closed}`. |
| `retarget.bake` | `target: string, source: string, clips?: [string], bone_map?: {..}, out?: string` | Write `source`'s clips retargeted onto `target` to a .glb of their own (default `<target>_from_<source>.glb` next to the target; replaced if it exists): the target's skeleton (no meshes) and the clips. It plays on the target, and on models built like it, as an animation source whose bones all match by name, without the source model. One undo step. Returns `{path, clips, warnings}`. |
| `retarget.apply` | `target: string, source: string, clips?: [string], bone_map?: {..}, replacing?: string` | Make `target` play `source`'s clips everywhere: store the source in its import settings (`animation_sources`), in place of an entry for the same model or for `replacing`. Returns the stored import settings. |
| `model.dimensions` | `path: string` | A model's size and parts: `{min, max` (file units, as authored)`, size` (metres at its import scale and up axis)`, parts: [{node, name, min, max}]` (top-level nodes with geometry)`, stacked` (several similar parts overlapping at the origin: a kit that can be split)`, suggestion: {scale, message, severe}\|null}` (a better import scale when the size is implausible, e.g. a centimetre file). |
| `model.split` | `path: string, dir?: string` | Split a model whose top-level parts are separate objects (a kit) into one prefab per part, into `dir` (default `<model>_parts` next to it; existing files are never overwritten). The parts keep using the model's meshes and import settings. Animated models are kept whole (error). Returns `{prefabs}`. |
| `model.spread_parts` | `id: number` | Line up the parts of a placed kit (`id` is the placed model's root; its separate objects were authored at the same spot, so they stand stacked) side by side along X, centred on the instance, as one undo step; the instance keeps its transform. The inspector offers the same as *Spread apart* on a stacked kit. Returns `{moved}`. |
| `texture.import_settings` | `path: string` | A PNG/JPEG texture's import settings and what they give: `{settings: {color_space: "Auto"\|"Srgb"\|"Linear", max_size: int\|null, mipmaps, compression: "Auto"\|"Off"}, info: {width, height, loaded_width, loaded_height, format, data_map, srgb_as_color, srgb_as_data, compressed, gpu_bytes}}` (`compressed`: stored as BC7, or BC5 as a normal map; `gpu_bytes` counts that). |
| `texture.set_import_settings` | `path: string, settings: {color_space?, max_size?, mipmaps?, compression?}` | Change a texture's import settings (missing fields keep their values; `max_size` null for the file's size, else rounded down to a power of two 32-8192). Every use of the texture reloads with them. A broken settings file is replaced (defaults plus the given fields, with a console warning). Returns `{settings, info}` like `texture.import_settings`. |
| `export.game` | `out_dir: string, target?: string, player?: string, zip?: bool, native_scripts?: bool` | Export a standalone game for `target` (`linux`, `windows` or `macos`; default: this system): player executable + .pak bundle, or a `.app` for macOS. Unless `native_scripts` is `false`, the scripts are compiled to native code ([docs/spark/aot.md](spark/aot.md)) with the C compiler found for the target (`SPARK_AOT_CC` chooses one) and the library ships with the game (`<game>_scripts.so`/`.dll` next to the executable, `Contents/Frameworks/<game>_scripts.dylib` in the `.app`); without a compiler the export still succeeds and a note says why the scripts were not compiled. With `zip`, the game is also zipped for sharing as `<game>-<target>.zip` (a folder named after the game holding the executable and the .pak, or the `.app` with its links kept as links; Unix permissions recorded, so the executable starts after unzipping), next to `out_dir` when that folder is named after the target (`my-game-build/linux`) and inside it otherwise; the result gets `zip: {path, bytes, files}`, or `zip_error: string` when zipping failed (the export itself is still done and reported). A zip an earlier export left there is brought up to date even without `zip`, so it never holds the old game. `player` is an ember-player built for the target (default: the editor package's `players/<target>/`, then cargo's release folders, next to the editor, cargo's debug folders); a player for another system or CPU is refused. On a Mac the `.app` is signed ad hoc. Returns `{target, package, executable, bundle, asset_count, baked_models, baked_textures, bundle_bytes, executable_bytes, signed, notes, identifier_assigned, escape, native_scripts}` (`native_scripts`: `{library, modules, functions, bytes}` of the shipped scripts library, or `null`) (`baked_models`: models whose processed geometry, from their import settings, was baked into the bundle so the game does not process it on load; `baked_textures`: block-compressed textures baked into the bundle, so the game neither compresses nor decodes them); `notes` lists what to do before sharing (a debug, wrong-version or stale player, signing, Gatekeeper, lost executable permissions); `escape` says what Escape does in the game (the built-in pause menu, or left to the game because of a named script line or input action). |
| `export.itch_status` | `target?: string, project?: string, folder?: string` | Whether exports can be uploaded to itch.io from here: {installed, path, version, logged_in, project_key, ready, advice} for butler (itch.io's uploader; logged in means `butler login` was run, BUTLER_API_KEY is set or the project has a saved API key, see `export.itch_set_key`; the editor never reads butler's own credentials). With `target`, also `channel` (windows, linux or mac); with `project` ("user/game") and `folder` as well, `command`: the butler arguments that upload the export folder. |
| `export.itch_set_key` | `key?: string` | Save an itch.io API key (itch.io → Settings → API keys) for this project's uploads, or forget it (no `key`). Kept in `.ember/itch_api_key` (readable by the user only, listed in `.ember/.gitignore`, never exported or logged) and handed to butler as BUTLER_API_KEY. Returns the `export.itch_status` fields. |
| `export.itch_push` | `folder: string, project: string, target: string` | Upload the exported game in `folder` (relative to the project or absolute; built for `target`) to the itch.io `project` ("user/game") with butler, on the target's channel and versioned with the project's version. Runs in the background, one upload at a time; errors when butler is missing or has no login. Returns the upload's state (see `export.itch_push_status`). |
| `export.itch_push_status` | — | The itch.io upload running or finished last: {destination, folder, running, ok, error, progress (butler's last line), fraction (0-1, from its last percentage)}, or null. |
| `export.targets` | `players?: {target: path}` | Readiness of every export target: `[{target, label, host, player, problem, guidance, details}]`; `guidance` (`{summary, steps, build_command, ready_to_build}`) says how to get a missing player on this machine; `details` (`{build, size_bytes, warnings}`) describes the player that would ship: `build` is its build marker (`{version, profile, target, opt_level, debuginfo, debug_assertions}`, `null` for players without one) and `warnings` explains a debug build before it ships. `players` checks chosen paths instead of searching. The toolchain probe is cached for 30 s. |
| `nav.bake` | `agent_type?: int, settings?: object` | Bake the scene's navmeshes: one per `nav_mesh_surface` (one per agent type; the lowest-id surface wins when two share a type), or with `agent_type` only that type's. Each goes to its `baked_path` (default `navmesh/<scene>.navmesh` for agent type 0, `navmesh/<scene>.agent<N>.navmesh` for type N; new paths are recorded in the components as one undoable edit). `settings` overrides surface fields for this bake only, e.g. `{"cell_size": 0.1}`; unknown fields (and `agent_type`) are rejected, and two surfaces baking into the same path are an error. Returns the default (or requested) mesh's `{agent_type, surface, path, bytes, polys, tiles, grid_tiles, verts, detail_tris, input_triangles, entities, links, collect_ms, bake_ms, save_ms, total_ms, warnings}` plus `bakes`: the report of every baked mesh. |
| `nav.info` | `agent_type?: int` | The default (or `agent_type`'s) navmesh: `{agent_type, surface, baked_path, asset_exists, loaded, source ("asset"\|"play"), status, polys, tiles, links, bounds, stale, bake_at_runtime, settings, agents, agent_types}`; `stale` is true when the scene's geometry or settings changed since the bake (edit mode); `agent_types` lists `{agent_type, surface, baked_path, asset_exists, loaded, polys, tiles, stale}` for every agent type. |
| `nav.fit_bounds` | `agent_type?: int` | Fit the bake box (`bounds`, half extents around the surface's entity) of every `nav_mesh_surface` (or `agent_type`'s) to the scene's static geometry plus an agent's height, rounded up to half metres, as one undo step (the inspector's **Fit to Scene**). Returns `[{surface, agent_type, bounds}]`; refused in play mode. Bake afterwards. |
| `nav.clear` | `agent_type?: int` | Delete the baked assets of every agent type (or of `agent_type`); returns the first one's `{path, deleted}` and `cleared: [{agent_type, path, deleted}]`. |
| `nav.path` | `from: [x,y,z], to: [x,y,z], agent?: int, agent_type?: int` | Debug path query without play mode (in play mode on the running game's navmesh); `agent` uses that entity's `nav_agent.area_mask` and `agent_type`, `agent_type` picks the navmesh (a type without one uses the default mesh, like agents). Returns `{found, agent_type, partial, length, points, kinds, polygons}`; `length` counts jump links at their arc length. |
| `nav.debug` | `max_lines?: int (50000), max_triangles?: int (50000), agent_type?: int` | Debug geometry of the default (or `agent_type`'s) navmesh for overlays: `{lines: [[ax,ay,az, bx,by,bz, r,g,b,a]], triangles: [[ax,ay,az, bx,by,bz, cx,cy,cz, r,g,b,a]], total_lines, total_triangles}` (polygon edges, links — jump links as their arc, teleporters dashed —, obstacles; detail triangles colored by area). |
| `test.list` | — | The tests of the project's game scripts (`test "name" { }` blocks, outside editor/ and addons/): {tests: [{path, name, line}]}, by path then line. |
| `test.run` | `path?: string, name?: string, filter?: string` | Run tests: all of them, one file's (`path`), one (`path` and `name`) or those whose name or path contains `filter`. Each runs in a fresh empty game of its own against the files on disk. Returns {ok, summary, passed, failed, results: [{path, name, line, passed, message, trace: [{path, line, col, function}], output, millis}], errors: [{path, message, line}]} (errors: files whose tests did not compile). |
| `debug.state` | — | Debugger state: {playing, paused, pause: {entity, entity_name, script, reason (breakpoint\|step\|pause\|error\|warning), error, frames: [{function, path, line, col}], origin: {kind (signal\|message), name, source, source_name, script, frames}\|null}\|null, breakpoints: {path: [line]}, rules: {path: {line: {condition?, hit_count?, log?}}}, pause_on_error, watches}. |
| `debug.set_breakpoints` | `path: string, lines: [int]` | Replace the breakpoints of a script (empty list clears). Lines without code move to the next line with code. Saved per project (.ember/debug.json) and applied to the running game. Returns {path, lines}. |
| `debug.toggle_breakpoint` | `path: string, line: int` | Add or remove one breakpoint (a line without code means the next line with code). Returns {path, line, set} with the line actually used. |
| `debug.set_breakpoint_rule` | `path: string, line: int, condition?: string, hit_count?: {equals\|at_least\|every: int}, log?: string` | Make the breakpoint at path:line conditional (stop only when `condition`, a watch expression, is true; one that fails or is not a bool stops with a warning), stop only on some hits (`hit_count`, counted while the condition holds, from the start of play or the rule's last change), or a logpoint (`log`: log the message to the console, each `{expression}` replaced by its value and `{{`/`}}` for braces, instead of stopping). Adds the breakpoint if needed; no rule fields make it a plain breakpoint again. Saved with the breakpoints (.ember/debug.json) and moved with them when the script is edited. Returns {path, line, rule}. |
| `debug.clear_breakpoints` | `path?: string` | Remove the breakpoints of one script, or all. |
| `debug.pause_on_error` | `enabled: bool` | Pause the game at a script's runtime error (inspect the stack and locals; continuing reports the error), and right after a `send` to an entity that is not set (reason `warning`; continuing goes on). Saved per project. |
| `debug.continue` | — | Resume the paused script; the frame finishes unless it hits another breakpoint. Returns debug.state. |
| `debug.step_over` | — | Run to the next line of the paused function (calls run through). Returns debug.state. |
| `debug.step_into` | — | Run to the next line executed, entering called functions (also a function of another script called through a script handle). Returns debug.state. |
| `debug.step_out` | — | Run until the paused function returns, stopping at the next line of its caller, also a caller in another script that called it through a script handle (a function a signal or message called has none: the game goes on). Returns debug.state. |
| `debug.pause` | — | Pause at the next script line the running game executes (resumes a play-paused game so it can get there). Fails if a script is already paused. |
| `debug.stack` | — | The paused call stack: {frames: [{function, path, line, col}], text} (innermost first; text is copyable). |
| `debug.locals` | `frame?: int (0)` | Variables of a frame of the paused script: {frame, locals: [var], globals: [var]} where var = {name, ty, value, children?}; globals start with `self`. |
| `debug.evaluate` | `expr: string, frame?: int (0)` | Evaluate a watch expression (variables, constants, enum variants, fields, entity properties, indexing, operators, `f"..."`, pure builtins; no script/engine calls, no array/map/struct literals) in a paused frame. Returns a var tree. |
| `debug.coroutines` | `entity?: int` | The running game's coroutines (of one entity, or all), paused or not: {coroutines: [{entity, entity_name, script, id, function, at_function, path, line, wait, kind (start\|seconds\|realtime\|frames\|signal), running}]} in entity, script and start order; `line` is where it waits (0 before it first ran). |
| `debug.state_machines` | `entity?: int` | The running game's state machines (`ember/state_machine.spk` machines kept in a script variable), of one entity or all: {playing, machines: [{entity, entity_name, index, script, variable, state, elapsed, changes, recent: [{from, to, at, after, count}]}]} in entity, script and declaration order; `recent` holds the last 16 transitions, oldest first (`at`: game time, `after`: seconds spent in `from`, `count` > 1: that many changes in one frame). Empty outside play mode. |
| `debug.set_watches` | `watches: [string]` | Replace the watch list (saved per project, at most 64). Returns debug.watches. |
| `debug.watches` | `frame?: int (0)` | The watch list evaluated in a frame of the paused call, or **live** while the game runs (against the selected entity's scripts, else the last paused entity's; evaluation only reads): {watches: [{expr, value, error, out_of_scope, live}]} (out_of_scope: it failed only because a name it uses is not in scope; live: evaluated while running). |
| `level.raycast` | `origin: [x,y,z], direction: [x,y,z], exclude?: [int], ground?: bool (true)` | Cast a ray against the triangles of the visible meshes (skipping `exclude` and their descendants) and, unless `ground: false`, the ground plane y = 0. Returns {hit: null \| {entity (null for the ground), point, normal, distance}}. |
| `level.nearest_vertex` | `point: [x,y,z], exclude?: [int], max_distance?: float (1)` | The mesh vertex nearest to `point` within `max_distance` (vertices of `exclude` and their descendants ignored). Returns {vertex: [x,y,z] \| null}. |
| `level.snap_vertex` | `ids: [int], target: [x,y,z], source?: [x,y,z], max_distance?: float (1)` | Vertex snapping: move the objects so their vertex nearest to `source` (default: nearest to `target`) lands exactly on the scene vertex nearest to `target` (within `max_distance`). One undo step. Returns {source, target, offset}. |
| `level.place_on_surface` | `ids: [int], origin: [x,y,z], direction: [x,y,z], align?: bool (false)` | Surface snapping: cast the ray (ignoring the objects themselves) and rest the objects' lowest point on the surface it hits (meshes, else the ground plane); `align` turns their up axis to the surface normal. The objects move rigidly around the first one's origin. One undo step. Returns the hit. |
| `level.blockout_create` | `blockout?: object ({shape: {Stairs: {height, length, width, steps (0: from the height)}}}, {shape: {Ramp: {height, length, width}}} or {shape: {Wall: {length, height, thickness, opening_width, opening_height, sill, offset}}} or {shape: {Platform: {width, depth, height}}} or {shape: {Pillar: {width, depth, height, round}}}, pivot?: "LowEdge"\|"Center"; default stairs), position?: [x,y,z], yaw_degrees?: float, parent?: int` | Create a parametric blockout piece: a static root with the `blockout` component and generated, collidable parts (tagged `blockout_part`) standing on its origin. Stairs and ramps climb along +Z, by default starting at the origin (pivot `LowEdge`; `Center` centres them on it). One undo step. Returns {id, parts}. |
| `level.blockout_set` | `id: int, blockout: object` | Change a blockout piece's parameters and regenerate its parts (existing parts are reused; their material and collider settings carry over; untagged children are kept). A `pivot` given in `blockout` moves the piece's origin without moving its geometry. One undo step each. component.set/patch on `blockout` regenerate too. Returns {id, parts}. |
| `level.resize_face` | `id: int, face: "+x"\|"-x"\|"+y"\|"-y"\|"+z"\|"-z", size: float (0.01..=10000)` | Brush-style resize: make the object's mesh measure `size` metres (world) along the axis of `face` (in its local space) by moving that face; the opposite face stays where it is. One undo step. Returns {transform}. |
| `level.extrude_face` | `id: int, face: "+x"\|"-x"\|"+y"\|"-y"\|"+z"\|"-z", distance: float (0.01..=10000)` | Extrude a face of a box (a cube primitive without children) into a new box `distance` metres thick, attached flush to that face with the same section, orientation, material and physics. One undo step. Returns {id} of the new box. |
| `level.extrude_blockout` | `id: int, side: "+x"\|"-x"\|"top"\|"+z"\|"-z", distance: float (0.01..=1000, local units)` | ProBuilder-style extrusion of a parametric blockout piece: add a new piece `distance` deep touching that side of it (local axes; +z is a ramp's or stair flight's high end), with the same rotation and scale. Platforms grow a platform from any side (stacked on the top), pillars a pillar; walls continue along their length (no opening), rise on top or thicken; the high end of a ramp or stairs grows a landing level with its top and their sides another flight. One undo step. Returns {id} of the new piece. |
| `level.scatter` | `prefabs: [string], points: [[x,y,z]] (brush centres on surfaces), normal?: [x,y,z] ([0,1,0]), radius?: float (3), density?: float (0.1 per m²), random_rotation?: bool (true), scale_min?: float (0.8), scale_max?: float (1.2), align_to_normal?: bool (false), surfaces?: "any"\|"stroke_start"\|"selected" (any), max_slope?: float (90, degrees), avoid_overlaps?: bool (false), seed?: int (0), erase?: bool (false)` | The scatter brush as one stroke (one undo step): at each point, place prefab instances at random spots of the disc, each resting on the surface under it, at least the density's spacing apart (also from props already there), turned and sized at random; surface filters skip spots on other objects than the one under the first point (`stroke_start`) or than the selected objects and their children (`selected`), surfaces steeper than `max_slope`, and with `avoid_overlaps` spots where the prop would poke into another object; they go into a folder tagged `scatter` ("Scatter: <prefab>") in the active folder, or at the scene root without one. With `erase`, remove instead the scattered instances of those prefabs (of any when `prefabs` is empty) within the disc. The same seed gives the same result. Returns {placed: [int], erased: int}. |
| `level.arrange` | `ids: [int], op: "align_x"\|"align_y"\|"align_z"\|"distribute_x"\|"distribute_y"\|"distribute_z"\|"snap_to_grid"\|"align_to_surface"\|"drop_to_floor", step?: float (snap_to_grid; 1)` | Edit › Arrange: align the objects' origins on an axis to the first object's, space them evenly along an axis between the outermost two (order kept), round each origin (pivot) to the grid of `step`, rest each object's lowest point on the surface under its pivot turned to its slope, or drop it straight down (keeping its rotation) onto the highest surface under its footprint. Surfaces count from the object's top down, so one it is sunk into is the one below; with no surface below it is an error. Align and distribute need two objects. Objects move rigidly with their children. One undo step. Returns {moved}. |
| `play.from_here` | `position?: [x,y,z] \| origin: [x,y,z], direction: [x,y,z], keep_on_restart?: bool (true)` | Play From Here: start (or restart) play mode with the player standing on `position`, or on the surface the ray hits (as level.placement_point). With `keep_on_restart`, the game restarting its scene (`scene.load(scene.current())`) starts the player there again. The player is the first active entity tagged `player`, else the first with a CharacterController; it is moved before any `on_start` runs, and the edited scene is untouched. Returns {player: int \| null, position: [x,y,z] \| null} (the player's origin in the game). |
| `play.characters` | `(none)` | While playing: every active character (character controller and collider) with what its last move found, what View › Character collision draws: [{id, name, position, collider, moved, grounded, sliding, on_wall, on_ceiling, ground_point, ground_normal, wall_normal}] (`moved` false until it moved as a character). Empty when not playing. |
| `play.collision_shapes` | `(none)` | While playing: every active collider, what Show collision shapes while playing draws (View menu, play toolbar): {shapes: [{id, name, role: "solid"\|"trigger"\|"deadly", collider, mesh}]} in id order (at most 4096); `deadly` when a Kill zone or Hazard script (or a script with `kills` on, a Spinner) is on it or an object it belongs to. Empty when not playing. |
| `entity.piece_look` | `id: int` | The Parts card of an object that draws and collides through its children (a blockout platform's Deck, a coin's Disc): {look: null \| {solid, visible, transparency, color}} read from its first parts (each null when it has no part of that kind); `look` is null when the object draws and collides by itself or has no parts. |
| `entity.set_piece_look` | `ids: [int], solid?: bool, visible?: bool, transparency?: float (0..=1), color?: [r,g,b]` | Set Solid (colliders block; off makes them triggers), Visible, Transparency (above 0 switches the material to blending) and Colour on every part of the objects (on their own components when they have them): what the inspector's Parts card and the Spark properties `solid`, `visible`, `alpha`, `color` on the object do. One undo step. Returns {changed} (parts changed). |
| `entity.duplicate_array` | `ids: [int], count: int (1..=1000), offset: [x,y,z]` | Duplicate the objects `count` times, each copy shifted by `offset` (world space) from the previous one: duplicate with offset (count 1) or an array. One undo step. Returns {ids} grouped by copy. |
| `paint.stroke` | `ids: [int], points: [[x,y,z]], mode?: "vertex" \| "texture" (vertex), texture?: string, brush?: {radius, strength, falloff: "smooth" \| "linear" \| "constant", color: [r,g,b,a], erase_color, channels: [bool; 4], front_only}, erase?: bool, view_dir?: [x,y,z]` | Paint a brush stroke (a dab at each world point) onto objects: their vertex colours (saved with the scene) or a PNG texture their materials use (the file is saved). One undo step; undo restores the file. Returns {changed} (vertices or texels). |
| `paint.fill` | `ids: [int], color: [r,g,b,a], mode?: "vertex" \| "texture", texture?: string, channels?: [bool; 4]` | Fill the objects' vertex colours, or the whole texture, with one colour in the given channels. One undo step. Returns {changed}. |
| `paint.clear` | `ids: [int]` | Remove the vertex colours painted onto the objects. One undo step. Returns {cleared}. |
| `paint.sample` | `id: int, at: [x,y,z], mode?: "vertex" \| "texture", texture?: string` | The colour of the object's surface closest to `at` (vertex colour, or the texel of `texture`): {color: [r,g,b,a]}. |
| `paint.textures` | `id: int` | The paintable PNG textures of an object's materials: [{path, slot}]. |
| `paint.create_texture` | `id: int, slot: "base_color" \| "metallic_roughness" \| "occlusion" \| "shader:<parameter>", size?: int (1024)` | Create a square PNG named after the object in assets/textures/ (white; black for shader masks) and assign it to the object's material (its material asset when it has one). One undo step. Returns {path}. |
| `spline.create` | `name?: string ("Path"), position?: [x,y,z] (origin), points?: [[x,y,z]] (world; default a three-point curve), closed?: bool (false), parent?: int` | Create a path: an entity with a `spline` component (points stored in its local space). One undo step. Returns {id}. |
| `spline.info` | `id: int` | A spline in world space: {points: [[x,y,z]], modes: ["Auto"\|"Linear"\|"Mirrored"\|"Broken"], closed, length, followers: [int]} (followers: entities whose path follower uses it). |
| `spline.sample` | `id: int, distance: float` | The point `distance` metres along the curve (wrapped round a closed one, clamped on an open one) and the direction of travel there: {point, direction}. |
| `spline.add_point` | `id: int, after?: int (the end), position?: [x,y,z] (world; default halfway along the next segment or one step past the end)` | Add a point after point `after`. One undo step. Returns {index}. |
| `spline.move_point` | `id: int, index: int, position: [x,y,z] (world), part?: "point"\|"in"\|"out" ("point")` | Move a point, or one of its handles (a smooth point's handle drag makes them mirrored). One undo step. |
| `spline.remove_point` | `id: int, index: int` | Remove a point. One undo step. |
| `spline.drop_to_ground` | `id: int, height?: float (0)` | Put every point on the surface under it (meshes, else the ground plane y = 0), `height` metres above it. One undo step. Returns {moved}. |
| `path.follow` | `id: int, path: int` | Make `id` follow `path`'s spline: adds a `path_follower` (or points its existing one at `path`). One undo step. |
| `path.new_for` | `id: int` | Create a path starting at `id` (three points ahead of it) and make `id` follow it, as one undo step. Returns {path}. |
| `patrol.add_waypoint` | `id: int, position: [x,y,z], after?: int (the end)` | Add a waypoint to `id`'s `nav_patrol` (adding the patrol and a `nav_agent` when it has none). One undo step. Returns {index}. |
| `patrol.move_waypoint` | `id: int, index: int, position: [x,y,z]` | Move a patrol waypoint. One undo step. |
| `patrol.remove_waypoint` | `id: int, index: int` | Remove a patrol waypoint. One undo step. |
| `play.path_state` | `id: int` | While playing: where a path follower and a patrol on `id` are: {follower: null \| {distance, forward, playing, finished}, patrol: null \| {index, points, playing, finished}} (null before their first step or when not playing). |
| `mesh.create` | `shape: "box" \| "cylinder", size?: [x,y,z] ([1,1,1]), position?: [x,y,z] (bottom centre, [0,0,0]), sides?: int (16), name?: string` | Create a solid greybox object that is an editable mesh from the start (what the scene view's Draw Box and Draw Cylinder make): the grid material, a fixed body and a collider that follows the mesh, standing on `position`, in the active folder. One undo step. Returns {id} and the mesh as mesh.get. |
| `mesh.convert` | `id: int` | Convert a blockout piece or built-in shape (cube, wedge, plane, cylinder, cone, sphere, capsule) into an editable mesh that looks the same: a blockout piece becomes the union of its parts, a shape's scale is baked into the vertices, the material, collider settings and children are kept, and a triangle-mesh collider follows the mesh. One undo step. Returns the mesh as mesh.get. |
| `mesh.get` | `id: int` | The editable mesh of an entity: {vertices: [[x,y,z]], faces: [{vertices: [int], material?, smooth?, uv?}], edges: [[a,b]], closed: bool, slots: [material path \| null]} (slot 0 is the renderer's material). |
| `mesh.op` | `id: int, op: object ({op: "extrude", faces, distance} and the other operations below, by snake_case name)` | Apply any mesh operation given as an object with an `op` field (translate, set_positions, extrude, extrude_edges, inset, bevel, subdivide, subdivide_edges, loop_cut, merge, weld, delete_faces, flip, set_material, set_uv, set_smooth). One undo step. Returns {selection: {vertices, edges, faces}}: what the operation made. |
| `mesh.move` | `id: int, vertices: [int], offset: [x,y,z]` | Move vertices by an offset in the mesh's space. One undo step. Returns {selection}. |
| `mesh.extrude` | `id: int, faces: [int], distance?: float (0.5)` | Extrude faces as one region along their normals (negative pushes in), walling the outline to the rest of the mesh. One undo step. Returns {selection} (the extruded faces). |
| `mesh.extrude_edges` | `id: int, edges: [[a,b]], distance?: float (0.5)` | Extrude open edges (used by one face) outwards in their face's plane. One undo step. Returns {selection} (the new outer edges). |
| `mesh.inset` | `id: int, faces: [int], amount?: float (0.2)` | Inset faces: a smaller copy of each face inside a ring of quads. Fails when the amount is wider than a face. One undo step. Returns {selection} (the ring). |
| `mesh.bevel` | `id: int, edges: [[a,b]], width?: float (0.1)` | Bevel (chamfer) edges between two faces; chains of edges work where three faces meet at each corner. One undo step. Returns {selection} (the bevel faces). |
| `mesh.subdivide` | `id: int, faces?: [int], edges?: [[a,b]]` | Subdivide faces into quads around their centres (neighbours get the edge midpoints), or edges at their middle. One undo step. Returns {selection}. |
| `mesh.loop_cut` | `id: int, edge: [a,b], position?: float (0.5)` | Cut a loop through the ring of quads the edge crosses, at `position` along it. One undo step. Returns {selection} (the new edges). |
| `mesh.merge` | `id: int, vertices: [int]` | Merge vertices into one at their centre (collapsed faces are removed). One undo step. Returns {selection} (the merged vertex). |
| `mesh.weld` | `id: int, vertices?: [int] (all), distance?: float (0.01)` | Weld vertices closer than `distance` to each other into one. One undo step. Returns {selection}. |
| `mesh.delete_faces` | `id: int, faces: [int]` | Delete faces (unused vertices go too). One undo step. |
| `mesh.flip` | `id: int, faces: [int]` | Flip the faces' normals (reverse their winding). One undo step. |
| `mesh.set_face_material` | `id: int, faces: [int], material?: string \| null` | Give faces a material asset (a slot is reused or added in the renderer's material_slots), or the renderer's own material with null. One undo step. Returns {slot}. |
| `mesh.set_face_uv` | `id: int, faces: [int], offset?: [u,v] ([0,0]), scale?: [u,v] ([1,1], tiles per metre), rotation?: float (degrees)` | Set the faces' texture projection: world-metre box projection on the axis plane each face faces most, then scaled, rotated and offset. One undo step. |
| `mesh.boolean` | `target: int, cutter: int, op: "subtract"\|"union"\|"intersect", keep_cutter?: bool (false)` | Boolean between two blockout pieces, built-in shapes or editable meshes (cut a doorway into a deck). The target becomes an editable mesh holding the result (cut faces keep the cutter's materials); the cutter is deleted unless `keep_cutter`. One undo step. Returns the target's mesh as mesh.get. |
| `particles.info` | — | Particle emitters of the active world (edit or play) in entity order: `{preview, playing, gpu, total_particles, emitters: [{id, name, active, playing, stopped, particles, max_particles, gpu}]}` (`preview`: the real-time edit preview runs; `gpu`: GPU particle simulation is allowed (a renderer draws the viewport), and per emitter whether the GPU simulates it, see [vfx.md](vfx.md#gpu-simulation)). |
| `particles.control` | `id: int, action: "play"\|"stop"\|"clear"\|"restart"\|"burst", count?: int (burst size, 10, at most 10000)` | Drive an emitter: in edit mode its live preview, in play mode the running game. `play` does nothing while the emitter plays; `restart` stops, clears and plays. Returns the emitter's `particles.info` entry (plus `emitted` for bursts). |
| `particles.preview` | `enabled?: bool, step?: float (seconds, at most 10)` | Edit-mode preview: turn the real-time preview on or off (off removes previewed particles) and/or advance it by `step` seconds in 1/60 s frames. A step pauses the real-time preview until `enabled: true`, so consecutive steps are reproducible. Returns `{frames}` plus the `particles.info` fields. |
| `particles.modules` | `id: int` | An emitter's [module stack](vfx.md#the-module-stack) in run order: `{id, plain, gpu_unsupported, modules: [{index, id, label, stage, description, enabled, required, stackable, settings}]}`. `plain`: the classic pipeline (every module on, no stackable module, canonical order); `gpu_unsupported`: why the GPU cannot simulate it, or `null`; `stage`: `emitter`, `spawn`, `update`, `events` or `render`; `settings`: a stackable module's own settings (`null` for built-ins, whose settings are `particle_emitter` fields). |
| `particles.module_catalog` | `query?: string, stage?: string, id?: int` | Module kinds that can be added: `{modules: [{id, label, stage, description, stackable, required, settings}]}` (`settings`: the defaults), built-ins first in run order. `query`: words that must all match a name, description or keyword; `id`: leave out built-ins that emitter already has. |
| `particles.add_module` | `id: int, module: string, settings?: object` | Add a module (a catalog `id`) at the end of its stage; a built-in whose settings do nothing gets working ones (e.g. `gravity` -9.81). Built-ins appear once; stackable modules (`add_velocity`, `force`, `attractor`, `vortex`, `turbulence_layer`, `speed_limit`) any number of times, up to 32 modules. One undo step. Returns `particles.modules`. |
| `particles.remove_module` | `id: int, index: int` | Remove the module at `index`; required modules cannot be removed, and a removed built-in's settings are reset so it does nothing. One undo step. Returns `particles.modules`. |
| `particles.move_module` | `id: int, from: int, to: int` | Move a module within its stage (order matters: a speed limit holds back only the forces above it). One undo step. Returns `particles.modules`. |
| `particles.enable_module` | `id: int, index: int, enabled: bool` | Switch a module on or off; an off module keeps its settings (required modules stay on). One undo step. Returns `particles.modules`. |
| `particles.set_module` | `id: int, index: int, settings: object` | Change settings of the stackable module at `index` by key (others unchanged; unknown keys and non-finite numbers are refused). Built-in settings are `particle_emitter` fields (`component.patch`). One undo step. Returns `particles.modules`. |
| `lod.info` | `id: int` | `{id, levels: [{level, mesh, screen_size}] (level 0 is the mesh renderer's mesh), cull_screen_size, cull_distance, hysteresis, fade_time (cross-fade seconds), force_level (authored), preview_level (editor override), camera_distance}`. |
| `lod.preview` | `id: int, level: int\|null` | Draw one level (0 = the mesh renderer's mesh) in the editor's views and screenshots, or `null` for automatic selection. A transient editor override: `force_level` is untouched, nothing is saved or undoable, and opening another scene clears it. Returns `lod.info`. |
| `camera.get` | — | The editor camera: `{focus, yaw_degrees, pitch_degrees, distance, fov_degrees, ortho, ortho_half_height, view ("Top", "Front", ..., "Perspective" or "Orthographic"), position}`. |
| `camera.set` | `focus?: [x,y,z], yaw_degrees?: float, pitch_degrees?: float (-90..=90), distance?: float (0.05..=5000), fov_degrees?: float (20..=120), ortho?: bool` | Move the editor camera (only the given fields change; the distance is also the orthographic zoom). Returns `camera.get`. |
| `camera.view` | `view: "top"\|"bottom"\|"front"\|"back"\|"right"\|"left"\|"perspective", ortho?: bool (true for axis views)` | Look at the focus from an axis side (orthographic unless `ortho: false`), or return to perspective keeping the angle. Returns `camera.get`. |
| `camera.frame` | `ids?: [int]` (default: the selection; with nothing selected, the whole scene) | Frame the objects (the meshes of their whole subtrees, or their origins) like F; with no ids and nothing selected, every active top-level object with visible geometry (like F with nothing selected). A level perspective view tilts down to look at them from above, keeping its heading; other views keep their angle. Fails for an empty scene. Returns `camera.get`. |
| `camera.bookmark_save` | `slot: int (1..=9)` | Save the current editor view (Ctrl+1..9). Saved per project. Returns `{slot, focus, yaw, pitch, distance, ortho}`. |
| `camera.bookmark_restore` | `slot: int (1..=9)` | Move the editor camera to a saved view (1..9). Fails for an empty slot. Returns `camera.get`. |
| `camera.bookmark_clear` | `slot: int (1..=9)` | Forget a saved view. Returns `{cleared}`. |
| `camera.bookmarks` | — | Every slot: `{bookmarks: [null \| {slot, focus, yaw, pitch, distance, ortho}]}` (index 0 is slot 1). |
| `camera.layout` | `layout?: "single"\|"quad"`, `pane?: int` (0..=3) | The scene view's layout: one view, or four panes (0 perspective, 1 Top, 2 Front, 3 Side), each with its own camera (Alt+Q in the scene view). `pane` makes a pane active: the `camera.*` methods, framing and saved views act on its camera, and the single layout shows it. Returns `{layout, active, panes: [camera.get of each pane]}` (`panes` is empty until the quad layout was first opened). |
| `viewport.grid` | `height?: float (±10000)` | Get or set the grid height (also the plane objects are placed on when nothing is under the cursor). Saved per project. Returns `{height}`. |
| `viewport.local_view` | `ids?: [int], leave?: bool` | Local view (Shift+H in the scene view): only the given entities and everything under them are drawn and can be picked or box-selected in the scene view and in `render.screenshot` with camera `"editor"`. View state only: the scene is unchanged, nothing is saved or undone. `ids` isolates them (replacing a local view already on), `leave` ends it and puts the editor camera back; neither: the current state. Playing, opening another scene or deleting everything isolated ends it. Returns `{on, ids, shown}` (the isolated ids and how many entities are drawn). |
| `viewport.show_flags` | `flags?: {game_camera_post?, depth_of_field?, post_processing?, fog?, ambient_occlusion?, reflections?, screen_space_gi?, baked_gi?: bool}, reset?: bool` | Get or change what the scene view (and `render.screenshot` with camera `"editor"`) renders: the primary game camera's exposure and grading (on) and depth of field (off), and switches that take post-processing, fog, ambient occlusion, screen-space reflections, screen-space GI or the baked GI of irradiance volumes out of the edit view only (all on). `reset` goes back to the game's view first. Saved per project. Returns `{flags, differences}` (labels of the switches that differ from the game's view). |
| `selection.box` | `min: [x,y], max: [x,y]` (viewport pixels), `viewport: [w,h], additive?: bool` | Box selection through the editor camera: every visible object whose origin projects into the rectangle, selected as a click would select it given the current selection: a group (model, blockout piece, level folder) only when all its visible parts are inside, else the smallest groups or parts that are; with a group selected the box drills one level into it. Returns `selection.get`. |
| `level.placement_point` | `origin: [x,y,z], direction: [x,y,z], snap?: float, exclude?: [int]` | Where the placement palette puts something along the ray: the nearest visible mesh, else the grid plane, else 10 m along the ray; `snap` rounds to the grid within the surface (the height on a floor is kept). Returns `{entity, point, normal, distance}`. |
| `level.place_prefab` | `path: string, origin: [x,y,z], direction: [x,y,z], snap?: float, yaw_degrees?: float (0), beside?: int, align?: bool (false)` | Instantiate a linked prefab with its lowest point resting on `level.placement_point`, turned `yaw_degrees` about +Y from the prefab's own (world-aligned) orientation, uniquely named (`Crate (2)`); with `align` it tilts with the surface as it stands on level ground (the editor's Align to surface normal). With `beside`, it goes where the Place bar puts pieces while that entity is selected: into it when it is a plain group, else right after it among its siblings; otherwise into the active folder (`entity.active_folder`) or at the end of the root list. One undo step. Returns `{id, point}`. |
| `level.bounds` | `ids?: [int]` (default: the selection) | World bounding box of the objects' visible meshes (objects without meshes count with their origin): `{min, max, size, center}`. |
| `level.measure` | `from: [x,y,z], to: [x,y,z]` | Distance between two points, like the ruler: `{distance, horizontal, delta}`. |
| `render.bake_probes` | — | Recapture every reflection probe of the shown world in the editor's renderers (viewport and screenshots) on their next frame, after the surroundings changed. Probes also capture by themselves when they appear or move. Returns `{probes, generation}` (active probes, bake request count). |
| `render.grading_presets` | — | The built-in color grading presets: `{presets: [{name, grading}]}`. |
| `render.grading` | `id?: int` | A color grading: the scene's, or with `id` that entity's `post_process_volume` grading (else its camera grading). Returns `{grading}`, plus `{overrides}` (the fields the volume blends) for a `post_process_volume`. |
| `render.apply_grading` | `preset?: string, profile?: string, grading?: object, id?: int` | Set a color grading from exactly one of a preset name, a saved `.grading.ron` profile or a grading object (missing fields are neutral) on the scene, or with `id` on that entity's `post_process_volume` (else its camera, turning `override_grading` on). On a volume a preset or profile overrides every field and a grading object overrides exactly the fields it names. One undo step. Returns what `render.grading` returns. |
| `render.save_grading` | `path: string (.grading.ron), id?: int` | Save the scene's (or the entity's) color grading as a profile file, written atomically. Returns `{path}`. |
| `lighting.bake` | `id?: int` | Bake the irradiance volume entity `id`, or every active `irradiance_volume` of the scene (in entity order); replaces a bake in progress. The editor's renderer (viewport, or the headless screenshot renderer) captures a few probes per frame; poll `lighting.bake_status`. Each finished volume is written atomically to its own file next to the scene (`<scene>.<id>.irradiance`; `<scene>.<scenario>.<id>.irradiance` while a lighting scenario is active), which then becomes its `data`: one undo step. Not while playing. Returns `{queued: [ids]}` and the `lighting.bake_status` fields. |
| `lighting.bake_status` | — | `{state: "idle"\|"queued"\|"running"\|"finished"\|"failed"\|"cancelled", entity?, done?, total?` (probe captures, while running)`, fraction?, path?` (finished)`, message?` (failed)`, waiting: [ids]}` (volumes queued after the current one). |
| `lighting.cancel_bake` | — | Cancel the running irradiance bake and the queue (files already written stay). Returns `{cancelled}` and the `lighting.bake_status` fields. |
| `lighting.bake_lightmaps` | — | Bake the scene's lightmaps: every active, visible, rigid mesh whose `mesh_renderer` has `lightmap.enabled` (not skinned or LOD meshes) gets its indirect light (sky, bounced sun/point/spot light, glowing surfaces) path-traced on worker threads with the scene's lightmap settings. The editor's renderer starts it on the next frame; poll `lighting.lightmap_status`. The result is written atomically to the scene's own `<scene>.lightmap` next to it, which becomes `environment.lightmaps.data` (one undo step). Replaces a bake in progress; not while playing (play mode cancels it). Returns `{objects}` and the `lighting.lightmap_status` fields. |
| `lighting.lightmap_status` | — | The lightmap bake status: `{state: "idle"\|"queued"\|"running"\|"finished"\|"failed"\|"cancelled", meshes?, done?, total?` (texel rows, running)`, fraction?, eta_seconds?, path?, pages?, seconds?` (finished)`, message?` (failed)`}`. |
| `lighting.cancel_lightmap_bake` | — | Cancel the queued or running lightmap bake (the scene keeps the lightmaps it had). Returns `{cancelled}` and the `lighting.lightmap_status` fields. |
| `lighting.lightmaps` | — | The scene's lightmaps: `{settings` (`environment.lightmaps`)`, bake_path` (the file the next bake writes)`, lightmapped: [ids]` (entities a bake covers)`, path?, error?` (file missing or damaged)`, pages, page_size, meshes, texels, bytes, stale: [ids]}`; `stale` lists the lightmapped entities the file has no up-to-date lightmap for (moved, mesh changed, newly lightmapped). |
| `lighting.set_lightmap_settings` | `data?: string\|null, texels_per_meter?: number, page_size?: int, samples?: int, bounces?: int, denoise?: bool` | Change the scene's lightmap settings (`environment.lightmaps`): fields given replace the current ones, values are clamped (page size to a power of two), `data` must be a project `.lightmap` file or null (draw without lightmaps). One undo step. Returns `lighting.lightmaps`. |
| `lighting.clear_lightmaps` | — | Stop the scene from loading lightmaps (`environment.lightmaps.data` = null, one undo step; the file stays). Returns `{cleared}` and the `lighting.lightmaps` fields. |
| `lighting.environment` | — | The scene's (or the running game's) volumetric fog, screen-space reflection and screen-space GI settings: `{volumetric_fog, ssr, ssgi}`. |
| `lighting.set_environment` | `volumetric_fog?: object, ssr?: object, ssgi?: object` | Change volumetric fog, screen-space reflections and/or screen-space GI: each object's fields replace the current ones (fields not given are kept), values are clamped to their ranges, unknown fields are errors. One undo step. Returns `lighting.environment`. |
| `lighting.dynamic_gi` | `quality?: "low"\|"medium"\|"high", add_volume?: bool` | Dynamic GI (bounce light from off screen that follows moving lights and objects: irradiance volumes relit on the GPU while the game runs). `quality` applies a preset: the scene's relight budget and every dynamic volume's bounces, capture size and update mode (Low: `OnLightChange`; Medium, High: `Realtime`) (one undo step). `add_volume` adds a dynamic volume fitted to the scene's bounds at that quality (default: the current preset, else medium; one undo step, not while playing). Returns `{quality ("low"\|"medium"\|"high"\|"custom"), settings, volumes: [{id, name}], added}`. Costs: `renderer.md`, "Dynamic GI quality". |
| `lighting.scenarios` | — | The scene's lighting scenarios (named lightings over one layout: environment, lights, baked files; see `renderer.md`, "Lighting scenarios"): `{active, scenarios: [{name, active, lights, volumes: {id: file\|null}, lightmaps}], note}` (`note`: baked lighting the active scenario still shares with another, or null). The running game's while playing. |
| `lighting.scenario_add` | `name: string` | Record the current lighting as scenario `name` (1–48 letters, digits, spaces, `-`, `_`; unique, also as a file name) and make it active: with a scenario active this duplicates it, and later lighting edits belong to the new one. One undo step. Returns `lighting.scenarios`. |
| `lighting.scenario_switch` | `name: string` | Make scenario `name` active: the lighting so far is recorded into the scenario left, then `name`'s environment (anti-aliasing stays shared), lights (components, on/off, directional lights' rotation) and irradiance volume files are applied, and reflection probes recapture. Bakes made next go to files named after it (`<scene>.<scenario>.<id>.irradiance`, `<scene>.<scenario>.lightmap`). One undo step (while playing: the game only). Returns `lighting.scenarios`. |
| `lighting.scenario_rename` | `name: string, new_name: string` | Rename a scenario (files it baked keep their names; the next bake uses the new one). One undo step. Returns `lighting.scenarios`. |
| `lighting.scenario_remove` | `name: string` | Remove a scenario; the active one only when it is the last (the scene keeps its lighting). Baked files stay on disk. One undo step. Returns `lighting.scenarios`. |
| `lighting.new_light_intensity` | `kind?: "directional"\|"point"\|"spot"\|"area", distance?: number` | The intensity the editor gives a new light (Create menu, Add Component) at the scene's exposure: a sun the illuminance the exposure renders like the noon sun at 0 EV, a lamp half of that on what it lights `distance` m away (default: the Create menu's 2 m point, 3 m spot, 2.5 m area light), rounded to a readable value. Returns `{exposure_ev, lights: [{kind, distance, intensity (Ember units), value, unit ("lux" or "lm")}]}` for `kind` or every kind. |
| `effects.presets` | — | The ready-made particle effects of **Create → Effects**: `[{name, emitter}]` (`emitter`: the `particle_emitter` component the preset creates). |
| `effects.create` | `preset?: string, asset?: string, position?: [x,y,z] ([0,0,0]), parent?: int` | Create an entity named after a preset (`Sparkles`, `Sparkle Burst`, `Fire`, `Smoke`, `Dust`, `Magic Swirl`; case and spaces ignored) with its particle emitter at a world position, under `parent` if given. With `asset` (a `*.vfx.ron` shared effect) instead of `preset`, the emitter follows that effect. One undo step. Returns `{id}`. |
| `effects.assets` | — | The project's shared effect assets: `[{path, instances}]` (`instances`: ids of the emitters in the active world following it). |
| `effects.asset` | `path: string` | The `particle_emitter` settings stored in a shared effect asset (`*.vfx.ron`). |
| `effects.save_asset` | `id: int, path?: string` | Save an entity's particle emitter as a new shared effect (default `effects/<entity name>.vfx.ron`, numbered when taken; an explicit path must be free and end in `.vfx.ron`) and make the emitter follow it. One undo step, the file included. Returns `{path}`. |
| `effects.link` | `id: int, path: string` | Make an entity's particle emitter (added when missing) use a shared effect: it takes every setting of the asset and follows its changes. Undoable. |
| `effects.unlink` | `id: int` | Stop an emitter following its shared effect; it keeps its current settings. Undoable. |
| `effects.overrides` | `id: int` | An emitter's link: `{effect (path or null), overrides: [field names]}`. Editing a linked emitter's field makes it an override; setting it back to the asset's value removes it. |
| `effects.apply` | `id: int` | Write a linked emitter's settings (overrides included) to its effect asset and update every other emitter following it (their own overrides stay). One undo step, the file included. Returns `{updated: [ids]}`. |
| `effects.revert` | `id: int, field?: string` | Give a linked emitter the asset's value back for one overridden field, or for every override without `field`. Undoable. |
| `gameplay.presets` | — | The ready-to-play pieces of **Create → Gameplay**: `[{name, label, description, template, script}]` (`template`: the script template it carries; `script`: the file it is written to the first time). |
| `gameplay.create` | `preset: string, position?: [x, y, z] ([0, 0, 0]), parent?: int` | Create a gameplay piece (`spawn_point`, `checkpoint`, `kill_zone`, `jump_pad`, `goal`, `coin`, `moving_platform`, `enemy`, `game_rules`, `title_screen`, `multiplayer`; or its label) standing at a world position, with its physics and its script template attached (written to its script file when that file does not exist yet; when the project has its own, unrelated script at that path — one not starting with the template's first comment line — the template goes to a file named after it instead, `scripts/enemy_chaser.spk`, so a piece never binds a user's script; `game_rules` also makes a `HUD` canvas with `Score Text`, `Timer Text` and `Message Text`, connected to the rules' `score_label`, `timer_label` and `message_label`; `title_screen` is a screen canvas drawn over the HUD with the start menu (Play, Options with a volume slider, Quit) and the Title screen template, its parts and the Game Rules' HUD connected to its fields; `multiplayer` is a screen canvas with the host/join menu, a status line and a Leave button run by the Multiplayer template, and writes the networked character `prefabs/network_player.prefab.ron` with `scripts/network_player.spk` when they do not exist yet; an `enemy` stands at least 8 m from the player). One undo step. Returns `{id, script}` (`script`: the file it uses). |
| `starter.list` | `filter?: string, category?: string` | The built-in **Starter Content** library (CC0 models, materials, sounds and music that work offline): `[{id, name, category (models, materials, sounds, music), description, path (where adding puts it in the project), added}]`. `filter` matches names and descriptions. |
| `starter.add` | `id: string` | Copy a Starter Content item (and the textures a material needs) into the project at `assets/starter/<id>`, keeping files that are already there. Returns `{path, written: [paths]}`. |
| `starter.preview_sound` | `id: string` | Play a Starter Content sound or music loop in the editor without adding it (stop it with `asset.stop_preview`). Returns `{duration}` in seconds. |
| `character.set_model` | `id: int, model: string` | Put a glTF/GLB model on a character (an entity with a character controller, or a moving rigid body tagged `player`, like a rolling ball), in edit mode: the model becomes its visual child standing on the collider's feet (on the bottom of the entity's mesh when it has no collider) and scaled to its height, keeping its proportions on a stretched character; the entity's own mesh is removed, a previous model is replaced, and an animated model gets the Character animation script (`scripts/character_animation.spk`, written if missing) with its idle/walk/run/jump/fall clips picked by name. One undo step. Returns `{model, clips: {idle, walk, run, jump, fall}, scale, script}` (`scale`: the model's uniform world scale). |
| `script.attach` | `id: int, path: string` | Attach the script at `path` to an entity (replacing its first script, see `script.add` for more than one; field overrides are kept when it is the same script). A script made from a template adds the tags the template needs (Player controller and Rolling ball: `player`, which hazards, pickups and the follow camera look for), and a template that moves its entity (Moving platform, Rotator, Door, enemies) gives a physical entity (one with a rigid body or a collider) the Kinematic body it needs. One undo step. Returns `{tags_added, body_type}` (`body_type`: the body type set, e.g. `"kinematic_position"`, or `null`). |
| `script.list` | `id: int` | An entity's scripts in run order: `[{index, path, enabled, fields: {name: value} (overrides), connections: [{signal, target, script, function, args}], problems: [{connection, message}]}]`; `problems` lists connections that cannot work (the scripts changed, the target was deleted). Empty for an entity without scripts. |
| `script.add` | `id: int, path: string` | Add a project script to the end of an entity's list (scripts run in list order; an empty Script component takes it as its first script), with the tags and body its template needs like `script.attach`. At most 32 scripts. One undo step. Returns `{index, tags_added, body_type}`. |
| `script.remove` | `id: int, index: int` | Remove the script at `index` of an entity's list (the Script component goes with its last script). One undo step. |
| `script.move` | `id: int, from: int, to: int` | Move the script at `from` of an entity's list to position `to` (changes the order its hooks run in). One undo step. |
| `script.set_enabled` | `id: int, index: int, enabled: bool` | Switch one script of an entity's list on or off (a disabled script does not run). One undo step. |
| `script.interface` | `path: string` | What other scripts (and Events connections) see of a script: `{variables: [{name, type, writable, exported}], functions: [{name, params: [{name, type}], ret}], signals: [{name, params: [{name, type}]}]}`. Fails when the script does not compile. |
| `signal.functions` | `id: int, index?: int (0), signal: string, target: int` | The `pub fn`s of `target`'s scripts that a signal of the script at `index` of entity `id` can be connected to, as the inspector's picker offers them: `[{script, function, signature, takes_signal_values}]` (`takes_signal_values: false`: the function only takes constant arguments). |
| `signal.connect` | `id: int, index?: int (0), signal: string, target: int, function: string, script?: string, args?: [any]` | Connect a signal of the script at `index` of entity `id` to a `pub fn` of `target` (of its script `script`, or the first that has it): when the script emits the signal, the function runs with the signal's values followed by `args`, or with `args` alone. Checked like the inspector does (the signal exists, the function fits). Saved in the scene; survives prefab instancing and overrides. One undo step. Returns `{connection}` (its position in the script's list). |
| `signal.disconnect` | `id: int, index?: int (0), connection: int` | Remove connection `connection` of the script at `index` of entity `id`. One undo step. |
| `signal.problems` | — | Every Events connection of the active world that cannot work, in entity order: `[{id, name, index, connection, signal, message}]`. The running game warns about each once when its script starts. |
| `signal.list` | — | Every Events connection of the open document (scene, or the prefab being edited) and of every prefab file, as the Connections panel lists them: `[{document, open, emitter, emitter_path, script_index, script, index, signal, target, target_path, target_script, function, args, problem}]`. `target_script` is the target's script declaring the function (null when none does); `problem` says why a connection cannot work (null when it can). |
| `debug.signals` | — | Play mode: the latest signal deliveries (up to 64, oldest first) and the connections made in code: `{recent: [{frame, source, script, signal, target, target_script, function, editor}], code_connections: [{source, signal, target, function}]}`. |
| `physics.static_movers` | — | Entities of the active world whose script moves them (assigns `self.position` / `self.rotation`, calls `self.translate` / `rotate` / `look_at`) while their body is Static (a fixed rigid body, or a collider without one): such objects teleport instead of moving and carry nothing. In id order: `[{id, name, script, body ("fixed" or "none"), message}]`. The inspector shows the same note with a one-click fix; the running game warns once per entity. |
| `physics.make_kinematic` | `id: int` | Give an entity a Kinematic Position body (changing its body type, keeping the other settings, or adding a body to a bare collider): the fix for `physics.static_movers`. One undo step. Returns `{changed}` (`false`: it already was kinematic). |
| `triggers.check` | — | Triggers of the active world that can never fire, in id order: `[{id, name, kind, never_fires, fixable, message}]`. Kinds: `no_size` (scaled flat), `no_layers`, `buried` (deep inside a solid box, ball, capsule or cylinder), `under_feet` (its top within a character controller's skin of the floor it lies on, or sunk into it: a character walking on the floor never touches it; triggers and floors are measured by their real shapes, turned or tilted (boxes, spheres, capsules, cylinders, and mesh colliders: triangle mesh, convex hull or heightfield, triangle by triangle, so any dip under the trigger counts; the floor is every fixed collider under the trigger together, so tiles side by side make one floor and a rug on the floor counts, not the floor under it); `fixable` with `triggers.reach_up`), `no_target` (its script reacts to a tag no entity, prefab or script has). Play mode logs the same list when it starts. |
| `triggers.reach_up` | `id: int, height?: float (0.25)` | Stretch a trigger so it reaches `height` metres above the floor it lies on at its highest (its lower end stays; the mesh is unchanged): a box, turned or tilted any way, along its axis closest to vertical; a capsule or cylinder along its own axis (refused when it leans more than 55° from vertical); a ball becomes an upright capsule of the same radius, so characters walking over it touch it. One undo step. Returns `{changed}` (`false`: it already reached that high). |
| `prefs.get` | `key?: string` | The editor preferences (per user, not per project): `{path, prefs: {ui_scale, camera_speed, …, recent_projects, keymap: {preset, overrides}, external_editor: {enabled, command}}}`, or `{key, value}` for one setting. Errors when the editor has no preferences file (no user configuration folder). |
| `prefs.set` | `values: object` | Change preferences by name (`{"ui_scale": 1.25, "recent_projects": [...]}`, values as `prefs.get` shows them). Every value is checked first (unknown settings and wrong types are errors and change nothing); values are clamped into range. Only the given settings are written into the file as it is on disk, and a running editor window takes them over. Returns `{changed: [keys], adjusted: [keys stored differently from what was given], prefs}`. |
| `prefs.keymap` | — | The effective keyboard shortcuts: `{preset, presets, commands: [{id, label, bindings: ["Ctrl+S", …], overridden}], plugins: [{plugin, function, bindings}], conflicts: [{key, first, second}], warnings: [text]}` (`plugins`: keys given to editor plugins' menu items and commands; warnings: bindings on a fixed key, a plain key on a command that takes it from a running game, such as a letter on Debug Pause, or a plugin action's key that another action shares). |
| `prefs.bind` | `command?: string, plugin?: string, function?: string, keys?: [string], preset?: string` | Remap a command (id from `prefs.keymap`) to `keys` (`"Ctrl+Shift+S"`, `"F6"`; `[]` unbinds; omitted or null restores the preset's keys), or give an editor plugin's menu item or command (`plugin` file and `function`, as `plugins.list` shows them) `keys` (`[]` or null removes them), and/or switch the keymap `preset` (Ember, Unity, Godot, Unreal; each preset keeps its own remaps). Clipboard chords (Ctrl+C/X/V) and fixed keys are refused. Returns `prefs.keymap`. |
| `prefs.external_editors` | — | Code editors for opening scripts externally: `{current: {enabled, command}, detected: [{name, command, program}]` (installed editors found on `PATH`; terminal editors such as Neovim inside the first terminal emulator found)`, presets: [{name, command}]}`. Choose one with `prefs.set {"external_editor": {"enabled": true, "command": …}}`. |
| `plugin.list` | — | Editor plugins of the project (`.spk` files in `editor/` and `addons/<name>/`): [{path, name, status: {state: loaded\|disabled\|error\|stopped, message?}, actions: [{label, function, menu}], tool, inspector, gizmos}]. |
| `plugin.run` | `path: string, function?: string` | Run a plugin function without parameters (a menu item, command, or the tool's `run`, the default) in edit mode. Its scene changes are one undo step; an error undoes them, stops the plugin and is returned. Returns {path, function}. |
| `plugin.reload` | `path?: string` | Reload one plugin from disk (also restarts one stopped by an error), or, without `path`, every plugin whose file or imports changed, and new or deleted ones. Returns plugin.list. |
| `plugin.set_enabled` | `path: string, enabled: bool` | Enable or disable a plugin (saved per project in .ember/plugins.json; disabling runs its on_unload). Returns plugin.list. |
| `plugin.inspector` | `id: int, events?: [{plugin, key, value?}]` | Run the plugins' on_inspector for an entity and return the sections they draw: [{plugin, title, widgets: [{kind: label\|button\|checkbox\|float\|int\|text\|separator, key, label, value}]}]. `events` are what the user did since the last call (a button's key without value is a click; fields give their new value); a call with events may change the scene, as one undo step, and the sections returned are drawn after it. |
| `plugin.dialogs` | — | Dialogs plugins opened (editor.message, editor.confirm) that wait for an answer: [{id, plugin, title, text, on_ok}]. |
| `plugin.answer` | `id: int, ok: bool` | Close a plugin dialog; `ok` on a confirmation runs its function (one undo step). |
