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
| `play_sound()` | `int` | Play the entity's `audio_source` and return its voice. Restarts the source's clip if the entity is already playing it (calling it every frame never stacks voices). |
| `stop_sound()` / `is_playing_sound()` | / `bool` | Stop every sound the entity started, or check whether any still plays. |
| `play_clip(path: str)` | `int` | Play another clip from the entity as a one-shot with its `audio_source` settings (bus, attenuation, priority; defaults without one); overlaps freely, follows the entity. |
| `play_clip_looped(path: str, volume: float)` | `int` | Same, looping (an entity's own engine or hum, controllable through the returned voice). |
| `stop_sound_fade(seconds: float)` | | Fade out every sound the entity started. |
| `sound_count()` | `int` | Sounds the entity started that are still playing. When an entity is destroyed its loops fade out and its one-shots finish where they are. |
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

Paths are project asset paths (wav, ogg, mp3, flac). Voices are `int` ids;
calls on a voice that already finished are ignored (getters return 0 /
`false`), a negative id is an error. Non-finite numbers, negative volumes or
times, unknown buses, effects and parameters, and missing files raise a
script error. The subsystem (streaming, mixer, voice limits, 3D model) is
described in [audio.md](audio.md).

### Playing sounds

| Function | Returns | Description |
|----------|---------|-------------|
| `audio.play(path)` | `int` | One-shot on the `sfx` bus. |
| `audio.play_at(path, position: vec3)` | `int` | Spatial one-shot on `sfx`. |
| `audio.play_looped(path, volume: float)` | `int` | Looping voice on `sfx`. |
| `audio.play_looped_at(path, position: vec3, volume: float)` | `int` | Spatial looping voice (engine loops). |
| `audio.play_on(path, bus: str)` | `int` | One-shot on a bus (`"ui"` for menu clicks). |
| `audio.play_at_on(path, position: vec3, bus: str)` | `int` | Spatial one-shot on a bus. |
| `audio.play_looped_on(path, bus: str, volume: float)` | `int` | Looping voice on a bus. |
| `audio.play_fade(path, bus: str, seconds: float)` | `int` | One-shot on a bus that fades in from silence. |
| `audio.stop(voice)` | | Stop now (a 10 ms declick fade). |
| `audio.stop_fade(voice, seconds: float)` | | Fade out, then stop. `is_playing` is `false` immediately. |
| `audio.is_playing(voice)` | `bool` | |
| `audio.pause(voice)` / `audio.resume(voice)` / `audio.is_paused(voice)` | / / `bool` | Pause one voice in place. |
| `audio.set_volume(voice, volume: float)` | | Linear volume (1 = clip level, clamped to 4). |
| `audio.fade_to(voice, volume: float, seconds: float)` | | Fade the voice's volume. |
| `audio.volume(voice)` | `float` | Current volume (follows fades). |
| `audio.set_pitch(voice, pitch: float)` | | Playback rate (1 = original; clamped to 0.05..8, must be > 0), e.g. engine RPM. Doppler multiplies it. |
| `audio.position(voice)` | `float` | Playback position in seconds. |
| `audio.set_priority(voice, priority: int)` / `audio.priority(voice)` | / `int` | -1000..1000 (default 0, music 900). Past the voice limit the lowest-priority, oldest voice is stolen. |
| `audio.set_persistent(voice, on: bool)` / `audio.is_persistent(voice)` | / `bool` | Persistent voices keep playing across `scene.load`. |
| `audio.voice_count()` | `int` | Live voices (including silent virtual ones and voices fading out). At most 4 × `max_voices` exist; starting more raises an error (a script starting sounds every frame). |
| `audio.set_max_instances(path, n: int)` | | At most `n` voices of a clip (0 = unlimited); one more recycles the oldest (one-shot pooling for rapid fire). |
| `audio.limit_instances(path, n: int, refuse: bool)` | | Same with a choice: `refuse = true` skips the new sound instead (it returns voice 0, which never plays) — footsteps that should not pile up. |

### Music

| Function | Returns | Description |
|----------|---------|-------------|
| `audio.play_music(path)` | `int` | Streams the clip from disk (unless it is already decoded and playing elsewhere), looping, on the `music` bus, persistent across scene loads. Replaces the current music; requesting the track that is already playing keeps it going. |
| `audio.crossfade_music(path, seconds: float)` | `int` | Same, fading the old music out while the new one fades in. |
| `audio.stop_music(seconds: float)` | | Fade the music out. |
| `audio.music()` | `int` | Current music voice, -1 if none. |

### Mixer buses

Every voice plays on a bus: `master` (everything), `music`, `sfx` (the
default), `voice`, `ui`, plus buses declared in the project manifest
(`audio.buses`, see [audio.md](audio.md)). A bus multiplies the volume of
everything routed through it and its child buses.

Volumes are **linear** (`1` = unchanged, `0.5` ≈ -6 dB, `0` = silent, at
most `4` ≈ +12 dB) or, in the `_db` variants, **decibels** (`0` = unchanged,
`-6` = half amplitude, `-60` or lower = silent, at most `+12`).

| Function | Returns | Description |
|----------|---------|-------------|
| `audio.has_bus(name)` | `bool` | |
| `audio.set_bus_volume(bus, volume: float)` / `audio.bus_volume(bus)` | / `float` | Linear volume. |
| `audio.set_bus_volume_db(bus, db: float)` / `audio.bus_volume_db(bus)` | / `float` | Volume in decibels. |
| `audio.fade_bus(bus, volume: float, seconds: float)` | | Fade to a linear volume (real time: also while paused), e.g. ducking music under dialogue. |
| `audio.set_bus_muted(bus, muted: bool)` / `audio.bus_muted(bus)` | / `bool` | Mute keeps the volume setting. |
| `audio.set_bus_pausable(bus, on: bool)` / `audio.bus_pausable(bus)` | / `bool` | Pausable buses freeze while the game is paused (default: all but `master` and `ui`). |
| `audio.bus_paused(bus)` | `bool` | Paused now (itself or through its parent). |
| `audio.set_master_volume(volume: float)` / `audio.master_volume()` | / `float` | The `master` bus volume. |
| `audio.game_paused()` | `bool` | `true` while the time scale is 0 or the editor pauses play mode. Paused voices resume where they stopped. |

### Bus effects

Each bus has a fixed chain `high_pass → low_pass → compressor → delay →
reverb`; adding an effect blends it in, removing it fades it out (no
clicks, sounds keep playing). Out-of-range values are clamped.

| Function | Returns | Description |
|----------|---------|-------------|
| `audio.add_effect(bus, kind: str)` / `audio.remove_effect(bus, kind)` | | `kind`: `low_pass`, `high_pass`, `compressor`, `delay`, `reverb`. |
| `audio.has_effect(bus, kind)` | `bool` | |
| `audio.set_effect_param(bus, kind, param: str, value: float)` / `audio.effect_param(bus, kind, param)` | / `float` | Parameters below. Kept while the effect is removed. |

| Effect | Parameters (range, default) |
|--------|-----------------------------|
| `low_pass` / `high_pass` | `cutoff` Hz (20–20000; 1500 / 200), `resonance` (0–1, 0), `mix` (0–1, 1) |
| `compressor` | `threshold` dB (-60–0, -18), `ratio` (1–20, 4), `attack` s (0.0001–1, 0.01), `release` s (0.001–5, 0.15), `makeup_gain` dB (-24–24, 0), `mix` (0–1, 1) |
| `delay` | `feedback` dB (-60–0, -6), `mix` (0–1, 0.35); the echo time is the bus's `delay_time` from the manifest |
| `reverb` | `feedback` (0–0.99, 0.85), `damping` (0–1, 0.3), `stereo_width` (0–1, 1), `mix` (0–1, 0.3) |

### Memory

Short clips are decoded into memory the first time they play; clips at
least `audio.stream_min_seconds` long (manifest, default 10) are streamed.
Loading a scene unloads every clip that is not playing or pinned.

| Function | Returns | Description |
|----------|---------|-------------|
| `audio.preload(path)` | | Load now (avoids a hitch on first play). |
| `audio.unload(path)` | `bool` | Unload; `false` if not loaded or still playing. |
| `audio.is_loaded(path)` / `audio.is_streamed(path)` | `bool` | |
| `audio.keep_loaded(path, on: bool)` | | Pin (loading it if needed) so scene changes keep it. |

### 3D

Spatial voices are attenuated by distance, panned by direction and,
optionally, pitch-shifted by doppler. Doppler uses the physics velocity of
emitters and of the listener entity (the first `audio_listener` or the
active camera) when they ride a dynamic or velocity-driven body, and
otherwise their measured motion. The default attenuation (`audio.play_at`,
`audio_source` without a `rolloff`) is `linear_db` from 1 m to 50 m (or the
source's `max_distance`): about -11 dB at 10 m, silent at the maximum.

| Function | Description |
|----------|-------------|
| `audio.set_position(voice, position: vec3)` | Move a spatial voice (voices started by an entity follow it automatically). |
| `audio.set_direction(voice, dir: vec3)` | Facing of a directional voice. |
| `audio.set_attenuation(voice, model: str, min: float, max: float)` | `linear_db` (default), `linear`, `inverse` or `exponential`; full volume within `min`, silent beyond `max`. |
| `audio.set_rolloff_factor(voice, factor: float)` | Steepness of the curve (0–10, 1 = nominal; `exponential` with 2 is inverse-square). |
| `audio.set_cone(voice, inner_deg: float, outer_deg: float, outer_volume: float)` | Directional emitter: full volume inside the inner cone, `outer_volume` outside the outer one. |
| `audio.set_doppler(voice, factor: float)` | 0 = off (default), 1 = physical. |
| `audio.spatial_gain(voice) -> float` | Distance × cone gain applied last frame. |

Non-spatial voices reject the direction, cone, attenuation and doppler calls
with an error.

```spark
var engine = -1
fn on_start() { engine = audio.play_looped_at("assets/audio/engine.wav", self.position, 0.8) }
fn on_update(dt: float) {
    audio.set_pitch(engine, 0.7 + self.velocity.length() / 40.0)
    audio.set_position(engine, self.position)
}
```

```spark
fn on_start() {
    audio.crossfade_music("assets/audio/theme.ogg", 2.0)
}
fn on_update(dt: float) {
    if input.key_pressed("Escape") {
        time.set_scale(0.0)                       // game audio pauses in place
        audio.play_on("assets/audio/click.wav", "ui")  // ui keeps playing
        audio.add_effect("music", "low_pass")     // muffle the music in the menu
    }
}
```

At most `audio.max_voices` (manifest, default 256) voices are audible and
`audio.max_streams` (default 16) of them stream. Past the limit the least
important voice — lowest priority, then quietest, then oldest — becomes
*virtual*: it keeps its id, position and timing and reports `is_playing`,
but is silent until a slot frees up, when it resumes where it is. Sounds
beyond their maximum distance or on a muted bus are virtual too.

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
