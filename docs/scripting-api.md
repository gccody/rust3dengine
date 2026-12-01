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
| `fn on_message(msg: T)` / `fn on_message(msg: T, from: entity)` | A message of type `T` arrived (see [Messages](#messages-between-entities)). |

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

## Sharing code: imports

A script can import another script's functions, constants, structs and
enums (see the [language reference](spark/spec.md#58-modules-and-imports)).
Import paths are project asset paths of `.spk` files (`..` and absolute
paths are rejected):

```text
// scripts/lib/combat.spk — a module: functions, constants and types only
enum Hit { Damage(int), Heal(int) }
struct Health { hp: int = 100 }
const MAX_HP = 100

// scripts/enemy.spk
import "scripts/lib/combat.spk"           // used as `combat.*`
var health = combat.Health { }
fn on_message(hit: combat.Hit) {
    match hit {
        Damage(n) => health.hp -= n
        Heal(n) => health.hp = math.min(health.hp + n, combat.MAX_HP)
    }
}
```

Modules are compiled into every script that imports them. Saving an
imported file in the editor (or changing it on disk while playing)
recompiles every script that imports it; running instances keep their state,
and struct values whose layout changed keep the fields that still exist
(new fields take their defaults; the log lists what changed).

## Messages between entities

Scripts talk to each other with typed messages instead of reading and
writing each other's fields:

| Call | Description |
|------|-------------|
| `target.send(value)` | Queue `value` for `target`'s `on_message`. Any value type except `unit`. |
| `broadcast(value)` | Queue `value` for every script whose `on_message` accepts its type. |

```spark
enum Alarm { Raised(vec3), Cleared }

fn on_collision(other: entity) {
    if other.has_tag("player") { broadcast(Alarm.Raised(self.position)) }
}

fn on_message(msg: Alarm, from: entity) {
    match msg {
        Raised(where) => self.look_at(where)
        Cleared => { }
    }
}
```

* A script declares the type it receives with its `on_message` parameter
  (one type per script; use an enum, shared through an imported module, for
  several kinds of messages). A message is delivered only to handlers of
  exactly its type; unicast messages that no handler accepts are dropped
  with a warning in the log.
* **When:** messages are delivered once per frame, after every `on_update`
  and the end-of-frame lifecycle pass (entities spawned this frame have run
  `on_start`; entities destroyed this frame are gone), in the order they
  were sent. Broadcasts reach scripts in ascending entity order. Messages
  sent by `on_message` handlers are delivered in the same frame.
* Messages to destroyed entities are dropped silently. The value is copied
  when it is sent, so later changes by the sender are not seen.
* **Budgets:** every `on_message` call has the normal per-hook instruction
  budget; a script can send at most 1024 messages per hook call, and a frame
  processes at most 4096 messages and 16384 deliveries (the rest are dropped
  with a warning, so message loops cannot hang the game); at most 65536
  messages wait for delivery at a time.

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

## `time`

`time.delta()`, `time.elapsed()`, `time.frame() -> int`,
`time.fixed_delta()`, `time.scale()`, `time.set_scale(s: float)` (0 pauses
gameplay time).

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

| Function | Description |
|----------|-------------|
| `ui.screen_size() -> vec2` | Size of the game view in pixels. |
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

## `scene`, `game`, `debug`

* `scene.load(path: str)` — switch scenes at the end of the frame.
* `game.quit()` — request exit (the player closes; the editor stops play).
* `debug.line(a: vec3, b: vec3, color: vec3)` — draw a line this frame.
* `debug.warn(message: str)` — log a warning. (`print(...)` logs info.)
