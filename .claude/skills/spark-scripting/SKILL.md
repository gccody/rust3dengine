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
    var dir = vec3(0, 0, 0)          //        on_collision(other), on_collision_end(other), on_destroy,
                                     //        on_contact(other, point, normal, impulse), on_joint_break(other)
                                     //        on_animation_event(name), on_montage_ended(clip, slot, interrupted)
    if input.key_down("W") { dir.z -= 1.0 } else if input.key_down("S") { dir.z += 1.0 }
    if dir.length() > 0.0 { self.position += dir.normalized() * speed * dt }
    for _i in 0..MAX { }             // int range, end exclusive; also `for x in array`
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
  to_euler`, `quat.from_axis_angle`, `quat.look_rotation`; strings `len
  contains starts_with ends_with to_upper to_lower find substring replace
  split`, `[str].join(sep)`, `a.copy()`/`m.copy()` (deep copies),
  `a.sort()`/`a.reverse()` (in place; sort on `[int]`/`[float]`/`[str]`),
  `keys.sorted_indices()` (order other arrays by a key array).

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
    for _i in 0..10 step 2 { }           // `_` prefix: deliberately unused
}
```

* Imports: `import "scripts/lib/combat.spk"` (project asset path) gives
  `combat.fn(...)`, `combat.CONST`, `combat.Type { }`, `combat.Enum.Variant`;
  `import "..." as c` renames. Modules contain only functions, constants
  and types; a file with variables, signals or `pub fn`s is a *script*.
* Several scripts per entity (inspector Add Script, `e.add_script(path)`,
  RPC `script.add`), run in list order. Importing a script names its type:
  `e.script(health)` is a typed handle (`h.valid()`, `h.hp`, `h.hurt(5.0)`
  for `pub var`/`pub fn` members, checked at compile time). A script names
  its own type by importing itself.
* Signals: `signal opened(by: entity)`, `opened.emit(self)`;
  `h.opened.connect(fn_name)` in code, or wire them in the inspector's
  Events (RPC `signal.connect`) to another entity's `pub fn`. Delivered
  after the emitting call returns. `e.has_field("hp")` checks for a field.
* Messages: `target.send(value)` / `broadcast(value)`; receive with
  `fn on_message(msg: T[, from: entity])`, one handler per type `T` (a script
  may have several) — put a shared `enum` in an imported module and `match`
  on it. Delivered after this
  frame's `on_update` + lifecycle, in send order; messages to destroyed
  entities are dropped.
* Format strings: `f"hp {hp} speed {v:.1}"` (`{{`/`}}` for braces).
* `export var s: Stats` is exported field by field (`s.hp`, `s.speed`).
* `export var mode = Mode.Patrol` (an enum without payloads) is an inspector
  dropdown, stored by variant name. `export var enemy: prefab = "..."`
  (also `scene`, `material`, `sound`, `texture`, `model`) is a `str` path
  that the inspector edits with a file picker of that kind.

## Engine API essentials

```text
self.position / rotation / scale / world_position / forward / right / up
self.velocity / angular_velocity / apply_force / apply_impulse / mass
self.color / emissive / metallic / roughness / visible / light_intensity
self.look_at(p)  self.translate(v)  self.parent = e  self.children()
self.has_tag("enemy")  e.get_float("hp")  e.set_int("score", 3)
world.spawn("Name")  world.spawn_primitive("cube", pos)  world.instantiate("prefabs/x.prefab.ron", pos)
world.destroy(e)  world.find("Player")  world.find_tagged("player")  world.find_all("enemy")  world.count()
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
physics.layer("enemy") mask("player|enemy")  self.collision_layers / collision_mask (ints)
physics.raycast_masked/raycast_all(o, d, dist, mask) sphere_cast/box_cast/capsule_cast  overlap_box/overlap_capsule
physics.hit_count() hit_entity_at(i) hit_point_at(i) ...   self.render_position (smooth follow cameras)
self.add_hinge_joint(other, world_anchor, axis) add_ball/fixed/slider/distance/spring_joint  set_joint_limits/motor
self.add_character_controller()  self.walk(wish_velocity, dt)  self.jump()  self.is_grounded  self.just_landed
self.character_velocity (set: knockback / jump pad)  self.move_and_slide(velocity, dt) -> vec3 (no motor)
self.add_mesh_collider("convex"|"trimesh")  self.lock_translation(x, y, z)  self.set_mass(kg)
audio.play("assets/audio/x.wav")  audio.play_at(path, pos)  self.play_sound()  self.play_clip(path)
audio.play_on(path, "ui")  audio.play_music(path)  audio.crossfade_music(path, 2.0)  audio.stop_fade(v, 0.5)
audio.set_bus_volume("music", 0.5)  audio.fade_bus("music", 0.1, 0.3)  audio.add_effect("music", "low_pass")
scene.load("scenes/level2.scene.ron")  game.quit()  debug.line(a, b, color)  print(...)
model.play_animation("walk")  crossfade_animation("run", 0.25)  play_animation_layer(1, "wave", false, 0.2)
animation_time / animation_speed (properties)  animation_clip()  animation_playing()  animation_clips()
add_animation_event("walk", "step", 0.4) -> fn on_animation_event(name: str)  set_morph_weight(i, w)
self.play_montage("Slash", "UpperBody") (one-shot over the graph, slots in the .animgraph.ron)  stop_montage(slot, 0.2)
tween.ease("quad_out", t)  tween.vec3(a, b, t, "back_out")  tween.quat(a, b, t, "sine_in_out")
ui.text/rect/image/button(...) (immediate HUD)   retained UI entities (docs/ui.md):
fn on_ui_click(e: entity)  on_ui_value_changed(e, v: float)  on_ui_text_changed(e, t: str)  on_ui_submit(e, t: str)
on_ui_hover(e, entered: bool)  on_ui_focus(e, focused: bool)  on_ui_cancel(e)   (bubble to the nearest ancestor script)
on_ui_selection_changed(e, index: int, text: str)   ui.get_selected(e) set_selected(e, i) set_options(e, ["a", "b"])
ui.set_text(e, s) set_value(e, v) set_on(e, b) set_fill(e, f) set_visible(e, b) focus(e) pointer_over_ui()
scene.load_async(path)  scene.progress()  scene.is_loading()  self.persistent = true
scene.load_additive(path) -> int  scene.unload(handle)  scene.is_loaded(handle)
net.host(7777) / net.join("ip:7777") / net.leave()  net.is_server() is_online() status() id() peers()  (docs/multiplayer.md)
net.spawn(prefab, pos, owner_id) (host only)  self.is_network_owner  e.network_owner = id  (NetworkSync component)
net.send(id, v) broadcast(v) (+_unreliable) -> fn on_net_message(from: int, msg: T)  net.rpc(e, "pub_fn", v)
fn on_peer_joined(id: int)  on_peer_left(id: int)  on_connected()  on_disconnected(reason: str)
```

## Coroutines (waiting)

```spark
var blink: coroutine

fn on_start() {
    blink = start(flash, 3)              // runs in this frame's pass, after on_update
}

fn flash(times: int) {
    for _i in 0..times {
        self.visible = false
        wait(0.2)                        // game time; wait_realtime ignores time scale
        self.visible = true
        wait_frames(10)
    }
}

fn on_collision(other: entity) {         // event hooks and on_start may wait
    wait_until(not other.valid())
    blink.stop()                         // h.running(), stop_coroutines()
}
```

* `wait`, `wait_realtime`, `wait_frames`, `wait_until(cond)`,
  `wait_signal(sig)` / `wait_signal(h.opened)`; `start(f, args...)`
  returns a `coroutine`.
* Compile error when `on_update`, `on_fixed_update`, `on_late_update`,
  `on_destroy`, a method or a value-returning `pub fn` waits: `start` a
  coroutine instead. Calling a waiting function from a coroutine waits.
* Coroutines end with their entity or script; frozen while inactive;
  stopped by hot reload; never saved. Debug panel lists them
  (`debug.coroutines`).
* No lambdas: pass arguments to `start(f, a, b)`.

## Patterns

* **Menus and HUDs:** build them from UI entities (editor presets or
  `ui.create` over RPC), put one script on the canvas that handles every
  widget's `on_ui_*` hook, call `ui.focus(first_button)` in `on_start` for
  keyboard players, and toggle screens with `ui.set_visible`. Clicks on UI
  never reach `input.mouse_*`. See `projects/sandbox/scripts/ui_menu.spk`.

* **Movement with physics:** apply forces in `on_fixed_update`, read input
  edges (`key_pressed`) in `on_update` (fixed steps may run 0 or 2 times per
  frame and would miss/duplicate edges).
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
* **Cross-entity data:** `world.find("GameManager").get_int("score")` to
  read; to *tell* another entity something, send a message
  (`manager.send(Event.Scored(10))`).
* **Shared code:** put structs, enums, constants and helper functions in
  `scripts/lib/*.spk` and `import` them; never copy-paste helpers between
  scripts.
* **Ground check:** `physics.raycast_from(self, self.world_position, vec3(0, -1, 0), half_height + 0.1)`.
* **Platformer / FPS character:** `add_character_controller()` once (or
  Create > Physics > Player Character), then every `on_fixed_update` call
  `self.walk(input_dir * speed, dt)` and `self.jump()` on a jump press. The
  motor handles gravity, steps (0.3 m), slopes (45 degrees), ground snapping,
  coyote time, jump buffering and moving platforms; see the Player controller
  template (`crates/ember-editor/templates/scripts/player_controller.spk`).
  Knockback: set `other.character_velocity` with an upward part.
* **Compile errors:** misspelt names get a "did you mean" note and an exact
  replacement (`Diagnostic.suggestion`, `script.check`'s `suggestion`);
  warnings (e.g. a misspelt hook such as `on_updat`) do not stop the script.
* **Layers:** name them in `ember.project.ron` (`simulation.collision_layers`)
  and use `physics.layer`/`physics.mask`; Spark has no bitwise operators,
  but adding distinct layer bits works.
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
* `invalid entity (did world.find fail?)` — check `e.valid()` first; prefer
  `world.find_tagged("player")` over names users may change (the editor
  warns when `world.find("Name")` names no entity in the project, and when
  a literal tag in `find_tagged`, `find_all`, `has_tag` or a `target_tag`
  default is carried by nothing). The Player controller and Rolling ball
  templates tag their entity `player` when attached in the editor.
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
* Scripts cannot call each other's functions. Send a message instead: the
  attacker does `target.send(combat.Hit.Damage(10))`, the target handles it
  in `on_message` (one place for armor, flashes and death). The handler only
  receives its declared type; a mismatch is logged once as a dropped message.
* `this` is the struct/enum receiver inside methods; `self` is always the
  entity. Calling a `mut fn` needs a `var` (not `let`, a parameter or a
  temporary).
* Structs are values: `let e = enemies[i]; e.hp -= 1` changes a copy — write
  `enemies[i].hp -= 1`. Arrays and maps are references, also inside a
  copied struct: take a snapshot with `saved = items.copy()`.
* A `mut fn` works on a copy of its receiver that is written back when it
  returns; a method that replaces the array or map holding its own receiver
  (`arr.clear()` inside `arr[0].update()`) is a runtime error.
* `A(x) | B(x) => use(x)` works when every alternative binds the same names
  with the same types.
* A struct or enum cannot contain itself (even through arrays); store an
  index or an entity instead.
* `m[key]` on a missing key is a runtime error; use `m.get(key, default)`
  or `m.has(key)`.
* In `if`/`while`/`for`/`match` headers, `Name {` starts the body, not a
  struct literal — parenthesize: `if (p == Point { x: 0 }) { }`.
* `visible` and `emissive` affect only the entity's own mesh; loop over
  `children()` for multi-part models.
* Animation methods go on the entity with the `animator` (the model's root
  returned by `world.spawn_model`), not on a bone or mesh child. Clips
  overwrite the bones they animate after `on_update`; drive other bones
  yourself, or set a layer weight to blend.
