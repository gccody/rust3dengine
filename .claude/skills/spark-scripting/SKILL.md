---
name: spark-scripting
description: Use when writing, reviewing or debugging Spark (.spk) gameplay scripts for the Ember engine - syntax, types, lifecycle hooks, the engine API (entities, world, input, physics, audio) and common gameplay patterns and pitfalls.
---

# Writing Spark scripts

Authoritative references: `docs/spark/spec.md` (language), `docs/scripting-api.md`
(engine API, also served by the RPC method `script.api`). Compile-check
before running: `ember-ctl script.check '{"path": "scripts/x.spk"}'` or
`ember-editor check --project <dir>`.

## Language in 30 lines

```spark
// comments: // line  and  /* nested /* block */ */
export var speed: float = 5.0        // editor-visible, per-entity, constant initializer
export var target: entity            // defaults to the invalid entity
var hits = 0                         // per-entity mutable state (type inferred)
let MAX = 10                         // immutable

fn on_update(dt: float) {            // hooks: on_start, on_update(dt), on_fixed_update(dt),
    var dir = vec3(0, 0, 0)          //        on_collision(other), on_collision_end(other), on_destroy
    if input.key_down("W") { dir.z -= 1.0 } else if input.key_down("S") { dir.z += 1.0 }
    if dir.length() > 0.0 { self.position += dir.normalized() * speed * dt }
    for i in 0..MAX { }              // int range, end exclusive; also `for x in array`
    while hits > 100 { break }
    let q = quat.from_euler(0.0, dt, 0.0)   // radians, YXZ
    self.rotation = self.rotation * q
}

fn helper(a: float, b: float) -> float { return a * b }   // params need types
```

* Statements end at a newline (or `;`). A line may not *start* with a binary
  operator or `.` — break long expressions after the operator.
* Types: `int` (i64), `float` (f64), `bool`, `str`, `vec2`, `vec3`, `quat`,
  `entity`, arrays `[T]`. `int` widens to `float` automatically; never the
  reverse — use `int(x)`, `float(x)`, `str(x)`.
* Logic is `and`, `or`, `not` (not `&&`/`||`/`!`). Strings concatenate only
  with strings: `"score: " + str(score)`.
* Parameters and `for` variables are immutable; `let` is immutable; `var`
  is mutable. A function returning a value must return on every path.
* Vectors are values (copied); arrays are references (`a.push(x)` mutates the
  shared array). Out-of-range indexing is a runtime error.
* Builtins: `print`, `assert`, `math.*` (`sin cos sqrt abs floor clamp lerp
  pow min max random random_range pi …`), `vec3.up/forward/…`, vector methods
  `length normalized dot cross distance lerp`, quat `inverse slerp rotate
  to_euler`, `quat.from_axis_angle`, `quat.look_rotation`.

## Engine API essentials

```text
self.position / rotation / scale / world_position / forward / right / up
self.velocity / angular_velocity / apply_force / apply_impulse / mass
self.color / emissive / metallic / roughness / visible / light_intensity
self.look_at(p)  self.translate(v)  self.parent = e  self.children()
self.has_tag("enemy")  e.get_float("hp")  e.set_int("score", 3)
world.spawn("Name")  world.spawn_primitive("cube", pos)  world.instantiate("prefabs/x.prefab.ron", pos)
world.destroy(e)  world.find("Player")  world.find_all("enemy")  world.count()
input.key_down("Space") key_pressed key_released axis("A", "D") mouse_down(0) mouse_position() mouse_delta()
input.action_down("jump") action_pressed action_value("throttle") action_vector("move")   (input.ron)
input.text()  name = input.edit_text(name, 16)
gamepad.connected() button_down(pad, "A") axis(pad, "LeftX") stick(pad, "left", 0.15) rumble(pad, 0.5, 0.2)
time.delta() elapsed() frame() set_scale(s) unscaled_delta() unscaled_elapsed()
save.set_int("coins", 3) get_int("coins", 0) commit("slot1") load("slot1")   prefs.set_float(...) prefs.save()
display.set_fullscreen("borderless") set_size(1920, 1080) set_vsync(b) resolutions()   ui.scale_factor()
e.active = false   (whole subtree: not drawn, no physics, no hooks)   e.active_in_hierarchy
physics.raycast(origin, dir, dist) -> bool, then hit_entity() hit_point() hit_normal() hit_distance()
physics.raycast_from(self, ...)  physics.overlap_sphere(c, r)  physics.set_gravity(g)
audio.play("assets/audio/x.wav")  audio.play_at(path, pos)  self.play_sound()
scene.load("scenes/level2.scene.ron")  game.quit()  debug.line(a, b, color)  print(...)
```

## Patterns

* **Movement with physics:** apply forces and read input in
  `on_fixed_update`; edges (`key_pressed`, `action_pressed`) are tracked per
  fixed step there, so each press is seen exactly once whatever the frame
  rate. Prefer input actions (`input.ron`) over raw keys: keyboard and
  gamepads then work together and players can rebind.
* **Pause menus:** `time.set_scale(0.0)` stops gameplay; animate the menu
  with `time.unscaled_delta()`.
* **Object pools / hidden level parts:** `e.active = false` instead of
  destroy + respawn; the script keeps its state.
* **Grid games (Tetris, Snake):** keep the board in an `[int]` array
  (`board[y * W + x]`), move with a timer (`t += dt; if t >= step { t -= step; tick() }`),
  and spawn/destroy cube entities to display it.
* **Game state for tests/AI:** expose `export var score`, `game_over`, etc.
  — readable with `ember-ctl script.fields '{"id": N}'`.
* **Cross-entity data:** `world.find("GameManager").get_int("score")`.
* **Ground check:** `physics.raycast_from(self, self.world_position, vec3(0, -1, 0), half_height + 0.1)`.
* **Despawn safely:** `world.destroy(e)` is deferred; `e.valid()` is false right away.
* **Hot loops (hundreds of entities per frame):** `let` constants are free
  (inlined at compile time), but every *global* access costs an instruction
  and a reference-count bump — copy global arrays into a local once
  (`let bp = bpos`) before the loop. Prefer `d.length_squared()` over
  `d.x * d.x + d.z * d.z`. Neighbour queries: a uniform hash grid in `[int]`
  arrays (`head[cell]`, `next[i]`), clearing only the cells used last frame.
  See `projects/swarm/scripts/game.spk`. Measure with `script.stats` (RPC)
  or `Simulation::scripts().stats()`.

## Pitfalls / error messages

* `cannot read field ... of the script that is currently running` — use the
  variable directly instead of `self.get_float(...)`.
* `invalid entity (did world.find fail?)` — check `e.valid()` first.
* `instruction budget exceeded` — an infinite loop; the hook is aborted.
* Exported vars need constant initializers (`export var p = self.position` is
  rejected; assign it in `on_start`).
* Runtime errors name `path:line:col`; read them with `log.read`.
* Module names (`game`, `world`, `scene`, `time`, `camera`, `ui`, `save`,
  `prefs`, `display`, `gamepad`, ...) cannot be variable names:
  `var game: entity` fails; use `director` or similar.
* `save.load` / `save.commit` return `false` (and log why) for disk problems
  and corrupt files; invalid slot names (`"../x"`, `"CON"`, spaces) are
  errors. Slots: letters, digits, `_`, `-`.
* Right after `world.instantiate`, other scripts can *set* the new entity's
  exports (applied before its `on_start`) but only *read* the ones the prefab
  overrides. Pass data in (`e.set_int("wave", 3)`) and let `on_start` derive
  the rest.
* There is no literal for the invalid entity; keep a `var nobody: entity`
  global (it defaults to invalid) to clear entity variables.
* Scripts cannot call each other's functions. Use exported fields as
  mailboxes: the attacker adds to `target.pending_damage`, the target applies
  it in its own `on_update` (one place for armor, flashes and death).
* `visible` and `emissive` affect only the entity's own mesh; loop over
  `children()` for multi-part models.
