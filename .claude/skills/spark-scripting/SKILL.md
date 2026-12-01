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

## Structured data, modules and messages

```spark
const MAX_HP = 100                       // compile-time constant (no global slot)

struct Stats {                           // value type: copies are independent
    hp: int = MAX_HP                     // defaults must be constants
    speed: float = 4.0
    fn alive() -> bool { return this.hp > 0 }           // `this` = receiver
    mut fn damage(n: int) { this.hp = math.max(this.hp - n, 0) }
}

enum State { Idle, Chase(entity), Flee(vec3, float) }

var stats = Stats { speed: 6.0 }         // omitted fields take defaults
var state = State.Idle
var loot: {str: int}                     // map: keys int/str/bool/entity, sorted

fn on_update(dt: float) {
    stats.damage(1)                      // mut fn on a `var` place
    match state {                        // must cover every variant (or `_`)
        Idle => { }
        Chase(t) => self.look_at(t.position)
        Flee(dir, _) => self.position += dir * dt
    }
    loot["gold"] = loot.get("gold", 0) + 1
    for k, v in loot { ui.text(f"{k}: {v}", vec2(10, 10), 18.0, vec3(1, 1, 1)) }
    for i in 0..10 step 2 { }
}
```

* Imports: `import "scripts/lib/combat.spk"` (project asset path) gives
  `combat.fn(...)`, `combat.CONST`, `combat.Type { }`, `combat.Enum.Variant`;
  `import "..." as c` renames. Imported modules may only contain functions,
  constants and types (no `var`). Cycles are errors.
* Messages: `target.send(value)` / `broadcast(value)`; receive with
  `fn on_message(msg: T[, from: entity])` for one type `T` — put a shared
  `enum` in an imported module and `match` on it. Delivered after this
  frame's `on_update` + lifecycle, in send order; messages to destroyed
  entities are dropped.
* Format strings: `f"hp {hp} speed {v:.1}"` (`{{`/`}}` for braces).
* `export var s: Stats` is exported field by field (`s.hp`, `s.speed`).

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
time.delta() elapsed() frame() set_scale(s)
physics.raycast(origin, dir, dist) -> bool, then hit_entity() hit_point() hit_normal() hit_distance()
physics.raycast_from(self, ...)  physics.overlap_sphere(c, r)  physics.set_gravity(g)
audio.play("assets/audio/x.wav")  audio.play_at(path, pos)  self.play_sound()
scene.load("scenes/level2.scene.ron")  game.quit()  debug.line(a, b, color)  print(...)
```

## Patterns

* **Movement with physics:** apply forces in `on_fixed_update`, read input
  edges (`key_pressed`) in `on_update` (fixed steps may run 0 or 2 times per
  frame and would miss/duplicate edges).
* **Grid games (Tetris, Snake):** keep the board in an `[int]` array
  (`board[y * W + x]`), move with a timer (`t += dt; if t >= step { t -= step; tick() }`),
  and spawn/destroy cube entities to display it.
* **Game state for tests/AI:** expose `export var score`, `game_over`, etc.
  — readable with `ember-ctl script.fields '{"id": N}'`.
* **Cross-entity data:** `world.find("GameManager").get_int("score")` to
  read; to *tell* another entity something, send a message
  (`manager.send(Event.Scored(10))`).
* **Shared code:** put structs, enums, constants and helper functions in
  `scripts/lib/*.spk` and `import` them; never copy-paste helpers between
  scripts.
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
* Module names (`game`, `world`, `scene`, `time`, `camera`, `ui`, ...) cannot
  be variable names: `var game: entity` fails; use `director` or similar.
* Right after `world.instantiate`, other scripts can *set* the new entity's
  exports (applied before its `on_start`) but only *read* the ones the prefab
  overrides. Pass data in (`e.set_int("wave", 3)`) and let `on_start` derive
  the rest.
* There is no literal for the invalid entity; keep a `var nobody: entity`
  global (it defaults to invalid) to clear entity variables.
* Scripts cannot call each other's functions. Send a message instead: the
  attacker does `target.send(combat.Hit.Damage(10))`, the target handles it
  in `on_message` (one place for armor, flashes and death). The handler only
  receives its declared type; a mismatch is logged once as a dropped message.
* `this` is the struct/enum receiver inside methods; `self` is always the
  entity. Calling a `mut fn` needs a `var` (not `let`, a parameter or a
  temporary).
* Structs are values: `let e = enemies[i]; e.hp -= 1` changes a copy — write
  `enemies[i].hp -= 1`. Arrays and maps are references.
* A struct or enum cannot contain itself (even through arrays); store an
  index or an entity instead.
* `m[key]` on a missing key is a runtime error; use `m.get(key, default)`
  or `m.has(key)`.
* In `if`/`while`/`for`/`match` headers, `Name {` starts the body, not a
  struct literal — parenthesize: `if (p == Point { x: 0 }) { }`.
* `visible` and `emissive` affect only the entity's own mesh; loop over
  `children()` for multi-part models.
