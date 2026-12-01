# Spark engine API reference

This is the API Ember exposes to Spark scripts (`.spk`). The language itself
(syntax, types, builtins such as `math`, `vec3`, `quat`, arrays and strings)
is specified in [spark/spec.md](spark/spec.md).

All calls are statically type-checked at compile time. Runtime failures
(for example using a destroyed entity or an unknown key name) stop the
current hook with an error in the log that names the script, line and
column; the game keeps running.

## Lifecycle hooks

Define any of these functions in a script; the engine calls them for each
entity the script is attached to (in ascending entity-id order).

| Hook | When |
|------|------|
| `fn on_start()` | Once, before the entity's first update (also for entities spawned at runtime). |
| `fn on_update(dt: float)` | Every rendered frame. `dt` is the scaled frame time in seconds. |
| `fn on_fixed_update(dt: float)` | Every fixed physics step (default 60 Hz). Apply forces here. |
| `fn on_collision(other: entity)` | A collider of this entity started touching `other` (also sensors). |
| `fn on_collision_end(other: entity)` | Contact with `other` ended. |
| `fn on_destroy()` | Before the entity is destroyed (or the script is removed). |

Script globals are per entity: each entity running the script has its own
copy. `export var` globals appear in the editor inspector and can be
overridden per entity in the scene file.

```spark
export var speed: float = 5.0   // editable per entity
var timer = 0.0                 // private per-entity state

fn on_update(dt: float) {
    timer += dt
    self.position += self.forward * speed * dt
}
```

`self` is the entity the script runs on.

Entities that are not active in the hierarchy (see `active` below) get no
hooks: their script is not instantiated and `on_start` does not run until
the entity is first active; a running script pauses (keeping its
variables) while the entity is inactive and resumes where it stopped.
`on_destroy` still runs when an inactive entity is destroyed.

Module names (`input`, `time`, `save`, `display`, ...) cannot be used as
variable names.

## Entities

`entity` values are handles. `world.find` returns an invalid entity when
nothing matches; check with `e.valid()`.

### Properties (read/write unless noted)

| Property | Type | Notes |
|----------|------|-------|
| `name` | `str` | |
| `position` | `vec3` | Local position (world position for root entities). `self.position.y += 1.0` works. |
| `rotation` | `quat` | Local rotation. |
| `scale` | `vec3` | Local scale. |
| `world_position` | `vec3` | Read-only. Computed from the current hierarchy (cheap: O(depth)). |
| `forward`, `right`, `up` | `vec3` | Read-only world-space axes (-Z, +X, +Y). |
| `parent` | `entity` | Assigning keeps the world transform; assign an invalid entity to unparent. |
| `velocity` | `vec3` | Linear velocity of the rigid body (m/s). |
| `angular_velocity` | `vec3` | Angular velocity (rad/s). |
| `mass` | `float` | Read-only body mass (0 without a body). |
| `color` | `vec3` | Base color of the mesh material (linear RGB). |
| `alpha` | `float` | Base color alpha. Only has an effect when the material is transparent (`blend`) or alpha-tested (`mask`); setting it never changes the mode. |
| `transparent` | `bool` | Alpha blending on/off (`alpha_mode` `"blend"` / `"opaque"`). Transparent surfaces are sorted back to front, lit normally, cast no shadow and still bloom when emissive — use it for smoke, ghosts, glass and fading particles. |
| `alpha_mode` | `str` | `"opaque"`, `"mask"` (alpha test with cutoff 0.5, casts cut-out shadows) or `"blend"`. Unknown names are an error. |
| `metallic`, `roughness` | `float` | PBR parameters in [0, 1]. |
| `emissive` | `vec3` | Emissive color (HDR, values > 1 bloom). |
| `visible` | `bool` | Mesh visibility. |
| `light_color` | `vec3` | Point or directional light color. |
| `light_intensity` | `float` | Point or directional light intensity. |
| `fov` | `float` | Vertical field of view of the entity's camera in degrees, clamped to 1..170 (e.g. widen it with speed). Errors if the entity has no camera. |
| `cast_shadows` | `bool` | Whether the mesh casts shadows (turn it off for flat ground pieces built at run time). |
| `light_range` | `float` | Point light range (distance at which it fades to zero). |
| `active` | `bool` | The entity's own activation flag (the `inactive` component). `false` switches the entity *and its whole subtree* off: not drawn, no physics body or collider (no contacts, no ray hits), no script hooks. Setting it back to `true` resumes everything: bodies are rebuilt at the current transform with the stored `velocity`, scripts continue without a second `on_start`. Sounds already playing are not stopped. Inactive entities can still be found with `world.find`. |
| `active_in_hierarchy` | `bool` | Read-only: the entity and all its ancestors are active. |

### Methods

| Method | Returns | Description |
|--------|---------|-------------|
| `valid()` | `bool` | Exists and is not scheduled for destruction. |
| `id()` | `int` | Numeric id. |
| `look_at(target: vec3)` | | Rotate so `forward` points at `target`. |
| `translate(offset: vec3)` | | Move by an offset. |
| `rotate(q: quat)` | | Apply a rotation. |
| `children()` | `[entity]` | Direct children. |
| `has_tag(tag: str)` / `add_tag(tag)` / `remove_tag(tag)` | | Tags. |
| `apply_force(f: vec3)` | | Continuous force for the next physics step. |
| `apply_impulse(i: vec3)` | | Instant velocity change × mass. |
| `apply_torque(t: vec3)` / `apply_torque_impulse(t: vec3)` | | Rotational equivalents. |
| `set_mesh(shape: str)` | | Primitive mesh: `cube`, `sphere`, `plane`, `cylinder`, `capsule`, `cone`. |
| `add_rigid_body(kind: str)` | | `dynamic`, `fixed`, `kinematic`, `kinematic_velocity`. |
| `add_box_collider(half_extents: vec3)` | | |
| `add_sphere_collider(radius: float)` | | |
| `add_capsule_collider(half_height: float, radius: float)` | | |
| `set_sensor(sensor: bool)` | | Sensors report collisions without blocking. |
| `add_script(path: str)` | | Attach another script (starts at the end of the frame). |
| `has_component(name: str)` | `bool` | Component names as in scene files (`rigid_body`, `mesh_renderer`, ...). |
| `remove_component(name: str)` | | |
| `get_float(field)` / `set_float(field, v)` | | Read/write another entity's script `export` field. Also `get_int`, `get_bool`, `get_str`, `get_vec2`, `get_vec3`, `get_quat`, `get_entity` and matching setters. |
| `play_sound()` / `stop_sound()` / `is_playing_sound()` | | Play the entity's `audio_source`. |
| `apply_force_at_point(force: vec3, point: vec3)` | | Force at a world point (adds torque), e.g. wheel suspension. |
| `apply_impulse_at_point(impulse: vec3, point: vec3)` | | Instant version. |
| `velocity_at_point(point: vec3)` | `vec3` | Velocity of the body at a world point. |

## `world`

| Function | Returns | Description |
|----------|---------|-------------|
| `world.spawn(name: str)` | `entity` | Empty entity with a transform. |
| `world.spawn_primitive(shape: str, position: vec3)` | `entity` | Entity with a primitive mesh. |
| `world.instantiate(prefab: str, position: vec3)` | `entity` | Instantiate a prefab asset (e.g. `"prefabs/crate.prefab.ron"`). |
| `world.spawn_model(path: str, position: vec3)` | `entity` | Spawn a glTF/GLB model as an entity hierarchy (one entity per node). |
| `world.destroy(e: entity)` | | Destroy at the end of the frame (`on_destroy` runs; children too). `e.valid()` is false immediately. |
| `world.find(name: str)` | `entity` | First entity with that name (invalid if none). |
| `world.find_all(tag: str)` | `[entity]` | All entities with a tag. |
| `world.count()` | `int` | Number of live entities. |

## `input`

Key names: `A`–`Z`, `0`–`9`, `F1`–`F12`, `Space`, `Enter`, `Escape`, `Tab`,
`Backspace`, `Delete`, `Insert`, `Home`, `End`, `PageUp`, `PageDown`, `Up`,
`Down`, `Left`, `Right`, `Shift`, `Control`, `Alt`, `Super`, `Minus`,
`Equals`, `Comma`, `Period`, `Slash`, `Backslash`, `Semicolon`, `Quote`,
`LeftBracket`, `RightBracket`, `Grave` (case-insensitive).

| Function | Returns |
|----------|---------|
| `input.key_down(key: str)` | `bool` — held |
| `input.key_pressed(key: str)` | `bool` — went down this frame |
| `input.key_released(key: str)` | `bool` — went up this frame |
| `input.axis(negative: str, positive: str)` | `float` — -1, 0 or 1 |
| `input.mouse_down(button: int)` / `mouse_pressed` / `mouse_released` | `bool` — 0 left, 1 right, 2 middle, 3 back, 4 forward |
| `input.mouse_position()` | `vec2` — pixels from the top-left |
| `input.mouse_delta()` | `vec2` — movement this frame |
| `input.scroll()` | `vec2` — wheel movement this frame |
| `input.lock_cursor(locked: bool)` | Hide and lock the cursor for mouse-look (`mouse_delta` keeps reporting motion). |
| `input.cursor_locked()` | `bool` |
| `input.text()` | `str` — characters typed this frame (keyboard layout and IME applied; control keys excluded). |
| `input.edit_text(current: str, max_chars: int)` | `str` — `current` with this frame's typing applied (Backspace deletes), at most `max_chars` characters (0-4096). One line makes a name-entry field: `name = input.edit_text(name, 16)`. |

**Edges in fixed steps.** `*_pressed` and `*_released` (keys, mouse
buttons, gamepad buttons, actions) are tracked separately for rendered
frames and for fixed steps: in `on_update` they report what happened since
the previous frame, in `on_fixed_update` (and collision hooks) what happened
since the previous fixed step. Every press is therefore seen by exactly one
`on_update` *and* exactly one `on_fixed_update`, even when a frame runs no
fixed step (fast displays) or several (slow ones), and even for a tap shorter
than one step. While gameplay time is stopped (`time.set_scale(0.0)`), edges
are only delivered to `on_update`: presses made in a pause menu do not reach
gameplay when it resumes. `mouse_delta`, `scroll` and `text` are per frame.

```spark
fn on_fixed_update(dt: float) {
    // Safe here: one jump per press, whatever the frame rate.
    if input.action_pressed("jump") and self.velocity.y <= 0.0 {
        self.apply_impulse(vec3(0, 5, 0))
    }
}
```

## Input actions

Actions name what the player wants to do ("jump", "move") instead of which
key does it. They are defined in the project's `input.ron` (path set by
`simulation.input_actions` in `ember.project.ron`); a malformed file stops
the game from starting with the file, line and column of the problem. Every
binding of an action is live at once, so keyboard, mouse and every connected
gamepad all work without a settings menu.

```ron
(
    version: 1,
    actions: {
        "jump": (bindings: [Key(Space), Button(South)]),
        "fire": (bindings: [Mouse(Left), Axis(axis: RightTrigger, half: Positive, deadzone: 0.1)], threshold: 0.5),
        "steer": (kind: Axis, bindings: [KeyAxis(negative: A, positive: D), Axis(axis: LeftX, deadzone: 0.2)]),
        "move": (kind: Vector, bindings: [Keys(up: W, down: S, left: A, right: D), Stick(stick: Left, deadzone: 0.15, mode: Radial)]),
    },
)
```

| Binding | Meaning |
|---------|---------|
| `Key(Space)` | A key (names as in [`input`](#input), e.g. `W`, `Digit1`, `LeftBracket`). |
| `Mouse(Left)` | `Left`, `Right`, `Middle`, `Back`, `Forward`. |
| `Button(South)` | A gamepad button on any pad (see [`gamepad`](#gamepad)). |
| `Axis(axis: LeftX, half: Full, deadzone: 0.15)` | A gamepad axis on any pad; `half: Positive`/`Negative` reads one direction as 0..1. |
| `KeyAxis(negative: A, positive: D)` | Two keys as a -1..1 axis. |
| `Keys(up: W, down: S, left: A, right: D)` | Four keys as a 2D vector (diagonals normalized). |
| `Stick(stick: Left, deadzone: 0.15, mode: Radial)` | `Left`, `Right` or `DPad`; `mode: Axial` snaps small diagonals to the axes. |

Kinds: `Button` (default; value 0..1, the strongest binding), `Axis`
(-1..1, the binding with the largest magnitude) and `Vector` (2D bindings
summed, length clamped to 1). An action is *down* while its value's
magnitude is at least `threshold` (default 0.5); *pressed*/*released* are
crossings of that threshold, so an analog trigger presses exactly once when
pulled past half-way. Deadzones ignore small deflections and rescale the
rest to start at 0; a radial deadzone works on the stick vector's length
and keeps its direction.

| Function | Returns |
|----------|---------|
| `input.action_down(name: str)` / `action_pressed` / `action_released` | `bool` |
| `input.action_value(name: str)` | `float` — Button 0..1, Axis -1..1, Vector length |
| `input.action_vector(name: str)` | `vec2` — Vector actions (+Y up); other kinds `(value, 0)` |
| `input.has_action(name: str)` | `bool` |
| `input.action_bindings(name: str)` | `[str]` — bindings in text form |
| `input.add_binding(name: str, binding: str)` | Add a binding at run time (duplicates are ignored). |
| `input.remove_binding(name: str, index: int)` | Remove the binding at `index`. |
| `input.clear_bindings(name: str)` | Remove all bindings of an action. |
| `input.reset_bindings()` | Restore every action from `input.ron`. |
| `input.pressed_binding()` | `str` — the key, mouse button or gamepad button pressed this frame (`""` if none), for "press a key" rebinding screens. |

Binding text form: `key:Space`, `mouse:Left` (or `mouse:0`),
`button:South`, `axis:LeftX`, `axis:RightTrigger+` / `axis:LeftY-` (one
half), `axis:LeftX@0.2` (deadzone), `keyaxis:A,D`, `keys:W,S,A,D` (up, down,
left, right), `stick:Left`, `stick:Right@0.2`, `stick:Left@0.1:axial`,
`stick:DPad`. Unknown action names and malformed bindings are script errors.

```spark
// A rebinding screen: wait for a key or button, then make it the only jump binding.
var waiting = true
fn on_update(dt: float) {
    let pressed = input.pressed_binding()
    if waiting and pressed != "" {
        input.clear_bindings("jump")
        input.add_binding("jump", pressed)
        prefs.set_str("bind.jump", pressed)
        prefs.save()
        waiting = false
    }
}
```

## `gamepad`

Up to 8 gamepads, hot-pluggable. A pad keeps its id (0-7) while connected;
a newly connected pad takes the lowest free id. Button names (Xbox and
PlayStation aliases in parentheses): `South` (`A`, `Cross`), `East` (`B`,
`Circle`), `West` (`X`, `Square`), `North` (`Y`, `Triangle`), `LeftBumper`
(`LB`), `RightBumper` (`RB`), `LeftTrigger` (`LT`), `RightTrigger` (`RT`),
`Select` (`Back`), `Start` (`Menu`), `Guide`, `LeftStick` (`L3`),
`RightStick` (`R3`), `DPadUp`, `DPadDown`, `DPadLeft`, `DPadRight`. Axes:
`LeftX`, `LeftY`, `RightX`, `RightY` (-1..1, +Y is **up**) and
`LeftTrigger`, `RightTrigger` (0..1). Unplugging a pad while a button is
held reports a release; when the window loses focus every button is
released and the sticks return to rest.

| Function | Returns |
|----------|---------|
| `gamepad.connected()` | `[int]` — ids of connected pads |
| `gamepad.is_connected(pad: int)` / `just_connected` / `just_disconnected` | `bool` |
| `gamepad.name(pad: int)` | `str` — device name (`""` if not connected) |
| `gamepad.button_down(pad: int, button: str)` / `button_pressed` / `button_released` | `bool` |
| `gamepad.any_pressed(button: str)` | `bool` — pressed on any pad ("press Start to join") |
| `gamepad.axis(pad: int, axis: str)` | `float` — raw value, no deadzone |
| `gamepad.stick(pad: int, stick: str, deadzone: float)` | `vec2` — `"left"` or `"right"` stick with a radial deadzone (0-0.95) |
| `gamepad.rumble(pad: int, strength: float, seconds: float)` | Vibrate (strength 0..1, at most 10 s; 0 stops). Silently ignored for pads without force feedback. |

Pad ids outside 0-7 and unknown button/axis names are script errors;
querying a slot without a pad returns `false` / `0`.

## `time`

`time.delta()`, `time.elapsed()`, `time.frame() -> int`,
`time.fixed_delta()`, `time.scale()`, `time.set_scale(s: float)` (0 pauses
gameplay time).

`time.unscaled_delta()` and `time.unscaled_elapsed()` are real seconds that
ignore the time scale (with the same clamping of long hitches as `delta`):
use them for pause menus, UI animations and anything that must keep moving
while the game is paused.

```spark
var paused = false
fn on_update(dt: float) {
    if input.key_pressed("Escape") {
        paused = not paused
        if paused { time.set_scale(0.0) } else { time.set_scale(1.0) }
    }
    if paused {
        let pulse = 0.5 + 0.5 * math.sin(time.unscaled_elapsed() * 4.0)
        ui.text_alpha("PAUSED", ui.screen_size() * 0.5, 48.0, vec3(1, 1, 1), pulse)
    }
}
```

`time.fixed_alpha() -> float` is the fraction (0..1) of a fixed step that
has passed since the last physics step. Rendered frames usually fall between
steps, so a camera attached to a physics body judders on displays faster
than the physics rate; offset it by `velocity * time.fixed_alpha() *
time.fixed_delta()` to extrapolate to the rendered moment.

## `physics`

| Function | Returns | Description |
|----------|---------|-------------|
| `physics.raycast(origin: vec3, dir: vec3, max_dist: float)` | `bool` | Closest hit (sensors ignored). Details via `hit_*`. |
| `physics.raycast_from(ignore: entity, origin, dir, max_dist)` | `bool` | Same, ignoring one entity's body/collider. |
| `physics.hit_entity()` | `entity` | Body entity of the last hit. |
| `physics.hit_point()` / `hit_normal()` | `vec3` | |
| `physics.hit_distance()` | `float` | -1 when the last ray missed. |
| `physics.overlap_sphere(center: vec3, radius: float)` | `[entity]` | Colliders overlapping a sphere. |
| `physics.gravity()` / `physics.set_gravity(g: vec3)` | | |
| `physics.substeps()` | `int` | Solver substeps per physics step (project setting `simulation.physics_substeps`, default 4). A constant force `f` on mass `m` moves a body by `v*dt + (f/m)*dt*dt*(n+1)/(2n)` per step, so trajectory previews can integrate exactly like the engine. With 1 substep the step is symplectic Euler, which keeps orbits under script gravity from gaining energy. |

## `audio`

Paths are project asset paths (wav, ogg, mp3, flac). Voices are `int` ids.

`audio.play(path) -> int`, `audio.play_at(path, position: vec3) -> int`
(spatial), `audio.play_looped(path, volume: float) -> int`,
`audio.stop(voice)`, `audio.is_playing(voice) -> bool`,
`audio.set_volume(voice, volume)`, `audio.set_master_volume(volume)`.

Continuous sounds that follow gameplay (engine loops, tire screech):

| Function | Description |
|----------|-------------|
| `audio.play_looped_at(path, position: vec3, volume: float) -> int` | Spatial looping voice. |
| `audio.set_pitch(voice, pitch: float)` | Playback rate while playing (1 = original; clamped to 0.05..8, must be > 0), e.g. engine RPM. |
| `audio.set_position(voice, position: vec3)` | Move a spatial voice (call every frame to follow a vehicle). |

```spark
var engine = -1
fn on_start() { engine = audio.play_looped_at("assets/audio/engine.wav", self.position, 0.8) }
fn on_update(dt: float) {
    audio.set_pitch(engine, 0.7 + self.velocity.length() / 40.0)
    audio.set_position(engine, self.position)
}
```
At most 256 voices are audible at once. Sounds started beyond that play
silently (they still get a voice id and report `is_playing` for their
duration), so a busy scene never turns a sound into a script error.

## `ui` (HUD)

Drawn over the game view every frame (commands are cleared at the start of
each frame, so draw from `on_update`). Positions are pixels from the top-left
of the view; colors are display RGB in 0..1.

HUD pixels are *logical* pixels: on a HiDPI display (scale factor 2) the
player maps one HUD pixel to two physical pixels, so text and bars keep
their size instead of shrinking. `ui.screen_size()` and
`input.mouse_position()` use the same logical units, so layouts written
against them work at every scale.

| Function | Description |
|----------|-------------|
| `ui.screen_size() -> vec2` | Size of the game view in (logical) pixels. |
| `ui.scale_factor() -> float` | Physical pixels per HUD pixel (1 on standard displays, 2 on typical HiDPI ones). |
| `ui.text(text: str, pos: vec2, size: float, color: vec3)` | Text with its top-left at `pos`; `size` is the font height in pixels. |
| `ui.text_centered(...)` / `ui.text_right(...)` | Same, anchored at the top-centre / top-right. |
| `ui.text_alpha(text: str, pos: vec2, size: float, color: vec3, alpha: float)` | Like `ui.text` with opacity (`alpha` clamped to 0..1) — fading messages and damage numbers. |
| `ui.rect(pos: vec2, size: vec2, color: vec3, alpha: float)` | Filled rectangle. |
| `ui.line(a: vec2, b: vec2, width: float, color: vec3)` | Line segment. |
| `ui.circle(center: vec2, radius: float, color: vec3, alpha: float)` | Filled circle. |
| `ui.ring(center: vec2, radius: float, width: float, color: vec3)` | Circle outline. |

## `camera`

The active game camera (the primary `camera` component).

| Function | Returns | Description |
|----------|---------|-------------|
| `camera.position()` | `vec3` | World position. |
| `camera.forward()` | `vec3` | View direction. |
| `camera.screen_ray(pixel: vec2)` | `vec3` | Direction of the ray through a view pixel (it starts at `camera.position()`); use with `physics.raycast` for mouse picking. |
| `camera.world_to_screen(p: vec3)` | `vec2` | Pixel position of a world point (`(-1, -1)` if behind the camera). |
| `camera.is_visible(p: vec3)` | `bool` | Point is in front of the camera and inside the view. |

## `env` (scene environment)

Read and change the running scene's lighting environment, e.g. for a
day/night cycle. Changes affect the running game only (play mode edits are
discarded when play stops); they are applied every rendered frame without
any reload cost.

| Function | Returns | Description |
|----------|---------|-------------|
| `env.clear_color()` / `env.set_clear_color(c: vec3)` | `vec3` | Background color (linear RGB) used when the skybox is hidden. |
| `env.ibl_intensity()` / `env.set_ibl_intensity(v: float)` | `float` | Scale of image-based (ambient) lighting. |
| `env.exposure()` / `env.set_exposure(v: float)` | `float` | Exposure before tonemapping. |
| `env.bloom_intensity()` / `env.set_bloom_intensity(v: float)` | `float` | Bloom strength. |

Values must be finite; negative values are clamped to 0.

## `save` and `prefs`

Persistent data. `save.*` edits a working *save game* that is written to a
named slot with `save.commit(slot)` and replaced by `save.load(slot)`;
`prefs.*` edits the player's *preferences* (one set shared by all slots),
written with `prefs.save()` (the player also saves changed preferences when
the game exits). Exported games store both in the per-user data directory
(`%APPDATA%\Ember\<game>`, `~/Library/Application Support/Ember/<game>`,
`~/.local/share/ember/<game>`; the folder name comes from the manifest's
`identifier`, or its `name`); writes are atomic, so a crash mid-save keeps
the previous save. In the editor, play mode uses an in-memory store unless
configured otherwise (see `save.mode` in [rpc.md](rpc.md)).

Both modules have the same typed key/value functions for `int`, `float`,
`bool`, `str`, `vec2` and `vec3`:

| Function | Description |
|----------|-------------|
| `save.set_int(key: str, value: int)` (`set_float`, `set_bool`, `set_str`, `set_vec2`, `set_vec3`) | Store a value. Floats must be finite; strings at most 64 KiB; at most 4096 keys. |
| `save.get_int(key: str, default: int) -> int` (`get_float`, ...) | The value, or `default` if the key is missing. Reading a key as the wrong type is an error. |
| `save.has(key: str) -> bool` / `save.type_of(key: str) -> str` | Presence / stored type name (`""` if missing). |
| `save.remove(key: str) -> bool` / `save.keys() -> [str]` / `save.clear()` | |
| `save.commit(slot: str) -> bool` | Write the working save to a slot. |
| `save.load(slot: str) -> bool` | Replace the working save with a slot; `false` if it does not exist or is damaged. |
| `save.exists(slot: str) -> bool` / `save.delete(slot: str) -> bool` / `save.list() -> [str]` | Slot management. |
| `prefs.set_*` / `prefs.get_*` / `prefs.has` / `prefs.type_of` / `prefs.remove` / `prefs.keys` / `prefs.clear` | Same as above, on the preferences. |
| `prefs.save() -> bool` / `prefs.reload() -> bool` | Write the preferences / discard unsaved changes. |

Slot names are 1-64 characters of ASCII letters, digits, `_` and `-` (not a
Windows device name such as `CON`); anything else — `../x`, spaces, dots —
is a script error, as are invalid keys and values. Problems with the
player's disk or files (I/O errors, a truncated or corrupt slot) are not:
the call returns `false` and the reason is logged, so the game can offer a
new game instead.

```spark
fn on_start() {
    if save.load("slot1") {
        self.position = save.get_vec3("checkpoint", self.position)
    }
    audio.set_master_volume(prefs.get_float("volume", 1.0))
}

fn on_collision(other: entity) {
    if other.has_tag("checkpoint") {
        save.set_vec3("checkpoint", other.world_position)
        save.set_int("coins", save.get_int("coins", 0) + 1)
        if not save.commit("slot1") {
            debug.warn("could not save the game")
        }
    }
}
```

## `display`

Window settings for settings menus. Requests are validated immediately and
applied by the player after the frame; headless and in the editor they are
only recorded, so menus are testable. Persist the player's choice in
`prefs` and re-apply it in `on_start`.

| Function | Returns | Description |
|----------|---------|-------------|
| `display.fullscreen()` / `display.set_fullscreen(mode: str)` | `str` | `"windowed"`, `"borderless"` (desktop resolution) or `"exclusive"` (the video mode matching `display.size()`; falls back to borderless when the monitor has no such mode). |
| `display.size()` / `display.set_size(width: int, height: int)` | `vec2` | Window size (or exclusive video mode) in physical pixels, 320-16384 per side. |
| `display.vsync()` / `display.set_vsync(on: bool)` | `bool` | Synchronize presentation with the display. |
| `display.cursor_visible()` / `display.set_cursor_visible(visible: bool)` | `bool` | Show or hide the OS cursor (a locked cursor is always hidden). |
| `display.resolutions()` | `[vec2]` | Resolutions of the current monitor, largest first (empty without a window). |

```spark
fn on_start() {
    display.set_fullscreen(prefs.get_str("display.mode", "windowed"))
    let r = display.resolutions()
    if r.len() > 0 and prefs.get_str("display.mode", "") == "exclusive" {
        display.set_size(int(r[0].x), int(r[0].y))
    }
}
```

## `scene`, `game`, `debug`

* `scene.load(path: str)` — switch scenes at the end of the frame.
* `game.quit()` — request exit (the player closes; the editor stops play).
* `debug.line(a: vec3, b: vec3, color: vec3)` — draw a line this frame.
* `debug.warn(message: str)` — log a warning. (`print(...)` logs info.)
